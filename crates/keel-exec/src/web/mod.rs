//! The `WebFetch` tool: one page as text, from an address that was checked
//! first. The page is picked by a model that may have read hostile text, so
//! every hop is resolved, judged and then connected to as judged.
//!
//! What an address cannot tell: whether a public one is this machine's own,
//! or a neighbour's global IPv6 address on the same network. Both pass.

mod address;
mod convert;
mod fetch;
mod page;
mod writer;

use crate::text::printable;
use fetch::{Fetched, MAX_HOST, Net};
use keel_core::util::truncate_middle;
use keel_core::{AccessKind, Tool, ToolContext, ToolError, ToolOutput, ToolSpec, async_trait};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;
use url::Url;

/// The longest a whole fetch may take, redirects included.
const TIME_LIMIT: Duration = Duration::from_secs(30);

/// Fetches a web page for the model. No model is called.
pub struct WebFetchTool {
    net: Net,
}

impl WebFetchTool {
    /// `allow_local` lets it reach servers on this machine.
    pub fn new(allow_local: bool) -> Self {
        Self {
            net: Net::new(allow_local),
        }
    }
}

#[derive(Deserialize)]
struct Input {
    url: String,
    #[serde(default)]
    max_chars: Option<usize>,
    #[serde(default)]
    start: Option<usize>,
}

#[async_trait]
impl Tool for WebFetchTool {
    fn name(&self) -> &str {
        "WebFetch"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "WebFetch",
            "Fetch a page as Markdown or text. A final [keel: line is not the page's.",
            json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string" },
                    "max_chars": { "type": "integer" },
                    "start": { "type": "integer" }
                },
                "required": ["url"]
            }),
        )
    }

    fn access(&self, _input: &Value) -> AccessKind {
        AccessKind::Execute
    }

    fn describe(&self, input: &Value) -> String {
        let url = input.get("url").and_then(Value::as_str).unwrap_or("");
        format!("WebFetch {}", shown(url))
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let input: Input =
            serde_json::from_value(input).map_err(|e| ToolError::InvalidInput(e.to_string()))?;
        let fetched = tokio::select! {
            biased;
            () = ctx.cancel.cancelled() => return Err(ToolError::Cancelled),
            r = tokio::time::timeout(TIME_LIMIT, self.net.fetch(&input.url)) => {
                r.map_err(|_| ToolError::Timeout(TIME_LIMIT))??
            }
        };
        let Fetched {
            text,
            html,
            status,
            redirected_to,
            cut,
            capped,
            dropped,
        } = fetched;
        // The converter has cleaned a page; every other body is cleaned here.
        let (text, dropped) = if html {
            (text, dropped)
        } else {
            printable(&text)
        };
        let start = input.start.unwrap_or(0);
        let page::Page {
            body,
            notes: extent,
        } = page::page(&text, start, input.max_chars, &ctx.limits);
        let mut notes = Vec::new();
        if let Some(url) = redirected_to {
            notes.push(format!("redirected to {}", truncate_middle(&url, 150)));
        }
        notes.extend(extent);
        if dropped > 0 {
            notes.push(format!("hidden characters dropped: {dropped}"));
        }
        if capped {
            notes.push("the text reached its limit and was cut".to_string());
        }
        if cut {
            notes.push("the page is longer than 5 MB; the rest was not read".to_string());
        }
        let out = page::closed(body, status, &notes);
        let result = if status.is_success() {
            ToolOutput::text(out)
        } else {
            ToolOutput::error(out)
        };
        Ok(result.with_display(format!("HTTP {}", status.as_u16())))
    }
}

/// The most of a URL's path and query the prompt shows.
const SHOWN: usize = 80;

/// The URL for the permission prompt, as it will be parsed: the host first and
/// whole, then the rest, with a count of what is cut.
fn shown(url: &str) -> String {
    let printable = |s: &str| s.chars().filter(|c| !c.is_control()).collect::<String>();
    let Ok(parsed) = Url::parse(url) else {
        return format!("(not a URL) {}", truncate_middle(&printable(url), 120));
    };
    let host = parsed.host_str().unwrap_or("(no host)");
    let long = host.trim_end_matches('.').len();
    if long > MAX_HOST {
        return format!("(will be refused: a host name of {long} characters)");
    }
    let port = parsed.port().map_or_else(String::new, |p| format!(":{p}"));
    let rest = &parsed[url::Position::BeforePath..];
    let cut = rest.chars().count().saturating_sub(SHOWN);
    let mut rest: String = rest.chars().take(SHOWN).collect();
    if cut > 0 {
        rest.push_str(&format!("… [{cut} more characters]"));
    }
    let scheme = truncate_middle(parsed.scheme(), 20);
    let mut out = format!("{host}{port} ({scheme}) {rest}");
    if url.contains(char::is_control) {
        out.push_str(" (will be refused: control character)");
    }
    out
}

#[cfg(test)]
mod tests;
