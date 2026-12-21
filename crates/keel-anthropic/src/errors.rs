//! Classifying the API's errors into [`ProviderError`], once.

use http::{HeaderMap, StatusCode};
use keel_core::ProviderError;
use serde_json::Value;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// A failed HTTP response, classified.
pub(crate) struct HttpFailure {
    pub error: ProviderError,
    /// False when the server said not to retry (`x-should-retry: false`) or
    /// the failure cannot get better by waiting.
    pub retry: bool,
}

/// The `error.type`, `error.message` and error code of an error body.
struct ErrorBody {
    kind: String,
    message: String,
    code: Option<String>,
    request_id: Option<String>,
}

fn parse_error_body(body: &[u8]) -> ErrorBody {
    let v: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let err = v.get("error").unwrap_or(&Value::Null);
    let text = |x: Option<&Value>| x.and_then(Value::as_str).map(str::to_string);
    let message = text(err.get("message")).unwrap_or_else(|| {
        let raw = String::from_utf8_lossy(body);
        keel_core::util::truncate_middle(raw.trim(), 500)
    });
    ErrorBody {
        kind: text(err.get("type")).unwrap_or_default(),
        message,
        code: text(err.get("details").and_then(|d| d.get("error_code"))),
        request_id: text(v.get("request_id")),
    }
}

/// Classify a non-success response. `model` is the requested model id, used
/// to tell a missing model from a missing route on 404.
pub(crate) fn classify_http(
    status: StatusCode,
    headers: &HeaderMap,
    body: &[u8],
    model: &str,
) -> HttpFailure {
    let parsed = parse_error_body(body);
    let request_id = headers
        .get("request-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
        .or(parsed.request_id.clone());
    let mut message = parsed.message.clone();
    if let Some(id) = &request_id {
        message.push_str(&format!(" (request id {id})"));
    }
    let should_retry = headers
        .get("x-should-retry")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim().eq_ignore_ascii_case("true"));

    let (error, retryable) = match status.as_u16() {
        400 if parsed
            .message
            .to_ascii_lowercase()
            .contains("prompt is too long") =>
        {
            (ProviderError::ContextTooLong(message), false)
        }
        400 => (ProviderError::InvalidRequest(message), false),
        401 | 403 => (ProviderError::Auth(message), false),
        402 => (ProviderError::Other(format!("billing: {message}")), false),
        404 if !model.is_empty() && parsed.message.contains(model) => {
            (ProviderError::UnknownModel(message), false)
        }
        404 => (ProviderError::InvalidRequest(message), false),
        413 => (ProviderError::ContextTooLong(message), false),
        429 if parsed.code.as_deref() == Some("enforced_spend_limit_reached") => (
            ProviderError::Other(format!("spend limit reached: {message}")),
            false,
        ),
        429 => (
            ProviderError::RateLimited {
                retry_after: retry_after(headers),
                message,
            },
            true,
        ),
        529 => (ProviderError::Overloaded(message), true),
        408 | 500..=599 => (
            ProviderError::Server {
                status: status.as_u16(),
                message,
            },
            true,
        ),
        _ if parsed.kind == "overloaded_error" => (ProviderError::Overloaded(message), true),
        s => (ProviderError::Other(format!("HTTP {s}: {message}")), false),
    };
    HttpFailure {
        error,
        retry: retryable && should_retry != Some(false),
    }
}

/// The error an `event: error` frame in a stream stands for.
pub(crate) fn classify_stream_error(data: &str) -> ProviderError {
    let parsed = parse_error_body(data.as_bytes());
    let message = parsed.message;
    match parsed.kind.as_str() {
        "overloaded_error" => ProviderError::Overloaded(message),
        "rate_limit_error" => ProviderError::RateLimited {
            retry_after: None,
            message,
        },
        "api_error" => ProviderError::Server {
            status: 500,
            message,
        },
        "invalid_request_error" => ProviderError::InvalidRequest(message),
        "authentication_error" => ProviderError::Auth(message),
        "" => ProviderError::Stream(message),
        kind => ProviderError::Stream(format!("{kind}: {message}")),
    }
}

/// `retry-after` as seconds or an HTTP date.
pub(crate) fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let v = headers.get("retry-after")?.to_str().ok()?.trim();
    if let Ok(secs) = v.parse::<f64>() {
        return Duration::try_from_secs_f64(secs).ok();
    }
    let at = parse_http_date(v)?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    Some(Duration::from_secs(at.saturating_sub(now)))
}

