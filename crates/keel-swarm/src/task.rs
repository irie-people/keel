//! The `Task` tool: from the model's call to a closed child session.

use crate::TaskDeps;
use crate::git::{Git, GitError};
use crate::report::{self, Outcome};
use crate::spec::{self, DEFAULT_AGENT};
use crate::worktree::Worktree;
use futures::FutureExt;
use keel_core::ext::AgentDef;
use keel_core::inbox::InboxItem;
use keel_core::util::truncate_middle;
use keel_core::{
    AccessKind, CancellationToken, ChildSpec, Event, EventKind, EventSink, HostError, InputOrigin,
    OpenRequest, PermissionMode, SessionHost, Tool, ToolContext, ToolError, ToolOutput, ToolSpec,
    UserInput, async_trait,
};
use serde::Deserialize;
use serde_json::Value;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex, PoisonError};
use tokio::sync::Semaphore;
use tracing::Instrument;

/// The most characters of a child's tool call shown as progress.
const PROGRESS_CHARS: usize = 120;
/// The most characters of the task shown at a prompt.
const DESCRIBE_CHARS: usize = 80;

/// Hands work to subagents. Clones share the places for running ones.
#[derive(Clone)]
pub(crate) struct TaskTool {
    deps: TaskDeps,
    git: Git,
    slots: Arc<Semaphore>,
    /// Built once: a spec that changed would cost the provider's cache the
    /// whole request.
    spec: ToolSpec,
}

#[derive(Deserialize)]
struct Input {
    prompt: String,
    #[serde(default)]
    agent: Option<String>,
    #[serde(default)]
    isolation: Option<String>,
}

impl TaskTool {
    pub(crate) fn new(deps: TaskDeps, git: Git) -> Self {
        let slots = deps.config.max_parallel.max(1) as usize;
        Self {
            spec: spec::build(deps.catalog.agents()),
            slots: Arc::new(Semaphore::new(slots)),
            git,
            deps,
        }
    }

    fn unknown_agent(&self, name: &str) -> ToolOutput {
        let names: Vec<&str> = self
            .deps
            .catalog
            .agents()
            .iter()
            .map(|a| a.name.as_str())
            .collect();
        let known = if names.is_empty() {
            "there are none".to_string()
        } else {
            format!("the agents are: {}", names.join(", "))
        };
        ToolOutput::error(format!("no agent named {name:?}; {known}"))
    }

    /// One task, from the wait for a place to the settled worktree.
    async fn run(
        self,
        def: AgentDef,
        prompt: String,
        isolated: bool,
        ctx: ToolContext,
        cancel: CancellationToken,
    ) -> Result<ToolOutput, ToolError> {
        let _place = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(ToolError::Cancelled),
            place = self.slots.acquire() => {
                place.map_err(|e| ToolError::Failed(e.to_string()))?
            }
        };

        let mut notes = Vec::new();
        let mut tree = None;
        if isolated && ctx.mode == PermissionMode::Plan {
            notes.push(
                "In plan mode nothing can be written, so it ran in your folder, \
                 not in a worktree."
                    .to_string(),
            );
        } else if isolated {
            let made = Worktree::create(
                &self.git,
                &self.deps.project_root,
                &ctx.cwd,
                &self.deps.state_dir,
                &cancel,
            )
            .await;
            match made {
                Ok(made) => tree = Some(made),
                Err(GitError::Cancelled) => return Err(ToolError::Cancelled),
                Err(e @ (GitError::NotARepository | GitError::NoCommit)) => {
                    return Ok(ToolOutput::error(format!(
                        "isolation needs a git repository with a commit, and {e}. \
                         Call Task again without isolation."
                    )));
                }
                Err(e) => {
                    return Ok(ToolOutput::error(format!(
                        "no worktree could be made: {e}. Nothing was started."
                    )));
                }
            }
        }

        let ran = self
            .run_child(&def, prompt, tree.as_ref(), &ctx, &cancel)
            .await;

