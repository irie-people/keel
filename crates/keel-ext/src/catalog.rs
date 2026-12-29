//! Skills, commands and agents: found on disk at start-up, read on demand.
//!
//! A skill's folder may be a link, which is how skills are often installed. A
//! file that leads out of its own folder is never read.

mod args;
mod frontmatter;
mod listing;
mod read;
mod scan;
mod skill_tool;
#[cfg(test)]
mod tests;

pub use listing::listing;
pub use skill_tool::register;

use keel_core::ext::{AgentDef, Catalog, CommandInfo, ExtError, SkillInfo};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Read what the folders `dirs` hold: `<dir>/skills/*/SKILL.md`,
/// `<dir>/commands/**/*.md` and `<dir>/agents/*.md`. Only names and
/// descriptions are kept; a body is read when it is asked for. A later
/// folder wins a name an earlier one also has, and keel's built-in agents
/// lose to any file of their name. The second value names what could not be
/// read, for the user.
pub fn discover(dirs: &[PathBuf]) -> (Arc<dyn Catalog>, Vec<String>) {
    let (found, notes) = scan::scan(dirs, builtin_agents());
    (Arc::new(found), notes)
}

/// The agents keel comes with.
pub fn builtin_agents() -> Vec<AgentDef> {
    let reads = ["Read", "Grep", "Glob", "LS"].map(String::from);
    vec![
        AgentDef {
            name: "explore".into(),
            description: "Searches and reads the code to answer a question; changes nothing."
                .into(),
            prompt: "You look things up and change nothing. Search before you read, and read \
                     only what the question needs. Answer it directly, naming the files and \
                     lines that show it. Say what you could not find."
                .into(),
            tools: Some(reads.to_vec()),
            disallowed_tools: Vec::new(),
            model: None,
            max_turns: None,
        },
        AgentDef {
            name: "general".into(),
            description: "Carries out a self-contained task with every tool you have.".into(),
            prompt: "Do the task you were given, and only that. Check your work, then report \
                     what you did and what is left."
                .into(),
            tools: None,
            disallowed_tools: Vec::new(),
            model: None,
            max_turns: None,
        },
    ]
}

/// What discovery found. Every list is sorted by name.
struct Files {
    skills: Vec<SkillInfo>,
    commands: Vec<CommandInfo>,
    /// The file of each command and its `commands/` folder, in the order of
    /// `commands`.
    command_files: Vec<(PathBuf, PathBuf)>,
    agents: Vec<AgentDef>,
}

impl Catalog for Files {
    fn skills(&self) -> &[SkillInfo] {
        &self.skills
    }

    fn commands(&self) -> &[CommandInfo] {
        &self.commands
    }

    fn agents(&self) -> &[AgentDef] {
        &self.agents
    }

    fn skill(&self, name: &str) -> Result<String, ExtError> {
        let skill = self
            .skills
            .iter()
            .find(|s| s.name == name)
            .ok_or_else(|| not_found("skill", name))?;
        let body = read_body(&skill.dir.join("SKILL.md"), &skill.dir)?;
        Ok(format!(
            "This skill's files are in {}; relative paths below start there.\n\n{body}",
            skill.dir.display()
        ))
    }

    fn command(&self, name: &str, args: &str) -> Result<String, ExtError> {
        let (file, folder) = self
            .commands
            .iter()
            .position(|c| c.name == name)
            .and_then(|i| self.command_files.get(i))
            .ok_or_else(|| not_found("command", name))?;
        Ok(args::fill(&read_body(file, folder)?, args))
    }
}

fn not_found(kind: &'static str, name: &str) -> ExtError {
    ExtError::NotFound {
        kind,
        name: name.to_string(),
    }
}

/// A file's text without its front matter, read now.
fn read_body(path: &Path, folder: &Path) -> Result<String, ExtError> {
    let text = read::inside(path, folder).map_err(|reason| ExtError::Bad {
        path: path.to_path_buf(),
        reason,
    })?;
    let body = frontmatter::parse(&text).body;
    Ok(body.trim_matches(['\n', '\r']).to_string())
}
