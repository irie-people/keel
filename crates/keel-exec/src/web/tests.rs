//! `WebFetch` against servers on 127.0.0.1, and the address check with no
//! network at all.

mod guard;
mod hidden;

use super::WebFetchTool;
use super::fetch::{Looked, Lookup, Net};
use axum::Router;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::get;
use keel_core::testing::test_tool_context;
use keel_core::{Tool, ToolError, ToolOutput};
use serde_json::{Value, json};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::Notify;
use url::Url;

async fn serve(app: Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    addr
}

fn page(kind: &'static str, body: impl Into<String>) -> impl IntoResponse {
    ([(header::CONTENT_TYPE, kind)], body.into())
}

fn to(location: &str) -> impl IntoResponse + use<> {
    (
        StatusCode::FOUND,
        [(header::LOCATION, location.to_string())],
    )
}

fn site() -> Router {
    Router::new()
        .route(
            "/html",
            get(|| async {
                page(
                    "text/html; charset=utf-8",
                    "<html><head><style>p{}</style></head><body><h1>Title</h1>\
                     <p>See <a href=\"/more\">more</a>.</p><script>evil()</script></body></html>",
                )
            }),
        )
        .route(
            "/text",
            get(|| async { page("text/plain", "<b>as is</b>") }),
        )
        .route(
            "/json",
            get(|| async { page("application/json", "{\"a\": 1}") }),
        )
        .route(
            "/image",
            get(|| async { page("image/png", "not really a png") }),
        )
        .route(
            "/big",
            get(|| async { page("text/plain", "a".repeat(5_000_000) + "PASTTHECAP") }),
        )
        .route("/hop/0", get(|| async { page("text/plain", "arrived") }))
        .route(
            "/hop/{n}",
            get(
                |axum::extract::Path(n): axum::extract::Path<u32>| async move {
                    to(&format!("/hop/{}", n - 1))
                },
            ),
        )
        .route(
            "/missing",
            get(|| async { (StatusCode::NOT_FOUND, "no such page") }),
        )
        .route(
            "/headers",
            get(|headers: HeaderMap| async move {
                let mut lines: Vec<String> = headers
                    .iter()
                    .map(|(k, v)| format!("{k}: {}", v.to_str().unwrap_or("?")))
                    .collect();
                lines.sort();
                page("text/plain", lines.join("\n"))
            }),
        )
        .route(
            "/cookie",
            get(|| async { ([(header::SET_COOKIE, "id=1")], to("/headers")) }),
        )
}

async fn fetch_with(tool: &WebFetchTool, input: Value) -> Result<ToolOutput, ToolError> {
    let dir = tempfile::tempdir().expect("tempdir");
    tool.call(input, &test_tool_context(dir.path())).await
}

/// Fetch `path` of a fresh site with the local machine allowed.
async fn fetch(path: &str) -> Result<ToolOutput, ToolError> {
    let at = serve(site()).await;
    let url = format!("http://{at}{path}");
    fetch_with(&WebFetchTool::new(true), json!({ "url": url })).await
}

async fn text(path: &str) -> String {
    fetch(path).await.expect("fetches").text_content()
}

#[tokio::test]
async fn html_becomes_markdown_without_scripts_or_styles() {
    assert_eq!(text("/html").await, "# Title\n\nSee [more](/more).");
}

#[tokio::test]
async fn text_and_json_pass_as_they_are() {
    assert_eq!(text("/text").await, "<b>as is</b>");
    assert_eq!(text("/json").await, "{\"a\": 1}");
}

#[tokio::test]
async fn another_type_is_refused_with_its_type_and_size() {
    let error = fetch("/image").await.expect_err("refused").to_string();
    assert!(
        error.contains("image/png") && error.contains("16 bytes"),
        "{error}"
    );
}

#[tokio::test]
async fn an_error_status_is_an_error_result_with_the_body() {
    let dir = tempfile::tempdir().expect("tempdir");
    let at = serve(site()).await;
    let out = WebFetchTool::new(true)
        .call(
            json!({ "url": format!("http://{at}/missing") }),
            &test_tool_context(dir.path()),
        )
        .await
        .expect("a result");
    assert!(out.is_error);
    assert_eq!(
        out.text_content(),
        "no such page\n[keel: HTTP 404 Not Found]"
    );
}

#[tokio::test]
async fn a_body_past_the_cap_is_not_read() {
    let at = serve(site()).await;
    let url = format!("http://{at}/big");
    let input = json!({ "url": url, "start": 4_999_000 });
    let mut ctx_limits = test_tool_context(std::path::Path::new("."));
    ctx_limits.limits.max_line_chars = 0;
    let out = WebFetchTool::new(true)
        .call(input, &ctx_limits)
        .await
        .expect("fetches")
        .text_content();
    assert!(
        out.ends_with("longer than 5 MB; the rest was not read]"),
        "{out}"
    );
    assert!(!out.contains("PASTTHECAP"));
}