/// Seconds since the epoch of an IMF-fixdate (`Sun, 06 Nov 1994 08:49:37 GMT`).
fn parse_http_date(s: &str) -> Option<u64> {
    let rest = s.split_once(", ")?.1;
    let parts: Vec<&str> = rest.split(' ').collect();
    let [day, month, year, time, "GMT"] = parts.as_slice() else {
        return None;
    };
    let day: u64 = day.parse().ok()?;
    let month = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ]
    .iter()
    .position(|m| m == month)? as u64
        + 1;
    let year: i64 = year.parse().ok()?;
    let hms: Vec<u64> = time
        .split(':')
        .map(|p| p.parse().ok())
        .collect::<Option<_>>()?;
    let [h, m, sec] = hms.as_slice() else {
        return None;
    };
    // Days since the epoch from the civil date (the public-domain days_from_civil algorithm).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86_400 + (*h as i64) * 3600 + (*m as i64) * 60 + *sec as i64;
    u64::try_from(secs).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use http::HeaderValue;

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(*k, HeaderValue::from_str(v).unwrap());
        }
        h
    }

    fn body(kind: &str, message: &str) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "type": "error", "error": {"type": kind, "message": message}, "request_id": "req_body"
        }))
        .unwrap()
    }

    #[test]
    fn prompt_too_long_is_context_too_long() {
        let f = classify_http(
            StatusCode::BAD_REQUEST,
            &headers(&[("request-id", "req_1")]),
            &body(
                "invalid_request_error",
                "prompt is too long: 1200000 tokens > 1000000 maximum",
            ),
            "claude-opus-5-5",
        );
        assert!(matches!(&f.error, ProviderError::ContextTooLong(m) if m.contains("req_1")));
        assert!(!f.retry);
        let f = classify_http(
            StatusCode::PAYLOAD_TOO_LARGE,
            &HeaderMap::new(),
            b"too big",
            "m",
        );
        assert!(matches!(f.error, ProviderError::ContextTooLong(_)));
    }

    #[test]
    fn statuses_map() {
        let m = "claude-opus-5-5";
        let c = |s: u16, b: &[u8]| {
            classify_http(StatusCode::from_u16(s).unwrap(), &HeaderMap::new(), b, m)
        };
        assert!(matches!(
            c(400, &body("invalid_request_error", "bad")).error,
            ProviderError::InvalidRequest(_)
        ));
        assert!(matches!(
            c(403, &body("permission_error", "no")).error,
            ProviderError::Auth(_)
        ));
        assert!(matches!(
            c(404, &body("not_found_error", "model: claude-opus-5-5")).error,
            ProviderError::UnknownModel(_)
        ));
        assert!(matches!(
            c(404, &body("not_found_error", "no route")).error,
            ProviderError::InvalidRequest(_)
        ));
        let f = c(529, &body("overloaded_error", "Overloaded"));
        assert!(matches!(f.error, ProviderError::Overloaded(_)) && f.retry);
        let f = c(503, b"<html>");
        assert!(matches!(f.error, ProviderError::Server { status: 503, .. }) && f.retry);
        let f = classify_http(
            StatusCode::INTERNAL_SERVER_ERROR,
            &headers(&[("x-should-retry", "false")]),
            &body("api_error", "x"),
            m,
        );
        assert!(!f.retry);
        assert_eq!(
            c(400, &body("invalid_request_error", "bad"))
                .error
                .to_string(),
            "invalid request: bad (request id req_body)"
        );
    }

    #[test]
    fn spend_limit_is_not_a_rate_limit() {
        let b = serde_json::to_vec(&serde_json::json!({
            "type": "error",
            "error": {"type": "rate_limit_error", "message": "You have reached your API usage limits",
                      "details": {"error_code": "enforced_spend_limit_reached"}}
        }))
        .unwrap();
        let f = classify_http(StatusCode::TOO_MANY_REQUESTS, &HeaderMap::new(), &b, "m");
        assert!(
            matches!(&f.error, ProviderError::Other(m) if m.starts_with("spend limit reached: "))
        );
        assert!(!f.retry);
    }

    #[test]
    fn retry_after_seconds_and_dates() {
        assert_eq!(
            retry_after(&headers(&[("retry-after", "7")])),
            Some(Duration::from_secs(7))
        );
        assert_eq!(
            retry_after(&headers(&[(
                "retry-after",
                "Sun, 06 Nov 1994 08:49:37 GMT"
            )])),
            Some(Duration::ZERO)
        );
        assert_eq!(
            parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT"),
            Some(784_111_777)
        );
        assert_eq!(retry_after(&headers(&[("retry-after", "soon")])), None);
    }

    #[test]
    fn stream_errors_classify_by_type() {
        let e = |k: &str| classify_stream_error(&String::from_utf8(body(k, "m")).unwrap());
        assert!(matches!(
            e("overloaded_error"),
            ProviderError::Overloaded(_)
        ));
        assert!(matches!(
            e("rate_limit_error"),
            ProviderError::RateLimited { .. }
        ));
        assert!(matches!(
            e("api_error"),
            ProviderError::Server { status: 500, .. }
        ));
        assert!(matches!(
            e("invalid_request_error"),
            ProviderError::InvalidRequest(_)
        ));
        assert!(matches!(e("authentication_error"), ProviderError::Auth(_)));
        assert!(matches!(e("weird_error"), ProviderError::Stream(_)));
    }
}
