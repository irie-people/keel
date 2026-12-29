//! One fetch: check the URL, resolve and judge its host, connect to what was
//! judged, follow redirects the same way, read at most so much.

use super::address;
use super::convert;
use keel_core::ToolError;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::{StatusCode, header};
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::ops::Deref;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use url::{Host, Url};

const MAX_REDIRECTS: usize = 5;
/// The most bytes read of a body.
pub(super) const MAX_BODY: usize = 5_000_000;
/// The longest a host name can be.
pub(super) const MAX_HOST: usize = 253;
const USER_AGENT: &str = concat!("keel/", env!("CARGO_PKG_VERSION"));

pub(super) type Looked = Pin<Box<dyn Future<Output = io::Result<Vec<SocketAddr>>> + Send>>;
/// Turns a host name and a port into addresses.
pub(super) type Lookup = Arc<dyn Fn(String, u16) -> Looked + Send + Sync>;
/// Says why an address may not be reached.
pub(super) type Judge = Arc<dyn Fn(SocketAddr) -> Option<&'static str> + Send + Sync>;

/// How the tool reaches out; tests put their own parts in.
#[derive(Clone)]
pub(super) struct Net {
    pub(super) lookup: Lookup,
    /// What the user's settings refuse.
    pub(super) judge: Judge,
    /// What is refused of an address for it to count as public.
    pub(super) public: Judge,
}

#[derive(Debug, thiserror::Error)]
pub(super) enum WebError {
    #[error("not a URL: {0}")]
    BadUrl(String),
    #[error("only http and https URLs can be fetched, not {0}")]
    Scheme(String),
    #[error("a URL with a user name or password is refused")]
    Credentials,
    #[error("a URL with a line break, tab or other control character is refused")]
    Control,
    #[error("the host name is over {MAX_HOST} characters, more than any name has")]
    LongHost,
    #[error("cannot resolve {host}: {why}")]
    Lookup { host: String, why: String },
    // The kind only: the address would tell the model about an inside network.
    #[error("{host} is refused: it is a {kind} address")]
    Refused { host: String, kind: &'static str },
    #[error("more than {MAX_REDIRECTS} redirects")]
    TooManyRedirects,
    #[error("the request failed: {0}")]
    Request(String),
    #[error("cannot read a page of type {kind} ({size}): only HTML, text, JSON and XML")]
    Type { kind: String, size: String },
    #[error("the server sent the page compressed ({0}), which was not asked for")]
    Encoding(String),
    #[error("the conversion was stopped")]
    Stopped,
}

impl From<WebError> for ToolError {
    fn from(e: WebError) -> Self {
        let text = e.to_string();
        match e {
            WebError::BadUrl(_)
            | WebError::Scheme(_)
            | WebError::Credentials
            | WebError::Control
            | WebError::LongHost => ToolError::InvalidInput(text),
            WebError::Refused { .. } => ToolError::PermissionDenied(text),
            _ => ToolError::Failed(text),
        }
    }
}

impl From<reqwest::Error> for WebError {
    fn from(e: reqwest::Error) -> Self {
        let mut text = e.to_string();
        let mut source = std::error::Error::source(&e);
        while let Some(s) = source {
            text.push_str(&format!(": {s}"));
            source = s.source();
        }
        WebError::Request(text)
    }
}

/// A page as text.
pub(super) struct Fetched {
    /// The Markdown of an HTML page, or another body as it came: see `html`.
    pub(super) text: String,
    /// Whether the converter made the text, and so already cleaned it.
    pub(super) html: bool,
    pub(super) status: StatusCode,
    /// The last URL, when it is not the one asked for.
    pub(super) redirected_to: Option<String>,
    /// The body was longer than is read.
    pub(super) cut: bool,
    /// The Markdown reached its own cap.
    pub(super) capped: bool,
    /// How many hidden characters were left out of the text.
    pub(super) dropped: usize,
}

/// An HTML page and how to read it. It reads as its text.
pub(super) struct Html {
    pub(super) text: String,
    /// Served as XHTML, where `<x/>` closes any element.
    pub(super) xml: bool,
    /// Set by the converter when it stopped writing at its cap.
    pub(super) capped: AtomicBool,
    /// Set by the converter: how many hidden characters it left out.
    pub(super) dropped: AtomicUsize,
}

impl Deref for Html {
    type Target = str;

