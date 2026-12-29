//! keel-swarm: subagents for keel.
//!
//! The `Task` tool hands a piece of work to a child session with a context
//! of its own: an agent from the catalog, opened through the same
//! [`HostFactory`] as every other session, and on request in a git worktree
//! of its own, so its edits reach the parent's files only when someone
//! merges them.
//!
//! - `task`: the tool, from the call to the closed child.
//! - `spec`: what the model is shown of it, in a fixed number of tokens.
//! - `report`: what the parent reads afterwards.
//! - `worktree`: the child's own copy of the project, with `git` to run git
//!   safely, `made` to know it again and `traces` to see what was done in it.
#![forbid(unsafe_code)]

mod git;
mod made;
mod report;
mod spec;
mod task;
mod traces;
mod worktree;

#[cfg(test)]
mod guard_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod trust_tests;
#[cfg(test)]
mod worktree_tests;

use keel_core::config::SubagentConfig;
use keel_core::ext::Catalog;
use keel_core::host::HostFactory;
use keel_core::ids::SessionId;
use keel_core::permission::Approver;
use keel_core::tool::ToolRegistry;
use std::path::PathBuf;
use std::sync::{Arc, Weak};

/// What the `Task` tool of one session works with.
#[derive(Clone)]
pub struct TaskDeps {
    /// Opens the child sessions. Weak, because the factory builds the
    /// registry this tool sits in.
    pub hosts: Weak<dyn HostFactory>,
    /// The agents a task may name.
    pub catalog: Arc<dyn Catalog>,
    /// The limits on subagents.
    pub config: SubagentConfig,
    /// Answers the children's permission questions: the parent's approver.
    pub approver: Arc<dyn Approver>,
    /// The session the tool belongs to.
    pub parent: SessionId,
    /// The parent's tools by name. A child never gets one that is not here.
    pub parent_tools: Vec<String>,
    /// The project the parent works in; a child's worktree is made from it.
    pub project_root: PathBuf,
    /// keel's state directory. Worktrees live under `<state_dir>/worktrees`.
    pub state_dir: PathBuf,
    /// How deep the parent is: 0 for a session the user started.
    pub depth: u8,
}

/// Add the `Task` tool to `registry`, unless the parent is already as deep
/// as the config lets subagents go.
pub fn register(registry: &mut ToolRegistry, deps: TaskDeps) {
    if deps.depth >= deps.config.max_depth {
        return;
    }
    registry.register(Arc::new(task::TaskTool::new(deps, git::Git::default())));
}
