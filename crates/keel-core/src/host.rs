//! The session host: the one way a front end drives a session.
//!
//! The terminal, `keel acp`, `keel mcp` and the Task tool all open sessions
//! through a [`HostFactory`] and drive them through a [`SessionHost`]. There is
//! one engine behind them, so a session opened by an editor or as a subagent
//! gets the same rules, hooks, sandbox and checkpoints as one in the terminal.
//! keel-agent has the live host; keel-cli builds the factory.

use crate::CancellationToken;
use crate::checkpoint::RewindReport;
use crate::config::McpServerConfig;
use crate::event::{Event, InputOrigin, TurnEnd};
use crate::ext::{AgentDef, CommandInfo};
use crate::hooks::EndReason;
use crate::ids::{Seq, SessionId};
use crate::message::ImageSource;
use crate::money::Usd;
use crate::permission::{Approver, PermissionMode};
use crate::provider::Usage;
use crate::store::SessionMeta;
use async_trait::async_trait;
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Where a session's events go as they happen, persisted and ephemeral alike.
/// It is called from inside the turn, so it must return quickly and never block.
pub type EventSink = Arc<dyn Fn(&Event) + Send + Sync>;

/// What the user sends to start a turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserInput {
    pub text: String,
    pub images: Vec<ImageSource>,
    pub origin: InputOrigin,
}

impl UserInput {
    /// Text typed at the terminal.
    pub fn text(text: impl Into<String>) -> Self {
        Self::from(text, InputOrigin::Terminal)
    }

    /// Text from `origin`, without images.
    pub fn from(text: impl Into<String>, origin: InputOrigin) -> Self {
        Self {
            text: text.into(),
            images: Vec::new(),
            origin,
        }
    }
}

/// Which session to open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenFrom {
    /// A new one.
    New,
    /// One from the store, with its conversation.
    Resume(SessionId),
    /// A copy of one from the store, as it was before event `before` (whole
    /// when `None`). The copy gets its own id; the original is not touched.
    Fork { of: SessionId, before: Option<Seq> },
}

/// What makes a session a subagent of another.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChildSpec {
    pub parent: SessionId,
    /// Who the child is told to be and what it may use.
    pub def: AgentDef,
    /// The tools the parent has. The child never gets one outside this list.
    pub parent_tools: Vec<String>,
    /// The parent's project folder. The child's `cwd` may be a worktree of
    /// it; trust, rules and project files are still judged from here.
    pub project_root: PathBuf,
    /// 1 for a child of a session the user opened, 2 for its child, and so on.
    pub depth: u8,
}

/// Everything a factory needs to open a session.
#[derive(Clone)]
pub struct OpenRequest {
    pub cwd: PathBuf,
    pub from: OpenFrom,
    /// A model spec, over the configured one.
    pub model: Option<String>,
    /// A permission mode, over the configured one.
    pub mode: Option<PermissionMode>,
    /// Who is asked about a call that needs a yes.
    pub approver: Arc<dyn Approver>,
    pub sink: EventSink,
    /// MCP servers for this session, beside the configured ones (an editor
    /// passes its own).
    pub mcp_servers: BTreeMap<String, McpServerConfig>,
    /// Set when the session is a subagent.
    pub child: Option<ChildSpec>,
}

impl OpenRequest {
    /// A new session in `cwd` with the configured model and mode.
    pub fn new(cwd: impl Into<PathBuf>, approver: Arc<dyn Approver>, sink: EventSink) -> Self {
        Self {
            cwd: cwd.into(),
            from: OpenFrom::New,
            model: None,
            mode: None,
            approver,
            sink,
            mcp_servers: BTreeMap::new(),
            child: None,
        }
    }
}

impl fmt::Debug for OpenRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenRequest")
            .field("cwd", &self.cwd)
            .field("from", &self.from)
            .field("model", &self.model)
            .field("mode", &self.mode)
            .field("mcp_servers", &self.mcp_servers.keys().collect::<Vec<_>>())
            .field("child", &self.child)
            .finish_non_exhaustive()
    }
}

