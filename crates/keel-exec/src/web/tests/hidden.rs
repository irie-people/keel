//! Nothing hidden reaches the model, and the last line says what was left out.

use super::*;

#[tokio::test]
async fn a_text_body_keeps_no_control_character_but_line_ends_and_tabs() {
    let app = Router::new().route(
        "/",
        get(|| async { page("text/plain", "a\u{1b}[2Kb\r\nc\td\re\u{0}\u{9b}") }),
    );
    let at = serve(app).await;
    let url = format!("http://{at}/");
    let out = fetch_with(&WebFetchTool::new(true), json!({ "url": url }))
        .await
        .expect("fetches");
    assert_eq!(
        out.text_content(),
        "a[2Kb\nc\td\ne\n[keel: HTTP 200 OK; hidden characters dropped: 3]"
    );
}

#[tokio::test]
async fn hidden_characters_are_dropped_and_counted_in_the_last_line() {
    let html = "<p>\u{feff}one\u{202e}two&#x2066;three\u{0}</p>\n\
                <pre>a\u{200b}b</pre><a href='/x\n\u{200b}y'>\tz</a>\n\
                <script>\u{202e}</script>";
    for (kind, body, want) in [
        (
            "text/html",
            html,
            "onetwothree\n\n```\nab\n```\n\n[z](/xy)\n[keel: HTTP 200 OK; hidden characters dropped: 6]",
        ),
        // A leading mark and ordinary layout are not worth a line.
        ("text/plain", "\u{feff}plain\u{c}\r\nwords", "plain\nwords"),
        (
            "application/json",
            "\"a\u{2066}b\u{e0041}\"",
            "\"ab\"\n[keel: HTTP 200 OK; hidden characters dropped: 2]",
        ),
    ] {
        let app = Router::new().route("/", get(move || async move { page(kind, body) }));
        let at = serve(app).await;
        let url = format!("http://{at}/");
        let out = fetch_with(&WebFetchTool::new(true), json!({ "url": url }))
            .await
            .expect("fetches");
        assert_eq!(out.text_content(), want, "{kind}");
    }
}

#[tokio::test]
async fn a_servers_header_hides_nothing_in_an_error() {
    let app = Router::new().route("/", get(|| async { page("image/\u{202e}gnp", "x") }));
    let at = serve(app).await;
    let url = format!("http://{at}/");
    let result = fetch_with(&WebFetchTool::new(true), json!({ "url": url })).await;
    let said = format!("{result:?}");
    assert!(
        matches!(&result, Err(ToolError::Failed(m)) if m.is_ascii() && m.contains("gnp")),
        "{said}"
    );
}