    fn deref(&self) -> &str {
        &self.text
    }
}

/// Answers every lookup with the addresses already judged, so the connection
/// cannot go anywhere a second lookup might name.
struct Pinned(Vec<SocketAddr>);

impl Resolve for Pinned {
    fn resolve(&self, _name: Name) -> Resolving {
        let addrs = self.0.clone();
        Box::pin(async move { Ok(Box::new(addrs.into_iter()) as Addrs) })
    }
}

impl Net {
    pub(super) fn new(allow_local: bool) -> Self {
        Self {
            lookup: Arc::new(|host: String, port| {
                Box::pin(async move {
                    let found = tokio::net::lookup_host((host.as_str(), port)).await?;
                    Ok(found.collect())
                })
            }),
            judge: Arc::new(move |a: SocketAddr| address::refusal(a.ip(), allow_local)),
            public: Arc::new(|a: SocketAddr| address::refusal(a.ip(), false)),
        }
    }

    /// The addresses `url` may be fetched from. One bad address refuses the
    /// host: it could be the one connected to.
    pub(super) async fn addresses(&self, url: &Url) -> Result<Vec<SocketAddr>, WebError> {
        if !matches!(url.scheme(), "http" | "https") {
            return Err(WebError::Scheme(format!("{}:", url.scheme())));
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(WebError::Credentials);
        }
        let port = url.port_or_known_default().unwrap_or(80);
        let (host, addrs) = match url.host() {
            Some(Host::Ipv4(ip)) => (ip.to_string(), vec![SocketAddr::new(ip.into(), port)]),
            Some(Host::Ipv6(ip)) => (ip.to_string(), vec![SocketAddr::new(ip.into(), port)]),
            Some(Host::Domain(name)) if name.trim_end_matches('.').len() > MAX_HOST => {
                return Err(WebError::LongHost);
            }
            Some(Host::Domain(name)) => {
                let found = (self.lookup)(name.to_string(), port).await;
                let found = found.map_err(|e| WebError::Lookup {
                    host: name.to_string(),
                    why: e.to_string(),
                })?;
                (name.to_string(), found)
            }
            None => return Err(WebError::BadUrl(url.to_string())),
        };
        if addrs.is_empty() {
            return Err(WebError::Lookup {
                host,
                why: "no address".to_string(),
            });
        }
        for &addr in &addrs {
            if let Some(kind) = (self.judge)(addr) {
                return Err(WebError::Refused { host, kind });
            }
        }
        // A name that is both public and local could be served by either.
        let local: Vec<&'static str> = addrs.iter().filter_map(|&a| (self.public)(a)).collect();
        if let Some(&kind) = local.first()
            && local.len() < addrs.len()
        {
            return Err(WebError::Refused { host, kind });
        }
        Ok(addrs)
    }

    async fn get(&self, url: &Url, addrs: Vec<SocketAddr>) -> Result<reqwest::Response, WebError> {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        // A client per hop, so its resolver holds this hop's addresses. A
        // proxy would resolve the name itself, so none is used.
        let client = reqwest::Client::builder()
            .dns_resolver(Pinned(addrs))
            .redirect(reqwest::redirect::Policy::none())
            .referer(false)
            .no_proxy()
            .user_agent(USER_AGENT)
            .build()?;
        let response = client
            .get(url.clone())
            .header(
                header::ACCEPT,
                "text/html, text/*, application/json, */*;q=0.5",
            )
            .header(header::ACCEPT_ENCODING, "identity")
            .send()
            .await?;
        Ok(response)
    }

