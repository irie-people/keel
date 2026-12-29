//! Extensions the user keeps as files: skills, slash commands and subagent
//! definitions.
//!
//! Only names and one-line descriptions are held in memory and shown to the
//! model; a body is read when it is asked for, so three hundred skills cost
//! the prompt about as much as three. keel-ext finds and reads the files.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// A skill as listed: enough to choose it, not its body.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillInfo {
    pub name: String,
    pub description: String,
    /// The skill's folder, which holds `SKILL.md` and the files it names.
    pub dir: PathBuf,
    /// False keeps the skill out of the model's listing and its reach.
    pub model_may_use: bool,
    /// True lets the user run it by name, as a slash command.
    pub user_may_run: bool,
}

/// A slash command kept as a file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandInfo {
    /// Without the slash; a file in a subfolder is `folder:name`.
    pub name: String,
    pub description: String,
    /// What to type after the name, as its file says (`<file> [line]`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argument_hint: Option<String>,
}

/// What a subagent is: who it is told to be and what it may use.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentDef {
    pub name: String,
    /// When to hand work to it, for the model that chooses.
    pub description: String,
    /// Its system prompt, after keel's own.
    pub prompt: String,
    /// The tools it may call. `None` is every tool its parent has; it never
    /// gets one its parent lacks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<String>>,
    /// Tools it never gets, whatever `tools` says.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disallowed_tools: Vec<String>,
    /// A model spec of its own, else the parent's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// A cap on its model calls for one task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_turns: Option<u32>,
}

/// Why an extension could not be used.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ExtError {
    #[error("no {kind} named {name:?}")]
    NotFound { kind: &'static str, name: String },
    #[error("{}: {reason}", path.display())]
    Bad { path: PathBuf, reason: String },
}

/// The skills, commands and agents found when the session started.
pub trait Catalog: Send + Sync {
    fn skills(&self) -> &[SkillInfo];

    fn commands(&self) -> &[CommandInfo];

    fn agents(&self) -> &[AgentDef];

    /// A skill's body, read now, with its folder named so that the files it
    /// refers to can be found.
    fn skill(&self, name: &str) -> Result<String, ExtError>;

    /// A command's text with `$ARGUMENTS`, `$1`, `$2`... filled in from `args`.
    fn command(&self, name: &str, args: &str) -> Result<String, ExtError>;

    /// The agent of that name.
    fn agent(&self, name: &str) -> Option<&AgentDef> {
        self.agents().iter().find(|a| a.name == name)
    }
}

/// Holds nothing.
#[derive(Clone, Copy, Debug, Default)]
pub struct EmptyCatalog;

impl Catalog for EmptyCatalog {
    fn skills(&self) -> &[SkillInfo] {
        &[]
    }

    fn commands(&self) -> &[CommandInfo] {
        &[]
    }

    fn agents(&self) -> &[AgentDef] {
        &[]
    }

    fn skill(&self, name: &str) -> Result<String, ExtError> {
        Err(ExtError::NotFound {
            kind: "skill",
            name: name.to_string(),
        })
    }

    fn command(&self, name: &str, _args: &str) -> Result<String, ExtError> {
        Err(ExtError::NotFound {
            kind: "command",
            name: name.to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_empty_catalog_names_what_is_missing() {
        let catalog = EmptyCatalog;
        assert!(catalog.skills().is_empty());
        assert!(catalog.agent("explore").is_none());
        let err = catalog.skill("deploy").unwrap_err();
        assert_eq!(err.to_string(), "no skill named \"deploy\"");
        let err = catalog.command("fix", "").unwrap_err();
        assert_eq!(err.to_string(), "no command named \"fix\"");
    }
}
