//! The sessions a caller opened, and the turn each one runs.
//!
//! A turn is its own task ([`turn`]), so any number of calls can look for how
//! it ended. No lock is held across an await.

mod events;
mod turn;

use async_trait::async_trait;
use futures::FutureExt;
use futures::future::{BoxFuture, join_all, ready};
use keel_core::CancellationToken;
use keel_core::host::{HostError, HostFactory, OpenRequest, SessionHost};
use keel_core::permission::{Approval, Approver, PermissionMode, PermissionRequest};
use keel_core::util::real;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::DropGuard;
use turn::{Outcome, Session, State, Turn};

const DEFAULT_WAIT_S: u64 = 60;
const MAX_WAIT_S: u64 = 600;
const DEFAULT_EVENTS: usize = 50;
const MAX_EVENTS: usize = 500;
/// Each open session is an agent that may be running and billing.
const MAX_SESSIONS: usize = 8;

/// Why a tool call failed, in words for the calling model.
#[derive(Debug, thiserror::Error)]
pub(super) enum ToolFailure {
    #[error("bad arguments: {0}")]
    Arguments(String),
    #[error("no session {0}")]
    NoSession(String),
    #[error("bypassPermissions is not available over MCP; use auto or leave mode out")]
    Bypass,
    #[error("mode {asked} is above {ceiling}, the most a session here may run in")]
    Above {
        asked: PermissionMode,
        ceiling: PermissionMode,
    },
    #[error("the turn is being stopped; wait for it, then send again")]
    Stopping,
    #[error("the turn failed: {0}")]
    Turn(HostError),
    #[error("cwd {0} is not an existing folder")]
    NotAFolder(PathBuf),
    #[error("cwd must be {0} or a folder below it")]
    Outside(PathBuf),
    #[error("{MAX_SESSIONS} sessions are open, the most this server holds; stop one with close")]
    Full,
    #[error("{0}")]
    Host(#[from] HostError),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Launch {
    prompt: String,
    cwd: Option<PathBuf>,
    model: Option<String>,
    mode: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Send {
    session_id: String,
    text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Wait {
    session_id: String,
    timeout_s: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Read {
    session_id: String,
    after_seq: Option<u64>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Stop {
    session_id: String,
    #[serde(default)]
    close: bool,
}

/// No one sits at this server, so every question is answered no.
struct Refuse;

#[async_trait]
impl Approver for Refuse {
    async fn ask(&self, _request: &PermissionRequest) -> Approval {
        Approval::Deny {
            feedback: "no one is here to approve this; go on another way without it".to_string(),
        }
    }
}

/// What is left of a call once its place in the order is taken: `None` when
/// the caller gave up on it.
pub(super) type Answer = BoxFuture<'static, Option<Result<Value, ToolFailure>>>;

fn now(result: Result<Value, ToolFailure>) -> Answer {
    ready(Some(result)).boxed()
}

fn later(
    work: impl Future<Output = Result<Value, ToolFailure>> + std::marker::Send + 'static,
) -> Answer {
    work.map(Some).boxed()
}

pub(super) struct Sessions {
    hosts: Arc<dyn HostFactory>,
    cwd: PathBuf,
    /// The parent of every turn's cancel.
    root: CancellationToken,
    open: Mutex<HashMap<String, Arc<Session>>>,
    slots: Arc<Semaphore>,
}

impl Sessions {
    pub(super) fn new(hosts: Arc<dyn HostFactory>, cwd: PathBuf) -> Self {
        Self {
            hosts,
            cwd,
            root: CancellationToken::new(),
            open: Mutex::default(),
            slots: Arc::new(Semaphore::new(MAX_SESSIONS)),
        }
    }

    pub(super) fn cancel_on_drop(&self) -> DropGuard {
        self.root.clone().drop_guard()
    }

    /// Cancel every turn, and any that starts from now on.
    pub(super) fn cancel_turns(&self) {
        self.root.cancel();
    }

    fn open(&self) -> MutexGuard<'_, HashMap<String, Arc<Session>>> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn find(&self, id: &str) -> Result<Arc<Session>, ToolFailure> {
        self.open()
            .get(id)
            .cloned()
            .ok_or_else(|| ToolFailure::NoSession(id.to_string()))
    }

    /// Where a session may start: the server's folder or one below it. Both
    /// are canonical, so that no `..` or link leads out, or carries the trust
    /// of one folder to another.
    fn folder(&self, asked: Option<PathBuf>) -> Result<PathBuf, ToolFailure> {
        // `real` is what folder trust compares, too.
        let folder = |path: PathBuf| {
            let found = real(&path);
            if found.is_dir() {
                Ok(found)
            } else {
                Err(ToolFailure::NotAFolder(path))
            }
        };
        let root = folder(self.cwd.clone())?;
        let Some(asked) = asked else {
            return Ok(root);
        };
        // `join` keeps an absolute path as it is.
        let cwd = folder(self.cwd.join(asked))?;
        if cwd.starts_with(&root) {
            Ok(cwd)
        } else {
            Err(ToolFailure::Outside(root))
        }
    }

    pub(super) fn launch(self: &Arc<Self>, args: Result<Launch, ToolFailure>) -> Answer {
        match args.and_then(|args| self.prepare(args)) {
            Ok(ready) => {
                let sessions = self.clone();
                later(async move { sessions.start(ready).await })
            }
            Err(error) => now(Err(error)),
        }
    }

    /// Everything about a launch that can be settled at once.
    fn prepare(&self, args: Launch) -> Result<Prepared, ToolFailure> {
        if args.prompt.trim().is_empty() {
            return Err(ToolFailure::Arguments("prompt is empty".to_string()));
        }
        let mode = match args.mode.as_deref() {
            None => None,
            Some(name) => match PermissionMode::parse(name) {
                Some(PermissionMode::BypassPermissions) => return Err(ToolFailure::Bypass),
                Some(mode) => Some(mode),
                None => return Err(ToolFailure::Arguments(format!("unknown mode {name}"))),
            },
        };
        let cwd = self.folder(args.cwd)?;
        let slot = self.slots.clone().try_acquire_owned();
        Ok(Prepared {
            cwd,
            prompt: args.prompt,
            model: args.model,
            mode,
            slot: slot.map_err(|_| ToolFailure::Full)?,
        })
    }

    async fn start(&self, ready: Prepared) -> Result<Value, ToolFailure> {
        // The sink drops everything: `read` serves from the host's history.
        let mut request = OpenRequest::new(ready.cwd, Arc::new(Refuse), Arc::new(|_| {}));
        request.model = ready.model;
        let host = self.hosts.open(request).await?;
        if let Err(error) = hold_to_ceiling(host.as_ref(), ready.mode).await {
            host.close().await;
            return Err(error);
        }
        let id = host.id().as_str().to_string();
        let (turn, done) = Turn::new(&self.root);
        let cancel = turn.cancel.clone();
        let session = Arc::new(Session {
            host,
            state: Mutex::new(State {
                turn,
                closed: false,
                slot: Some(ready.slot),
            }),
        });
        tokio::spawn(session.clone().run(ready.prompt, cancel, done));
        self.open().insert(id.clone(), session);
        Ok(json!({"session_id": id}))
    }

    /// Whole at once, so that a call read after it sees what it did.
    pub(super) fn send(&self, args: Result<Send, ToolFailure>) -> Answer {
        now(args.and_then(|args| self.deliver(args)))
    }

    fn deliver(&self, args: Send) -> Result<Value, ToolFailure> {
        if args.text.trim().is_empty() {
            return Err(ToolFailure::Arguments("text is empty".to_string()));
        }
        let session = self.find(&args.session_id)?;
        let mut state = session.state();
        if state.closed {
            return Err(ToolFailure::NoSession(args.session_id));
        }
        let did = if !state.turn.running() {
            let (turn, done) = Turn::new(&self.root);
            tokio::spawn(session.clone().run(args.text, turn.cancel.clone(), done));
            state.turn = turn;
            "started"
        } else if state.turn.cancel.is_cancelled() {
            return Err(ToolFailure::Stopping);
        } else {
            session.host.steer(args.text);
            "steered"
        };
        Ok(json!({"session_id": args.session_id, "did": did}))
    }

    /// The turn waited for is the latest one as this is called.
    pub(super) fn wait(
        &self,
        args: Result<Wait, ToolFailure>,
        cancel: CancellationToken,
    ) -> Answer {
        let found = args.and_then(|args| Ok((self.find(&args.session_id)?.turn(), args)));
        let (mut turn, args) = match found {
            Ok(found) => found,
            Err(error) => return now(Err(error)),
        };
        let seconds = args.timeout_s.unwrap_or(DEFAULT_WAIT_S).min(MAX_WAIT_S);
        async move {
            let ended = tokio::select! {
                // A turn that has ended is reported even with no time to wait.
                biased;
                () = cancel.cancelled() => return None,
                ended = tokio::time::timeout(Duration::from_secs(seconds), turn.outcome()) => ended,
            };
            Some(report(args.session_id, ended.ok()))
        }
        .boxed()
    }

    pub(super) fn read(&self, args: Result<Read, ToolFailure>) -> Answer {
        match args.and_then(|args| Ok((self.find(&args.session_id)?, args))) {
            Ok((session, args)) => later(async move {
                let history = session.host.history().await?;
                let after = args.after_seq.unwrap_or(0);
                // At least one, or a caller reading while `more` never ends.
                let limit = args.limit.unwrap_or(DEFAULT_EVENTS).clamp(1, MAX_EVENTS);
                Ok(events::page(&history, after, limit))
            }),
            Err(error) => now(Err(error)),
        }
    }

    /// Cancels, and with `close` forgets the session, at once; the answer
    /// comes when the turn has ended.
    pub(super) fn stop(&self, args: Result<Stop, ToolFailure>) -> Answer {
        let found = args.and_then(|args| Ok((self.find(&args.session_id)?, args)));
        let (session, args) = match found {
            Ok(found) => found,
            Err(error) => return now(Err(error)),
        };
        let mut turn = {
            let mut state = session.state();
            // Nothing new starts on a session that is closing.
            state.closed |= args.close;
            state.turn.clone()
        };
        if args.close {
            self.open().remove(&args.session_id);
        }
        let cancelled = turn.running();
        turn.cancel.cancel();
        later(async move {
            if args.close {
                session.close().await;
            } else {
                let _ = turn.outcome().await;
            }
            Ok(json!({
                "session_id": args.session_id,
                "cancelled": cancelled,
                "closed": args.close,
            }))
        })
    }

    /// Cancel every turn at once, then close every session, side by side.
    pub(super) async fn shutdown(&self) {
        self.cancel_turns();
        let sessions: Vec<_> = self.open().drain().map(|(_, session)| session).collect();
        join_all(sessions.iter().map(|session| session.close())).await;
    }
}

/// Set a session's mode before its first turn. The mode it opened in, the
/// user's own choice, is the most a caller may have, and never bypass.
async fn hold_to_ceiling(
    host: &dyn SessionHost,
    asked: Option<PermissionMode>,
) -> Result<(), ToolFailure> {
    let opened = host.status().mode;
    let ceiling = match opened {
        PermissionMode::BypassPermissions => PermissionMode::Auto,
        mode => mode,
    };
    let mode = asked.unwrap_or(ceiling);
    if mode.rank() > ceiling.rank() {
        return Err(ToolFailure::Above {
            asked: mode,
            ceiling,
        });
    }
    if mode != opened {
        host.set_mode(mode).await?;
    }
    Ok(())
}

/// A launch whose arguments hold, with its place among the sessions taken.
struct Prepared {
    cwd: PathBuf,
    prompt: String,
    model: Option<String>,
    mode: Option<PermissionMode>,
    slot: OwnedSemaphorePermit,
}

/// What `wait` says: `None` while the turn still runs.
fn report(session_id: String, ended: Option<Outcome>) -> Result<Value, ToolFailure> {
    match ended {
        None => Ok(json!({"session_id": session_id, "running": true})),
        Some(Err(error)) => Err(ToolFailure::Turn(error)),
        Some(Ok(report)) => Ok(json!({
            "session_id": session_id,
            "running": false,
            "end": report.reason,
            "answer": report.text,
            "usage": report.usage,
            "cost": report.cost.map(|cost| cost.to_string()),
            "model_calls": report.model_calls,
        })),
    }
}
