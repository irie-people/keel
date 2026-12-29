//! From a config entry to what is started or called: which transport it means,
//! and `${NAME}` filled from the environment.

use super::error::McpError;
use keel_core::config::McpServerConfig;
use keel_core::util;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use url::Url;

/// A server's config with every value filled in.
#[derive(Clone, PartialEq)]
pub(crate) enum Plan {
    Stdio(StdioPlan),
    Http(HttpPlan),
}

#[derive(Clone, PartialEq)]
pub(crate) struct StdioPlan {
    pub command: PathBuf,
    /// The command as the config writes it: a message must not show a filled
    /// value, which may be a secret.
    pub shown: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub cwd: PathBuf,
    /// The folder as the config writes it, for the same reason.
    pub shown_cwd: String,
}

#[derive(Clone, PartialEq)]
pub(crate) struct HttpPlan {
    pub url: Url,
    pub headers: BTreeMap<String, String>,
}

/// How one value of the config becomes what is used.
type Fill<'a> = &'a dyn Fn(&str) -> Result<String, McpError>;

impl Plan {
    /// Read `config`. `cwd` is the session's folder; `lookup` is the
    /// environment, which a `literal` entry is not filled from.
    pub(crate) fn read(
        config: &McpServerConfig,
        cwd: &Path,
        lookup: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Plan, McpError> {
        let kind = match config.kind.as_deref() {
            Some(kind) => kind,
            None if config.command.is_some() => "stdio",
            None if config.url.is_some() => "http",
            None => {
                return Err(McpError::Config(
                    "the config names neither a command nor a url".into(),
                ));
            }
        };
        let fill = |text: &str| {
            if config.literal {
                Ok(text.to_string())
            } else {
                fill(text, lookup)
            }
        };
        match kind {
            "stdio" => Self::stdio(config, cwd, &fill).map(Plan::Stdio),
            "http" | "streamable-http" | "streamable_http" => {
                Self::http(config, &fill).map(Plan::Http)
            }
            "sse" => Err(McpError::Config(
                "the old SSE transport is not supported: use the server's streamable HTTP \
                 endpoint with \"type\": \"http\""
                    .into(),
            )),
            other => Err(McpError::Config(format!(
                "unknown server type {other:?}: use \"stdio\" or \"http\""
            ))),
        }
    }

    fn stdio(
        config: &McpServerConfig,
        session: &Path,
        fill: Fill<'_>,
    ) -> Result<StdioPlan, McpError> {
        let shown = config.command.clone().unwrap_or_default();
        let command = fill(&shown)?;
        if command.trim().is_empty() {
            return Err(McpError::Config("a stdio server needs a command".into()));
        }
        let cwd = match &config.cwd {
            Some(cwd) => util::absolute(session, &fill(cwd)?),
            None => session.to_path_buf(),
        };
        // A bare name is looked up on the PATH; one with a folder in it is a
        // file, relative to where the server starts.
        let command = if command.contains('/') {
            util::absolute(&cwd, &command)
        } else {
            PathBuf::from(command)
        };
        Ok(StdioPlan {
            command,
            shown,
            args: config
                .args
                .iter()
                .map(|arg| fill(arg))
                .collect::<Result<_, _>>()?,
            env: fill_map(&config.env, fill)?,
            shown_cwd: match &config.cwd {
                Some(shown) => shown.clone(),
                None => cwd.display().to_string(),
            },
            cwd,
        })
    }

    fn http(config: &McpServerConfig, fill: Fill<'_>) -> Result<HttpPlan, McpError> {
        let shown = config.url.as_deref().unwrap_or_default();
        if shown.is_empty() {
            return Err(McpError::Config("an http server needs a url".into()));
        }
        let url = Url::parse(&fill(shown)?)
            .ok()
            .filter(|url| matches!(url.scheme(), "http" | "https"))
            .ok_or_else(|| McpError::Config(format!("not an http url: {shown}")))?;
        Ok(HttpPlan {
            url,
            headers: fill_map(&config.headers, fill)?,
        })
    }
}

fn fill_map(
    map: &BTreeMap<String, String>,
    fill: Fill<'_>,
) -> Result<BTreeMap<String, String>, McpError> {
    map.iter()
        .map(|(key, value)| Ok((key.clone(), fill(value)?)))
        .collect()
}

/// Fill `${NAME}` and `${NAME:-default}` in `text`. As in a shell, the default
/// stands in for a name that is unset or empty. A name with neither a value
/// nor a default is an error, so no server starts with an empty secret.
/// Anything else that starts with `$` is left as it is.
pub(crate) fn fill(
    text: &str,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<String, McpError> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let inside = &rest[start + 2..];
        let Some(end) = closing_brace(inside) else {
            out.push_str(&rest[start..]);
            return Ok(out);
        };
        let body = &inside[..end];
        let (name, default) = match body.split_once(":-") {
            Some((name, default)) => (name, Some(default)),
            None => (body, None),
        };
        if is_name(name) {
            match (lookup(name).filter(|v| !v.is_empty()), default) {
                (Some(value), _) => out.push_str(&value),
                (None, Some(default)) => out.push_str(&fill(default, lookup)?),
                (None, None) => {
                    return Err(McpError::Config(format!(
                        "the environment variable {name} is not set"
                    )));
                }
            }
        } else {
            out.push_str(&rest[start..start + 2 + end + 1]);
        }
        rest = &inside[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// Where the brace that `${` opened closes, past any `${...}` inside.
fn closing_brace(text: &str) -> Option<usize> {
    let mut depth = 0usize;
    let mut before = ' ';
    for (at, c) in text.char_indices() {
        match c {
            '{' if before == '$' => depth += 1,
            '}' if depth == 0 => return Some(at),
            '}' => depth -= 1,
            _ => {}
        }
        before = c;
    }
    None
}

fn is_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(name: &str) -> Option<String> {
        match name {
            "TOKEN" => Some("s3cret".into()),
            "EMPTY" => Some(String::new()),
            _ => None,
        }
    }

    fn filled(text: &str) -> String {
        fill(text, &env).unwrap()
    }

    #[test]
    fn names_and_defaults_are_filled() {
        assert_eq!(filled("Bearer ${TOKEN}!"), "Bearer s3cret!");
        assert_eq!(filled("${TOKEN:-x}${NOPE:-y}"), "s3crety");
        assert_eq!(filled("${NOPE:-}"), "");
        assert_eq!(filled("${EMPTY:-z}"), "z");
        assert_eq!(filled("${NOPE:-${TOKEN}/a}b"), "s3cret/ab");
        // Not ours to fill.
        assert_eq!(filled("$TOKEN ${x%.*} ${open"), "$TOKEN ${x%.*} ${open");
    }

    #[test]
    fn a_name_without_a_value_is_an_error_that_says_which() {
        for text in ["${NOPE}", "a ${TOKEN} ${NOPE}", "${OTHER:-${NOPE}}"] {
            let err = fill(text, &env).unwrap_err().to_string();
            assert_eq!(err, "the environment variable NOPE is not set");
        }
        let err = fill("${EMPTY}", &env).unwrap_err().to_string();
        assert!(err.contains("EMPTY"), "{err}");
    }

    fn read(config: McpServerConfig) -> Result<Plan, McpError> {
        Plan::read(&config, Path::new("/home/alice/work"), &env)
    }

    #[test]
    fn a_stdio_entry_is_filled_everywhere() {
        let plan = read(McpServerConfig {
            command: Some("./bin/${NOPE:-serve}".into()),
            args: vec!["--key=${TOKEN}".into()],
            env: [("KEY".to_string(), "${TOKEN}".to_string())].into(),
            cwd: Some("sub".into()),
            ..McpServerConfig::default()
        });
        let Ok(Plan::Stdio(plan)) = plan else {
            panic!("expected stdio")
        };
        assert_eq!(
            plan.command,
            PathBuf::from("/home/alice/work/sub/bin/serve")
        );
        assert_eq!(plan.args, ["--key=s3cret"]);
        assert_eq!(plan.env["KEY"], "s3cret");
        assert_eq!(plan.cwd, PathBuf::from("/home/alice/work/sub"));
    }

    #[test]
    fn a_literal_entry_is_taken_as_it_is() {
        let text = "${TOKEN} ${NOPE}".to_string();
        let plan = read(McpServerConfig {
            command: Some("${TOKEN}".into()),
            args: vec![text.clone()],
            env: [("KEY".to_string(), text.clone())].into(),
            cwd: Some("/work/${NOPE}".into()),
            literal: true,
            ..McpServerConfig::default()
        });
        let Ok(Plan::Stdio(plan)) = plan else {
            panic!("expected stdio")
        };
        assert_eq!(plan.command, PathBuf::from("${TOKEN}"));
        assert_eq!(plan.args, [text.as_str()]);
        assert_eq!(plan.env["KEY"], text);
        assert_eq!(plan.cwd, PathBuf::from("/work/${NOPE}"));
        let plan = read(McpServerConfig {
            url: Some("https://example.com/mcp".into()),
            headers: [("X-Key".to_string(), text.clone())].into(),
            literal: true,
            ..McpServerConfig::default()
        });
        let Ok(Plan::Http(plan)) = plan else {
            panic!("expected http")
        };
        assert_eq!(plan.headers["X-Key"], text);
    }

    #[test]
    fn an_http_entry_is_filled_and_checked() {
        let http = |url: &str| McpServerConfig {
            url: Some(url.into()),
            headers: [("X-Key".to_string(), "${TOKEN}".to_string())].into(),
            ..McpServerConfig::default()
        };
        let Ok(Plan::Http(plan)) = read(http("https://example.com/${NOPE:-mcp}")) else {
            panic!("expected http")
        };
        assert_eq!(plan.url.as_str(), "https://example.com/mcp");
        assert_eq!(plan.headers["X-Key"], "s3cret");
        // A bad url is shown as the config writes it, never filled.
        let err = read(http("ftp://${TOKEN}")).err().unwrap().to_string();
        assert_eq!(err, "not an http url: ftp://${TOKEN}");
    }

    #[test]
    fn entries_that_cannot_work_say_why() {
        let kind = |kind: &str| McpServerConfig {
            kind: Some(kind.into()),
            ..McpServerConfig::default()
        };
        let why = |config| read(config).err().unwrap().to_string();
        assert!(why(kind("sse")).contains("old SSE transport is not supported"));
        assert!(why(kind("carrier-pigeon")).contains("unknown server type"));
        assert!(why(kind("stdio")).contains("needs a command"));
        assert!(why(kind("http")).contains("needs a url"));
        assert!(why(McpServerConfig::default()).contains("neither"));
    }
}