#[tokio::test]
async fn start_and_max_chars_read_a_part_and_say_where_to_go_on() {
    let at = serve(site()).await;
    let url = format!("http://{at}/text");
    let tool = WebFetchTool::new(true);
    let first = fetch_with(&tool, json!({ "url": url, "max_chars": 4 }))
        .await
        .expect("fetches");
    assert_eq!(
        first.text_content(),
        "<b>a\n[keel: HTTP 200 OK; 8 characters more: read on with start=4]"
    );
    let rest = fetch_with(&tool, json!({ "url": url, "start": 4 }))
        .await
        .expect("fetches");
    assert_eq!(rest.text_content(), "s is</b>");
}

#[tokio::test]
async fn five_redirects_are_followed_and_six_refused() {
    let five = text("/hop/5").await;
    assert!(
        five.starts_with("arrived\n[keel: HTTP 200 OK; redirected to http://127.0.0.1:"),
        "{five}"
    );
    assert!(five.ends_with("/hop/0]"), "{five}");
    let six = fetch("/hop/6").await.expect_err("refused").to_string();
    assert!(six.contains("more than 5 redirects"), "{six}");
}

#[tokio::test]
async fn the_request_names_keel_and_carries_no_cookie() {
    let sent = text("/cookie").await;
    let version = env!("CARGO_PKG_VERSION");
    assert!(
        sent.contains(&format!("user-agent: keel/{version}")),
        "{sent}"
    );
    assert!(
        !sent.contains("cookie:") && !sent.contains("referer:"),
        "{sent}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_server_that_never_answers_times_out() {
    let app = Router::new().route("/", get(std::future::pending::<()>));
    let at = serve(app).await;
    let error = fetch_with(
        &WebFetchTool::new(true),
        json!({ "url": format!("http://{at}/") }),
    )
    .await
    .expect_err("times out");
    assert_eq!(
        error,
        ToolError::Timeout(std::time::Duration::from_secs(30))
    );
}

#[tokio::test]
async fn a_cancelled_fetch_ends() {
    let reached = Arc::new(Notify::new());
    let seen = reached.clone();
    let app = Router::new().route(
        "/",
        get(move || {
            let seen = seen.clone();
            async move {
                seen.notify_one();
                std::future::pending::<()>().await
            }
        }),
    );
    let at = serve(app).await;
    let dir = tempfile::tempdir().expect("tempdir");
    let ctx = test_tool_context(dir.path());
    let token = ctx.cancel.clone();
    tokio::spawn(async move {
        reached.notified().await;
        token.cancel();
    });
    let result = WebFetchTool::new(true)
        .call(json!({ "url": format!("http://{at}/") }), &ctx)
        .await;
    assert_eq!(result.expect_err("cancelled"), ToolError::Cancelled);
}

/// A server that counts who reached it.
async fn counted() -> (SocketAddr, Arc<AtomicUsize>) {
    let hits = Arc::new(AtomicUsize::new(0));
    let count = hits.clone();
    let app = Router::new().route(
        "/",
        get(move || {
            count.fetch_add(1, Ordering::SeqCst);
            async { "private words" }
        }),
    );
    (serve(app).await, hits)
}

#[tokio::test]
async fn this_machine_is_refused_unless_allowed() {
    let (at, hits) = counted().await;
    let tool = WebFetchTool::new(false);
    let port = at.port();
    for url in [
        format!("http://{at}/"),
        format!("http://localhost:{port}/"),
        format!("http://[::1]:{port}/"),
        format!("http://[::ffff:127.0.0.1]:{port}/"),
        format!("http://2130706433:{port}/"),
        format!("http://0x7f000001:{port}/"),
        format!("http://017700000001:{port}/"),
        format!("http://127.1:{port}/"),
        format!("http://0:{port}/"),
        format!("http://localhost.:{port}/"),
        format!("http://%31%32%37.0.0.1:{port}/"),
        format!("http://\u{ff11}\u{ff12}\u{ff17}.0.0.1:{port}/"),
        format!("http:\\\\127.0.0.1:{port}\\"),
    ] {
        let result = fetch_with(&tool, json!({ "url": url })).await;
        assert!(
            matches!(result, Err(ToolError::PermissionDenied(_))),
            "{url}: {result:?}"
        );
    }
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_redirect_to_a_refused_address_is_not_followed() {
    let (hidden, hits) = counted().await;
    let front = serve(Router::new().route(
        "/",
        get(move || async move { to(&format!("http://{hidden}/")) }),
    ))
    .await;
    // The front server stands in for a public one; all else is judged as usual.
    let mut net = Net::new(false);
    let judge = net.judge.clone();
    net.judge = Arc::new(move |a| if a == front { None } else { judge(a) });
    net.public = net.judge.clone();
    let tool = WebFetchTool { net };
    let result = fetch_with(&tool, json!({ "url": format!("http://{front}/") })).await;
    assert!(
        matches!(&result, Err(ToolError::PermissionDenied(m)) if m.contains("loopback")),
        "{result:?}"
    );
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

fn answers(addrs: &[&str]) -> Lookup {
    let addrs: Vec<IpAddr> = addrs.iter().map(|a| a.parse().expect("ip")).collect();
    Arc::new(move |_, port| {
        let found = addrs.iter().map(|&ip| SocketAddr::new(ip, port)).collect();
        Box::pin(async move { Ok(found) }) as Looked
    })
}

#[tokio::test]
async fn the_connection_goes_to_the_address_that_was_checked() {
    let at = serve(site()).await;
    let mut net = Net::new(true);
    // This name does not exist, so only the checked address can serve it.
    net.lookup = answers(&["127.0.0.1"]);
    let tool = WebFetchTool { net };
    let url = format!("http://site.invalid:{}/text", at.port());
    let out = fetch_with(&tool, json!({ "url": url }))
        .await
        .expect("fetches");
    assert_eq!(out.text_content(), "<b>as is</b>");
}

#[tokio::test]
async fn one_bad_address_refuses_the_name() {
    let mut net = Net::new(false);
    let url = Url::parse("https://example.com/").expect("url");
    net.lookup = answers(&["93.184.215.14", "2606:2800:21f:cb07::1"]);
    let found = net.addresses(&url).await.expect("public");
    assert_eq!(found.len(), 2);
    assert_eq!(found[0].port(), 443);
    net.lookup = answers(&["93.184.215.14", "10.0.0.1"]);
    let error = net.addresses(&url).await.expect_err("refused");
    let error = error.to_string();
    assert!(
        error.contains("private") && !error.contains("10.0.0.1"),
        "{error}"
    );
    net.lookup = answers(&[]);
    assert!(net.addresses(&url).await.is_err());
}

/// Even with this machine allowed, only a fetch that began on it may be sent
/// to it.
#[tokio::test]
async fn a_public_page_cannot_redirect_to_this_machine() {
    let (hidden, hits) = counted().await;
    let front = serve(Router::new().route(
        "/",
        get(move || async move { to(&format!("http://{hidden}/")) }),
    ))
    .await;
    let mut net = Net::new(true);
    let public = net.public.clone();
    net.public = Arc::new(move |a| if a == front { None } else { public(a) });
    let tool = WebFetchTool { net };
    let result = fetch_with(&tool, json!({ "url": format!("http://{front}/") })).await;
    assert!(
        matches!(&result, Err(ToolError::PermissionDenied(m)) if m.contains("loopback")),
        "{result:?}"
    );
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn a_body_that_never_finishes_times_out() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let at = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("accept");
        let head =
            b"HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ncontent-length: 100\r\n\r\nhalf";
        tokio::io::AsyncWriteExt::write_all(&mut socket, head)
            .await
            .expect("write");
        std::future::pending::<()>().await;
        drop(socket);
    });
    let error = fetch_with(
        &WebFetchTool::new(true),
        json!({ "url": format!("http://{at}/") }),
    )
    .await
    .expect_err("times out");
    assert_eq!(
        error,
        ToolError::Timeout(std::time::Duration::from_secs(30))
    );
}

/// Run again by the next test with a proxy in its environment.
#[tokio::test]
async fn a_name_is_fetched_from_its_checked_address() {
    let at = serve(site()).await;
    let mut net = Net::new(true);
    net.lookup = answers(&["127.0.0.1"]);
    let url = format!("http://proxied.invalid:{}/text", at.port());
    let out = fetch_with(&WebFetchTool { net }, json!({ "url": url }))
        .await
        .expect("fetches");
    assert_eq!(out.text_content(), "<b>as is</b>");
}

#[test]
fn a_proxy_in_the_environment_is_not_used() {
    // Nothing listens on the proxy's port: a fetch through it would fail.
    let proxy = "http://127.0.0.1:9";
    let out = std::process::Command::new(std::env::current_exe().expect("this test"))
        .args([
            "--exact",
            "web::tests::a_name_is_fetched_from_its_checked_address",
        ])
        .envs([
            ("HTTP_PROXY", proxy),
            ("http_proxy", proxy),
            ("ALL_PROXY", proxy),
        ])
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        .output()
        .expect("runs");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && text.contains("1 passed"), "{text}");
}
