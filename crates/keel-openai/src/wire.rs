//! Plumbing both providers share: retry before the first byte, line
//! splitting that survives chunk boundaries, and error-text extraction.

use keel_core::{CancellationToken, ProviderError};
use reqwest::{RequestBuilder, Response, StatusCode};
use std::time::Duration;

/// How many times, and how patiently, a provider retries a request that failed
/// before the first byte arrived (connection errors, 5xx, rate limits).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetryPolicy {
    /// Total attempts, the first included (at least one is always made).
    pub tries: u32,
    /// The pause after the first failure; it doubles after each further one.
    pub base: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            tries: 3,
            base: Duration::from_millis(500),
        }
    }
}

impl RetryPolicy {
    /// Three tries with no pause between them (for tests).
    pub const fn immediate() -> Self {
        Self {
            tries: 3,
            base: Duration::ZERO,
        }
    }

    fn delay(&self, attempt: u32) -> Duration {
        self.base.saturating_mul(
            1u32.checked_shl(attempt.saturating_sub(1))
                .unwrap_or(u32::MAX),
        )
    }
}

/// How long a hosted server may send nothing before the request is given up.
pub(crate) const HOSTED_SILENCE: Duration = Duration::from_secs(10 * 60);
/// The same for a server of the user's own. It says nothing while it loads a
/// model, reads a long prompt, or works through the requests ahead of this one;
/// giving up then only sends the request to the back of the line.
pub(crate) const LOCAL_SILENCE: Duration = Duration::from_secs(30 * 60);

/// The longest silence to bear from the server at `base_url`.
pub(crate) fn silence_for(base_url: &str) -> Duration {
    let local = reqwest::Url::parse(base_url).is_ok_and(|url| {
        url.host_str().is_some_and(|host| {
            let host = host.trim_matches(['[', ']']);
            host == "localhost"
                || host
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        })
    });
    if local { LOCAL_SILENCE } else { HOSTED_SILENCE }
}

/// An HTTP client for streaming: a bounded connect time, no overall timeout
/// (a reply may run for minutes), and `silence` as the longest the server may
/// send nothing.
pub(crate) fn build_client(silence: Duration) -> Result<reqwest::Client, ProviderError> {
    crate::install_crypto_provider();
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(silence)
        .build()
        .map_err(|e| ProviderError::Other(format!("could not build the HTTP client: {e}")))
}

async fn pause(d: Duration, cancel: &CancellationToken) -> Result<(), ProviderError> {
    if d.is_zero() {
        return if cancel.is_cancelled() {
            Err(ProviderError::Cancelled)
        } else {
            Ok(())
        };
    }
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(ProviderError::Cancelled),
        _ = tokio::time::sleep(d) => Ok(()),
    }
}

/// Send the request `make` builds, retrying retryable failures per `policy`.
/// `on_status` classifies a non-success reply (status, `retry-after`, body);
/// `on_send` classifies a transport failure. Returns the first success reply.
pub(crate) async fn send_with_retry(
    policy: RetryPolicy,
    cancel: &CancellationToken,
    make: impl Fn() -> RequestBuilder,
    on_status: impl Fn(StatusCode, Option<Duration>, &str) -> ProviderError,
    on_send: impl Fn(&reqwest::Error) -> ProviderError,
) -> Result<Response, ProviderError> {
    let tries = policy.tries.max(1);
    let mut attempt = 1;
    loop {
        let sent = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(ProviderError::Cancelled),
            r = make().send() => r,
        };
        let err = match sent {
            Ok(resp) if resp.status().is_success() => return Ok(resp),
            Ok(resp) => {
                let status = resp.status();
                let retry_after = resp
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.trim().parse::<u64>().ok())
                    .map(Duration::from_secs);
                let body = resp.text().await.unwrap_or_default();
                on_status(status, retry_after, &body)
            }
            Err(e) => on_send(&e),
        };
        if attempt >= tries || !err.is_retryable() {
            return Err(err);
        }
        let wait = err.retry_after().unwrap_or_else(|| policy.delay(attempt));
        pause(wait, cancel).await?;
        attempt += 1;
    }
}

/// The human message in an error body: `{"error": "text"}`,
/// `{"error": {"message": "text"}}`, or else the (shortened) body itself.
pub(crate) fn error_message(body: &str) -> String {
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(body) {
        if let Some(s) = v.get("error").and_then(|e| e.as_str()) {
            return s.to_string();
        }
        if let Some(s) = v
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(|m| m.as_str())
        {
            return s.to_string();
        }
    }
    let t = body.trim();
    if t.is_empty() {
        "(empty reply)".to_string()
    } else {
        keel_core::util::truncate_middle(t, 300)
    }
}

/// Splits a byte stream into lines, holding a partial line (and a partial
/// UTF-8 character) until the rest arrives.
#[derive(Default)]
pub(crate) struct LineBuf {
    buf: Vec<u8>,
}

impl LineBuf {
    /// Feed bytes; get back every line they completed, without line endings.
    pub(crate) fn push(&mut self, bytes: &[u8]) -> Vec<String> {
        self.buf.extend_from_slice(bytes);
        let mut lines = Vec::new();
        while let Some(pos) = self.buf.iter().position(|b| *b == b'\n') {
            let rest = self.buf.split_off(pos + 1);
            let mut line = std::mem::replace(&mut self.buf, rest);
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            lines.push(String::from_utf8_lossy(&line).into_owned());
        }
        lines
    }

    /// What is left when the stream ends without a final newline.
    pub(crate) fn take_rest(&mut self) -> Option<String> {
        if self.buf.is_empty() {
            return None;
        }
        let line = std::mem::take(&mut self.buf);
        Some(
            String::from_utf8_lossy(&line)
                .trim_end_matches('\r')
                .to_string(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_buf_joins_split_lines_and_characters() {
        let mut b = LineBuf::default();
        let text = "héllo\r\nwörld\nrest";
        let bytes = text.as_bytes();
        let mut lines = Vec::new();
        for byte in bytes {
            lines.extend(b.push(std::slice::from_ref(byte)));
        }
        assert_eq!(lines, vec!["héllo", "wörld"]);
        assert_eq!(b.take_rest().as_deref(), Some("rest"));
        assert_eq!(b.take_rest(), None);
    }

    #[test]
    fn error_message_shapes() {
        assert_eq!(error_message(r#"{"error":"boom"}"#), "boom");
        assert_eq!(error_message(r#"{"error":{"message":"bad"}}"#), "bad");
        assert_eq!(error_message("plain text\n"), "plain text");
        assert_eq!(error_message(""), "(empty reply)");
    }

    #[test]
    fn delay_doubles() {
        let p = RetryPolicy::default();
        assert_eq!(p.delay(1), Duration::from_millis(500));
        assert_eq!(p.delay(2), Duration::from_millis(1000));
        assert_eq!(RetryPolicy::immediate().delay(3), Duration::ZERO);
    }

    #[test]
    fn a_server_on_this_machine_is_given_longer() {
        for url in [
            "http://127.0.0.1:8080/v1",
            "http://localhost:1234",
            "http://[::1]:8080/v1",
        ] {
            assert_eq!(silence_for(url), LOCAL_SILENCE, "{url}");
        }
        for url in [
            "https://api.example.com/v1",
            "http://localhost.example.com",
            "",
        ] {
            assert_eq!(silence_for(url), HOSTED_SILENCE, "{url}");
        }
    }
}
