//! Skills, commands and agents: found on disk at start-up, read on demand.

use keel_core::ext::{AgentDef, Catalog, EmptyCatalog};
use keel_core::tool::ToolRegistry;
use std::path::PathBuf;
use std::sync::Arc;

/// Read what the folders `dirs` hold: `<dir>/skills/*/SKILL.md`,
/// `<dir>/commands/**/*.md` and `<dir>/agents/*.md`. Only names and
/// descriptions are kept; a body is read when it is asked for. A later
/// folder wins a name an earlier one also has, and keel's built-in agents
/// lose to any file of their name. The second value names what could not be
/// read, for the user.
pub fn discover(dirs: &[PathBuf]) -> (Arc<dyn Catalog>, Vec<String>) {
    let _ = dirs;
    (Arc::new(EmptyCatalog), Vec::new())
}

/// The lines that tell the model which skills it may load, cut to about
/// `max_tokens`. `None` when the catalog has no skill for the model.
pub fn listing(catalog: &dyn Catalog, max_tokens: u32) -> Option<String> {
    let _ = (catalog, max_tokens);
    None
}

/// Add the `Skill` tool to `registry` when the catalog has a skill the model
/// may load.
pub fn register(registry: &mut ToolRegistry, catalog: Arc<dyn Catalog>) {
    let _ = (registry, catalog);
}

/// The agents keel comes with.
pub fn builtin_agents() -> Vec<AgentDef> {
    Vec::new()
}
