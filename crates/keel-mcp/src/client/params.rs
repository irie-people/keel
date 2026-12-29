//! The headers a modern HTTP server may ask for: tool arguments mirrored into
//! `Mcp-Param-*`, as `x-mcp-header` in the input schema marks them.

use http::{HeaderName, HeaderValue};
use serde_json::Value;

const MARK: &str = "x-mcp-header";
/// The largest whole number a JavaScript server reads exactly.
const MAX_SAFE_INTEGER: i64 = (1 << 53) - 1;

/// One argument that is also sent as a header.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ParamHeader {
    header: HeaderName,
    /// The property names that lead to the argument.
    path: Vec<String>,
}

/// The arguments `schema` marks. An error says why the tool must be left out:
/// the specification has clients refuse a tool whose marks are wrong.
pub(crate) fn marked(schema: &Value) -> Result<Vec<ParamHeader>, String> {
    let mut found = Vec::new();
    walk(schema, &mut Vec::new(), true, &mut found)?;
    for (at, one) in found.iter().enumerate() {
        // `HeaderName` is lower case already.
        if found[..at].iter().any(|other| other.header == one.header) {
            return Err(format!("{MARK} {:?} is used twice", one.header.as_str()));
        }
    }
    Ok(found)
}

/// `reachable` is whether only `properties` lead here from the root.
fn walk(
    schema: &Value,
    path: &mut Vec<String>,
    reachable: bool,
    found: &mut Vec<ParamHeader>,
) -> Result<(), String> {
    let fields = match schema {
        Value::Object(fields) => fields,
        Value::Array(items) => {
            return items
                .iter()
                .try_for_each(|item| walk(item, path, false, found));
        }
        _ => return Ok(()),
    };
    if let Some(mark) = fields.get(MARK) {
        if !reachable || path.is_empty() {
            return Err(format!("{MARK} is set where no argument is"));
        }
        if !is_primitive(fields.get("type")) {
            return Err(format!(
                "{MARK} is set on {:?}, which is not a string, integer or boolean",
                path.join(".")
            ));
        }
        let header = mark
            .as_str()
            .filter(|name| !name.is_empty())
            .and_then(|name| HeaderName::try_from(format!("mcp-param-{name}")).ok())
            .ok_or_else(|| format!("{MARK} {mark} is not a header name"))?;
        found.push(ParamHeader {
            header,
            path: path.clone(),
        });
    }
    for (key, value) in fields {
        match key.as_str() {
            // Data, not schemas: a key in them marks nothing.
            "default" | "const" | "enum" | "examples" => {}
            // These hold schemas by a name the server chose.
            "properties" | "$defs" | "definitions" | "patternProperties" | "dependentSchemas" => {
                let Some(named) = value.as_object() else {
                    continue;
                };
                for (name, inner) in named {
                    path.push(name.clone());
                    let result = walk(inner, path, reachable && key == "properties", found);
                    path.pop();
                    result?;
                }
            }
            _ => walk(value, path, false, found)?,
        }
    }
    Ok(())
}

fn is_primitive(kind: Option<&Value>) -> bool {
    let one = |kind: &Value| matches!(kind.as_str(), Some("string" | "integer" | "boolean"));
    match kind {
        // `["string", "null"]` is a string that may be left out.
        Some(Value::Array(kinds)) => {
            let mut kinds = kinds.iter().filter(|k| k.as_str() != Some("null"));
            kinds.next().is_some_and(one) && kinds.next().is_none()
        }
        Some(kind) => one(kind),
        None => false,
    }
}

/// The headers for one call. An argument that is missing or null has none.
pub(crate) fn headers(marks: &[ParamHeader], arguments: &Value) -> Vec<(HeaderName, HeaderValue)> {
    marks
        .iter()
        .filter_map(|mark| {
            let value = mark
                .path
                .iter()
                .try_fold(arguments, |value, key| value.get(key))?;
            let text = match value {
                Value::String(text) => text.clone(),
                Value::Bool(on) => on.to_string(),
                Value::Number(_) => whole(value)?.to_string(),
                _ => return None,
            };
            Some((mark.header.clone(), encode(&text)?))
        })
        .collect()
}