/// How a turn ended and what it cost.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnReport {
    pub reason: TurnEnd,
    /// The model's last text.
    pub text: String,
    pub usage: Usage,
    pub cost: Option<Usd>,
    pub model_calls: u32,
}

/// A session at a glance. Reading it never waits for a running turn.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostStatus {
    /// The model spec in use.
    pub model: String,
    pub mode: PermissionMode,
    /// A turn is running.
    pub busy: bool,
    /// Tokens of context in use, as of the last request.
    pub used_tokens: u64,
    /// The model's window; 0 when unknown.
    pub window: u64,
    /// Summed over the session.
    pub usage: Usage,
    pub cost: Option<Usd>,
    /// Turns finished.
    pub turns: u32,
}

/// Why a host could not do what it was asked.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HostError {
    #[error("no session {0}")]
    NotFound(String),
    /// A turn is running; steer it, cancel it or wait.
    #[error("the session is busy with a turn")]
    Busy,
    #[error("the session is closed")]
    Closed,
    #[error("{0}")]
    Failed(String),
}

/// One open session.
#[async_trait]
pub trait SessionHost: Send + Sync {
    fn id(&self) -> SessionId;

    fn status(&self) -> HostStatus;

    /// The slash commands the session's extensions offer.
    fn commands(&self) -> Vec<CommandInfo>;

    /// Run a turn to its end. Cancelling `cancel` ends it as interrupted;
    /// that is a report, not an error. `Busy` when a turn is already running.
    async fn prompt(
        &self,
        input: UserInput,
        cancel: CancellationToken,
    ) -> Result<TurnReport, HostError>;

    /// Say something to the running turn. The model reads it before its next
    /// request; with no turn running it waits for the next one.
    fn steer(&self, text: String);

    /// Take what [`SessionHost::steer`] left that no turn has read, oldest
    /// first. Whoever drives the session calls it when a turn has ended and
    /// starts another turn with what it gets, so that words sent just as a
    /// turn ended are not left waiting for the user to speak again.
    fn take_steers(&self) -> Vec<String> {
        Vec::new()
    }

    async fn set_mode(&self, mode: PermissionMode) -> Result<(), HostError>;

    /// Compact the conversation now. `instructions` is what to keep.
    async fn compact(
        &self,
        instructions: Option<String>,
        cancel: CancellationToken,
    ) -> Result<(), HostError>;

    /// Take the conversation back to just before event `to`, and the files
    /// too when `files` is set and a checkpoint covers it.
    async fn rewind(&self, to: Seq, files: bool) -> Result<RewindReport, HostError>;

    /// The session's persisted events, oldest first.
    async fn history(&self) -> Result<Vec<Event>, HostError>;

    /// End the session: run its last hooks, stop what it started. Calls after
    /// this answer `Closed`.
    async fn close(&self);

    /// The same, for a reason its last hooks are told.
    async fn close_for(&self, _reason: EndReason) {
        self.close().await;
    }
}

/// Opens sessions.
#[async_trait]
pub trait HostFactory: Send + Sync {
    async fn open(&self, request: OpenRequest) -> Result<Arc<dyn SessionHost>, HostError>;

    /// The stored sessions a user opened (no subagents), newest first; only
    /// those started in `cwd` when it is given.
    async fn list(&self, cwd: Option<&Path>) -> Result<Vec<SessionMeta>, HostError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_defaults_to_the_terminal() {
        let input = UserInput::text("hello");
        assert_eq!(input.origin, InputOrigin::Terminal);
        assert!(input.images.is_empty());
        let hosted = UserInput::from("hello", InputOrigin::Host);
        assert_eq!(hosted.origin, InputOrigin::Host);
        assert_eq!(hosted.text, "hello");
    }

    #[test]
    fn errors_say_what_to_do() {
        assert_eq!(
            HostError::Busy.to_string(),
            "the session is busy with a turn"
        );
        assert_eq!(
            HostError::NotFound("abc".into()).to_string(),
            "no session abc"
        );
    }
}