    pub(super) async fn fetch(&self, url: &str) -> Result<Fetched, WebError> {
        // The parser drops some of these, and so reads another URL than shown.
        if url.contains(char::is_control) {
            return Err(WebError::Control);
        }
        let mut url = Url::parse(url).map_err(|e| WebError::BadUrl(e.to_string()))?;
        let mut hops = 0;
        // Whether any hop so far was out on the network.
        let mut seen_public = false;
        let response = loop {
            let addrs = self.addresses(&url).await?;
            // Once a public page has had a say, this machine is closed.
            let local = addrs.iter().find_map(|&a| (self.public)(a));
            if let Some(kind) = local.filter(|_| seen_public) {
                return Err(WebError::Refused {
                    host: url.host_str().unwrap_or_default().to_string(),
                    kind,
                });
            }
            seen_public |= addrs.iter().any(|&a| (self.public)(a).is_none());
            let response = self.get(&url, addrs).await?;
            let status = response.status().as_u16();
            let location = response.headers().get(header::LOCATION);
            match location.filter(|_| matches!(status, 301 | 302 | 303 | 307 | 308)) {
                None => break response,
                Some(_) if hops == MAX_REDIRECTS => return Err(WebError::TooManyRedirects),
                Some(to) => {
                    let to = String::from_utf8_lossy(to.as_bytes());
                    url = url.join(&to).map_err(|e| WebError::BadUrl(e.to_string()))?;
                    hops += 1;
                }
            }
        };
        read(response, (hops > 0).then(|| url.to_string())).await
    }
}

struct SetOnDrop(Arc<AtomicBool>);

impl Drop for SetOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// What a body of this content type is: `Some(true)` for HTML, `Some(false)`
/// for text passed as it is, `None` for anything else.
fn html_or_text(kind: &str) -> Option<bool> {
    match kind {
        "text/html" | "application/xhtml+xml" => Some(true),
        "application/json" | "application/xml" => Some(false),
        _ if kind.starts_with("text/") => Some(false),
        _ if kind.ends_with("+json") || kind.ends_with("+xml") => Some(false),
        _ => None,
    }
}

async fn read(
    mut response: reqwest::Response,
    redirected_to: Option<String>,
) -> Result<Fetched, WebError> {
    let status = response.status();
    let text_of = |name| {
        let value = response.headers().get(name)?;
        Some(String::from_utf8_lossy(value.as_bytes()).into_owned())
    };
    let kind = text_of(header::CONTENT_TYPE).unwrap_or_default();
    let kind = kind.split(';').next().unwrap_or("").trim().to_lowercase();
    let encoding = text_of(header::CONTENT_ENCODING);
    let Some(is_html) = html_or_text(&kind) else {
        return Err(WebError::Type {
            kind: if kind.is_empty() {
                "not given".to_string()
            } else {
                kind.escape_default().to_string()
            },
            size: response
                .content_length()
                .map_or_else(|| "size unknown".to_string(), |n| format!("{n} bytes")),
        });
    };
    if let Some(e) = encoding.filter(|e| !e.eq_ignore_ascii_case("identity")) {
        return Err(WebError::Encoding(e.escape_default().to_string()));
    }

    let mut body = Vec::new();
    let mut cut = false;
    while let Some(chunk) = response.chunk().await? {
        let room = MAX_BODY - body.len();
        body.extend_from_slice(&chunk[..chunk.len().min(room)]);
        if chunk.len() > room {
            cut = true;
            break;
        }
    }
    let mut text = String::from_utf8_lossy(&body).into_owned();
    let (mut capped, mut dropped) = (false, 0);
    if is_html {
        // Off the async threads: a large page takes a while to parse.
        // Dropping this future, at the time limit or a cancel, stops the
        // thread within one piece of the page.
        let stop = SetOnDrop(Arc::new(AtomicBool::new(false)));
        let flag = stop.0.clone();
        let page = Html {
            text,
            xml: kind == "application/xhtml+xml",
            capped: AtomicBool::new(false),
            dropped: AtomicUsize::new(0),
        };
        let converted = tokio::task::spawn_blocking(move || {
            let markdown = convert::markdown(&page, &flag);
            (
                markdown,
                page.capped.into_inner(),
                page.dropped.into_inner(),
            )
        })
        .await
        .map_err(|e| WebError::Request(e.to_string()))?;
        text = converted.0.ok_or(WebError::Stopped)?;
        capped = converted.1;
        dropped = converted.2;
    }
    Ok(Fetched {
        text,
        html: is_html,
        status,
        redirected_to,
        cut,
        capped,
        dropped,
    })
}
