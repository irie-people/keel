//! One open session.

use crate::link::{Link, Running};
use crate::wire;
use keel_core::CancellationToken;
use keel_core::event::TurnEnd;
use keel_core::host::{SessionHost, UserInput};
use keel_core::permission::PermissionMode;
use keel_core::rpc::RpcError;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// How long a cancelled turn may take to end before the session is closed
/// under it.
const TURN_GRACE: Duration = Duration::from_secs(10);

pub struct Session {
    pub id: String,
    pub link: Arc<Link>,
    pub host: Arc<dyn SessionHost>,
    /// The session opened in `bypassPermissions`, as the user configured it.
    /// Only then may the client choose that mode.
    bypass: bool,
    /// Cancelled once the last mode change asked for is in force. A prompt
    /// waits for it: a client may send "plan" and a prompt in one breath.
    mode_set: Mutex<CancellationToken>,
}

/// A mode change that has its place in the queue.
pub struct ModeChange {
    before: CancellationToken,
    done: CancellationToken,
}

impl Drop for ModeChange {
    fn drop(&mut self) {
        self.done.cancel();
    }
}

impl Session {
    pub fn new(id: String, link: Arc<Link>, host: Arc<dyn SessionHost>) -> Self {
        let settled = CancellationToken::new();
        settled.cancel();
        Self {
            id,
            link,
            bypass: host.status().mode == PermissionMode::BypassPermissions,
            host,
            mode_set: Mutex::new(settled),
        }
    }

    pub fn modes(&self) -> Value {
        wire::modes(self.host.status().mode, self.bypass)
    }

    /// The mode a client named, when it is one on offer here.
    pub fn offered_mode(&self, id: &str) -> Option<PermissionMode> {
        wire::offered_mode(id, self.bypass)
    }

    /// Tell the client which slash commands there are, and how full the
    /// context is.
    pub fn introduce(&self) {
        self.link.send(wire::commands_update(&self.host.commands()));
        self.report_usage();
    }

    fn report_usage(&self) {
        let status = self.host.status();
        if status.window == 0 {
            return;
        }
        let mut update = json!({
            "sessionUpdate": "usage_update",
            "used": status.used_tokens,
            "size": status.window,
        });
        // The wire wants a number; keel's own sums stay whole micro-dollars.
        let amount = status
            .cost
            .and_then(|c| c.to_decimal_string().parse::<f64>().ok());
        if let Some(amount) = amount {
            update["cost"] = json!({"amount": amount, "currency": "USD"});
        }
        self.link.send(update);
    }

    /// Take the next place among the mode changes. Called as the requests
    /// arrive, so they take effect in the order they were sent.
    pub fn queue_mode(&self) -> ModeChange {
        let done = CancellationToken::new();
        let mut last = self.mode_set.lock().unwrap_or_else(PoisonError::into_inner);
        ModeChange {
            before: std::mem::replace(&mut *last, done.clone()),
            done,
        }
    }

    pub async fn set_mode(
        &self,
        mode: PermissionMode,
        change: ModeChange,
    ) -> Result<Value, RpcError> {
        change.before.cancelled().await;
        self.host
            .set_mode(mode)
            .await
            .map(|()| json!({}))
            .map_err(|e| wire::host_error(e, Some(&self.id)))
    }

    /// The mode changes asked for so far; cancelled once they are in force.
    pub fn mode_set(&self) -> CancellationToken {
        self.mode_set
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Run a turn; the answer is its stop reason.
    pub async fn prompt(
        &self,
        input: UserInput,
        running: &Running,
        mode_set: CancellationToken,
    ) -> Result<Value, RpcError> {
        let cancel = &running.turn.cancel;
        tokio::select! {
            () = mode_set.cancelled() => {}
            () = cancel.cancelled() => {}
        }
        let ended = self.host.prompt(input, cancel.clone()).await;
        self.report_usage();
        // Once the client has cancelled, that is the answer, however the
        // turn took it: an error here would be shown to the user.
        if cancel.is_cancelled() {
            return Ok(json!({"stopReason": "cancelled"}));
        }
        let report = ended.map_err(|e| wire::host_error(e, Some(&self.id)))?;
        let reason = match report.reason {
            // The loop asked the model to go on as often as it may.
            TurnEnd::Completed if self.link.cut_short() => "max_tokens",
            TurnEnd::Completed | TurnEnd::Stopped => "end_turn",
            TurnEnd::Interrupted => "cancelled",
            // keel stopped a turn that asked the model again and again; the
            // session's warning says why.
            TurnEnd::MaxTurns | TurnEnd::Stuck => "max_turn_requests",
            TurnEnd::Refusal => "refusal",
            // The protocol has no stop reason for a failure.
            TurnEnd::Error => {
                let why = self.link.error();
                return Err(RpcError::internal(
                    why.unwrap_or_else(|| "the turn failed".to_string()),
                ));
            }
        };
        Ok(json!({"stopReason": reason}))
    }

    /// Cancel the turn, let it answer, and end the session.
    pub async fn close(&self) {
        if let Some(turn) = self.link.cancel_turn()
            && tokio::time::timeout(TURN_GRACE, turn.done.cancelled())
                .await
                .is_err()
        {
            tracing::warn!(session = %self.id, "acp: a cancelled turn did not end; closing anyway");
        }
        // Something in the background may be waiting for an answer, and the
        // host for it.
        self.link.stop_asking();
        if wire::caught(self.host.close()).await.is_err() {
            tracing::error!(session = %self.id, "acp: closing the session panicked");
        }
        self.link.shut();
    }
}