fn whole(value: &Value) -> Option<i64> {
    let number = value.as_i64().or_else(|| {
        let float = value.as_f64().filter(|f| f.fract() == 0.0)?;
        (float.abs() <= MAX_SAFE_INTEGER as f64).then_some(float as i64)
    })?;
    (-MAX_SAFE_INTEGER..=MAX_SAFE_INTEGER)
        .contains(&number)
        .then_some(number)
}

/// `text` as a header value: as it is when that is safe, else in the
/// specification's `=?base64?...?=` form.
pub(crate) fn encode(text: &str) -> Option<HeaderValue> {
    let plain = text
        .bytes()
        .all(|b| b == b'\t' || (b' '..=b'~').contains(&b))
        && text.trim_matches([' ', '\t']) == text
        && !(text.starts_with("=?base64?") && text.ends_with("?="));
    if plain {
        HeaderValue::from_str(text).ok()
    } else {
        HeaderValue::from_str(&format!("=?base64?{}?=", base64(text.as_bytes()))).ok()
    }
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let byte = |i: usize| u32::from(chunk.get(i).copied().unwrap_or(0));
        let bits = byte(0) << 16 | byte(1) << 8 | byte(2);
        for i in 0..4 {
            if i <= chunk.len() {
                let six = (bits >> (18 - 6 * i)) & 63;
                out.push(char::from(ALPHABET[six as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn values_are_encoded_as_the_specification_shows() {
        for (text, want) in [
            ("us-west1", "us-west1"),
            ("Hello, 世界", "=?base64?SGVsbG8sIOS4lueVjA==?="),
            (" padded ", "=?base64?IHBhZGRlZCA=?="),
            ("line1\nline2", "=?base64?bGluZTEKbGluZTI=?="),
            ("=?base64?literal?=", "=?base64?PT9iYXNlNjQ/bGl0ZXJhbD89?="),
        ] {
            assert_eq!(encode(text).unwrap(), want, "{text:?}");
        }
    }

    #[test]
    fn marked_arguments_become_headers() {
        let marks = marked(&json!({"type": "object", "properties": {
            "region": {"type": "string", "x-mcp-header": "Region"},
            "deep": {"type": "object", "properties": {
                "n": {"type": ["integer", "null"], "x-mcp-header": "N"}}},
            "dry": {"type": "boolean", "x-mcp-header": "Dry"},
            // An argument that happens to have the mark's name is no mark.
            "x-mcp-header": {"type": "string"},
        }}))
        .unwrap();
        let sent = |arguments: Value| {
            let mut sent: Vec<String> = headers(&marks, &arguments)
                .into_iter()
                .map(|(k, v)| format!("{k}={}", v.to_str().unwrap()))
                .collect();
            sent.sort();
            sent
        };
        assert_eq!(
            sent(json!({"region": "eu", "deep": {"n": 42.0}, "dry": true})),
            [
                "mcp-param-dry=true",
                "mcp-param-n=42",
                "mcp-param-region=eu"
            ]
        );
        assert!(sent(json!({"region": null, "deep": {}})).is_empty());
    }

    #[test]
    fn wrong_marks_are_refused() {
        for properties in [
            json!({"a": {"type": "string", "x-mcp-header": ""}}),
            json!({"a": {"type": "string", "x-mcp-header": "a b"}}),
            json!({"a": {"type": "number", "x-mcp-header": "A"}}),
            json!({"a": {"type": "array", "items": {"type": "string", "x-mcp-header": "A"}}}),
            json!({"a": {"type": "string", "x-mcp-header": "A"},
                   "b": {"type": "string", "x-mcp-header": "a"}}),
        ] {
            let schema = json!({"type": "object", "properties": properties});
            assert!(marked(&schema).is_err(), "{schema}");
        }
    }
}
