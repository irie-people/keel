//! Where the API credential comes from.
//!
//! keel signs in with an API key or an access token of the Anthropic CLI
//! (`ant`), never with another application's stored sign-in.

use async_trait::async_trait;
use futures::future::BoxFuture;
use keel_core::ProviderError;
use std::sync::Arc;
use tokio::sync::Mutex;

/// A credential for the Messages API.
#[derive(Clone, PartialEq, Eq)]
pub enum Credential {
    /// Sent as `x-api-key`.
    ApiKey(String),
    /// Sent as `Authorization: Bearer`.
    Bearer(String),
}

impl std::fmt::Debug for Credential {
    // Never print the secret itself.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Credential::ApiKey(_) => f.write_str("ApiKey(..)"),
            Credential::Bearer(_) => f.write_str("Bearer(..)"),
        }
    }
}

/// Supplies credentials, looked up lazily on the first request.
#[async_trait]
pub trait CredentialSource: Send + Sync {
    /// The credential to send.
    async fn credential(&self) -> Result<Credential, ProviderError>;
    /// After a 401: a fresh one (default: credential()).
    async fn refresh(&self) -> Result<Credential, ProviderError> {
        self.credential().await
    }
}

type EnvLookup = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;
type TokenCommand =
    Arc<dyn Fn() -> BoxFuture<'static, Result<String, ProviderError>> + Send + Sync>;

/// The standard chain: the API key variable (`ANTHROPIC_API_KEY` or the
/// configured one), else `ANTHROPIC_AUTH_TOKEN`, else
/// `ant auth print-credentials --access-token`, whose token is cached until a
/// refresh runs it again.
pub struct EnvChain {
    api_key_env: String,
    env: EnvLookup,
    ant: TokenCommand,
    cached: Mutex<Option<String>>,
}

impl EnvChain {
    /// The chain reading the process environment and running the real `ant`.
    pub fn new(api_key_env: &str) -> Self {
        Self::with_parts(
            api_key_env,
            Arc::new(|name| std::env::var(name).ok()),
            Arc::new(|| Box::pin(run_ant())),
        )
    }

    /// The chain with its environment and token command replaced (tests).
    pub(crate) fn with_parts(api_key_env: &str, env: EnvLookup, ant: TokenCommand) -> Self {
        Self {
            api_key_env: api_key_env.to_string(),
            env,
            ant,
            cached: Mutex::new(None),
        }
    }

    fn env_credential(&self) -> Option<Credential> {
        let get = |name: &str| (self.env)(name).filter(|v| !v.trim().is_empty());
        if let Some(key) = get(&self.api_key_env) {
            return Some(Credential::ApiKey(key.trim().to_string()));
        }
        get("ANTHROPIC_AUTH_TOKEN").map(|t| Credential::Bearer(t.trim().to_string()))
    }

    async fn ant_credential(&self, fresh: bool) -> Result<Credential, ProviderError> {
        let mut cached = self.cached.lock().await;
        if fresh {
            *cached = None;
        }
        if let Some(token) = cached.as_ref() {
            return Ok(Credential::Bearer(token.clone()));
        }
        let token = (self.ant)().await.map_err(|e| {
            ProviderError::Auth(format!(
                "no Anthropic credential: set {}, or set ANTHROPIC_AUTH_TOKEN, or sign in with \
                 `ant auth login` so that `ant auth print-credentials --access-token` works ({e})",
                self.api_key_env
            ))
        })?;
        *cached = Some(token.clone());
        Ok(Credential::Bearer(token))
    }
}

#[async_trait]
impl CredentialSource for EnvChain {
    async fn credential(&self) -> Result<Credential, ProviderError> {
        match self.env_credential() {
            Some(c) => Ok(c),
            None => self.ant_credential(false).await,
        }
    }

    async fn refresh(&self) -> Result<Credential, ProviderError> {
        match self.env_credential() {
            Some(c) => Ok(c),
            None => self.ant_credential(true).await,
        }
    }
}

async fn run_ant() -> Result<String, ProviderError> {
    let out = tokio::process::Command::new("ant")
        .args(["auth", "print-credentials", "--access-token"])
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| ProviderError::Auth(format!("cannot run `ant`: {e}")))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(ProviderError::Auth(format!(
            "`ant` failed ({}): {}",
            out.status,
            err.trim()
        )));
    }
    let token = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if token.is_empty() {
        return Err(ProviderError::Auth("`ant` printed no token".into()));
    }
    Ok(token)
}

/// True when a credential is likely without a network call: the env var is
/// set, ANTHROPIC_AUTH_TOKEN is set, or an `ant` binary is on PATH. No
/// subprocess runs.
pub fn has_credential_hint(api_key_env: &str) -> bool {
    let set = |name: &str| std::env::var_os(name).is_some_and(|v| !v.is_empty());
    if set(api_key_env) || set("ANTHROPIC_AUTH_TOKEN") {
        return true;
    }
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join("ant").is_file()))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A chain over a fixed environment whose `ant` hands out `tok1`, `tok2`,
    /// ... and counts its runs.
    pub(crate) fn fake_chain(env: &[(&str, &str)], runs: Arc<AtomicUsize>) -> EnvChain {
        let env: BTreeMap<String, String> = env
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        EnvChain::with_parts(
            "ANTHROPIC_API_KEY",
            Arc::new(move |name| env.get(name).cloned()),
            Arc::new(move || {
                let n = runs.fetch_add(1, Ordering::SeqCst) + 1;
                Box::pin(async move { Ok(format!("tok{n}")) })
            }),
        )
    }

    #[tokio::test]
    async fn order_is_key_then_token_then_ant() {
        let runs = Arc::new(AtomicUsize::new(0));
        let both = fake_chain(
            &[("ANTHROPIC_API_KEY", "k"), ("ANTHROPIC_AUTH_TOKEN", "t")],
            runs.clone(),
        );
        assert_eq!(
            both.credential().await.unwrap(),
            Credential::ApiKey("k".into())
        );
        let token = fake_chain(
            &[("ANTHROPIC_AUTH_TOKEN", "t"), ("ANTHROPIC_API_KEY", " ")],
            runs.clone(),
        );
        assert_eq!(
            token.credential().await.unwrap(),
            Credential::Bearer("t".into())
        );
        assert_eq!(runs.load(Ordering::SeqCst), 0, "ant is the last resort");

        let ant = fake_chain(&[], runs.clone());
        assert_eq!(
            ant.credential().await.unwrap(),
            Credential::Bearer("tok1".into())
        );
        assert_eq!(
            ant.credential().await.unwrap(),
            Credential::Bearer("tok1".into())
        );
        assert_eq!(runs.load(Ordering::SeqCst), 1, "cached");
        assert_eq!(
            ant.refresh().await.unwrap(),
            Credential::Bearer("tok2".into())
        );
        assert_eq!(runs.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn no_credential_names_all_three_ways() {
        let chain = EnvChain::with_parts(
            "WORK_KEY",
            Arc::new(|_| None),
            Arc::new(|| Box::pin(async { Err(ProviderError::Auth("not found".into())) })),
        );
        let err = chain.credential().await.unwrap_err().to_string();
        for part in [
            "WORK_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "ant auth login",
            "--access-token",
        ] {
            assert!(err.contains(part), "{err}");
        }
        assert_eq!(
            format!("{:?}", Credential::ApiKey("secret".into())),
            "ApiKey(..)"
        );
    }
}