        if let Some(tree) = &tree {
            let settled = tree.settle().await;
            let note = report::worktree_note(tree, &settled);
            // The loop has stopped listening to a cancelled call, so work
            // that stays behind is told of with the next request.
            if cancel.is_cancelled() && !settled.left_nothing() {
                ctx.inbox.post(InboxItem::Note(format!(
                    "The {} task was cancelled. {note}",
                    def.name
                )));
            }
            notes.push(note);
        }
        if cancel.is_cancelled() {
            return Err(ToolError::Cancelled);
        }
        Ok(match ran {
            Ok((host, outcome)) => report::output(
                &def.name,
                &host.id(),
                outcome,
                self.deps.config.report_chars,
                &notes,
            ),
            Err(e) => {
                notes.insert(0, format!("the {} subagent could not start: {e}", def.name));
                ToolOutput::error(notes.join("\n\n"))
            }
        })
    }

    /// Open the child, give it the task and close it again. An error means
    /// that it never opened.
    async fn run_child(
        &self,
        def: &AgentDef,
        prompt: String,
        tree: Option<&Worktree>,
        ctx: &ToolContext,
        cancel: &CancellationToken,
    ) -> Result<(Arc<dyn SessionHost>, Outcome), HostError> {
        let hosts = self
            .deps
            .hosts
            .upgrade()
            .ok_or_else(|| HostError::Failed("keel is shutting down".to_string()))?;
        let error = Arc::new(Mutex::new(None));
        let request = self.request(def, tree, ctx, error.clone());
        // Opening may take long. A cancelled task does not wait for it, and
        // the child that opens after all is closed again.
        let mut opening = tokio::spawn(async move { hosts.open(request).await }.in_current_span());
        let opened = tokio::select! {
            opened = &mut opening => opened,
            () = cancel.cancelled() => {
                tokio::spawn(async move {
                    if let Ok(Ok(host)) = opening.await {
                        host.close().await;
                    }
                });
                return Err(HostError::Closed);
            }
        };
        let host =
            opened.map_err(|_| HostError::Failed("opening its session crashed".to_string()))??;

        let text = match tree {
            Some(tree) => format!("{prompt}\n\n{}", place_note(tree)),
            None => prompt,
        };
        let input = UserInput::from(text, InputOrigin::Subagent);
        // A panic in the child's turn must still leave it closed.
        let turn = AssertUnwindSafe(host.prompt(input, cancel.child_token()))
            .catch_unwind()
            .await;
        host.close().await;

        let outcome = match turn {
            Ok(Ok(report)) => Outcome::Ended {
                report,
                error: error.lock().unwrap_or_else(PoisonError::into_inner).take(),
            },
            Ok(Err(e)) => Outcome::Failed(e),
            Err(_) => Outcome::Failed(HostError::Failed("its session crashed".to_string())),
        };
        Ok((host, outcome))
    }

    fn request(
        &self,
        def: &AgentDef,
        tree: Option<&Worktree>,
        ctx: &ToolContext,
        error: Arc<Mutex<Option<String>>>,
    ) -> OpenRequest {
        let deps = &self.deps;
        let cwd = tree.map_or(&ctx.cwd, |t| &t.cwd);
        let progress = ctx.progress.clone();
        let agent = def.name.clone();
        let sink: EventSink = Arc::new(move |event: &Event| match &event.kind {
            EventKind::ToolStarted {
                name, description, ..
            } => {
                let call = match one_line(description) {
                    line if line.is_empty() => name.clone(),
                    line => line,
                };
                progress.report(&format!(
                    "{agent}: {}",
                    truncate_middle(&call, PROGRESS_CHARS)
                ));
            }
            EventKind::Error { message, .. } => {
                *error.lock().unwrap_or_else(PoisonError::into_inner) = Some(message.clone());
            }
            _ => {}
        });

        let mut request = OpenRequest::new(cwd, deps.approver.clone(), sink);
        request.model = def.model.clone().or_else(|| deps.config.model.clone());
        request.mode = Some(ctx.mode);
        let mut def = def.clone();
        def.max_turns = def.max_turns.or(Some(deps.config.max_turns));
        // The child never gets a tool outside this list, so what its
        // definition forbids is out whatever its `tools` say.
        let mut parent_tools = deps.parent_tools.clone();
        parent_tools.retain(|tool| !def.disallowed_tools.contains(tool));
        request.child = Some(ChildSpec {
            parent: deps.parent.clone(),
            def,
            parent_tools,
            project_root: deps.project_root.clone(),
            depth: deps.depth.saturating_add(1),
        });
        request
    }
}

#[async_trait]
impl Tool for TaskTool {
    fn name(&self) -> &str {
        "Task"
    }

    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    /// Starting an agent changes nothing by itself. What the child does goes
    /// through the same rules, mode and approver as what the parent does.
    fn access(&self, _input: &Value) -> AccessKind {
        AccessKind::Read
    }

    /// A child without a worktree edits the parent's own files.
    fn changes_files(&self, input: &Value) -> bool {
        named(input.get("isolation").and_then(Value::as_str)) != Some("worktree")
    }

    fn describe(&self, input: &Value) -> String {
        let field = |name| input.get(name).and_then(Value::as_str).unwrap_or_default();
        let agent = named(Some(field("agent"))).unwrap_or(DEFAULT_AGENT);
        let task = one_line(field("prompt"));
        let mut words: String = task.chars().take(DESCRIBE_CHARS).collect();
        if words.len() < task.len() {
            words.push('…');
        }
        format!("Task {agent}: {words}")
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let input: Input =
            serde_json::from_value(input).map_err(|e| ToolError::InvalidInput(e.to_string()))?;
        if input.prompt.trim().is_empty() {
            return Err(ToolError::InvalidInput("prompt is empty".to_string()));
        }
        let isolated = match named(input.isolation.as_deref()) {
            None => false,
            Some("worktree") => true,
            Some(other) => {
                return Err(ToolError::InvalidInput(format!(
                    "isolation can only be \"worktree\", not {other:?}"
                )));
            }
        };
        let name = named(input.agent.as_deref()).unwrap_or(DEFAULT_AGENT);
        let Some(def) = self.deps.catalog.agent(name).cloned() else {
            return Ok(self.unknown_agent(name));
        };

        // The loop drops this future as soon as the turn is cancelled. The
        // work has a task of its own, so that the child is still closed and
        // its worktree settled; the guard tells it when nobody waits.
        let cancel = ctx.cancel.child_token();
        let _abandoned = cancel.clone().drop_guard();
        let run = self
            .clone()
            .run(def, input.prompt, isolated, ctx.clone(), cancel);
        tokio::spawn(run.in_current_span())
            .await
            .map_err(|e| ToolError::Failed(format!("the task crashed: {e}")))?
    }
}

/// An optional field's value. A model that means nothing often sends "".
fn named(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|v| !v.is_empty())
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Added to the task of a subagent in a worktree: a task that names the
/// parent's files by their full paths would otherwise lead it out.
fn place_note(tree: &Worktree) -> String {
    let stored = match tree.unfiltered {
        0 => "",
        _ => " Files under a git filter, such as LFS, are here as stored in git.",
    };
    format!(
        "[You are in {}, a git worktree of {} at commit {}. Change files only in the \
         worktree, even when the task names a path in the original.{stored}]",
        tree.path.display(),
        tree.origin.display(),
        crate::traces::short(&tree.base)
    )
}
