//! Where the rules come from. keel's own config is one source; the settings
//! files of Claude Code are another, honoured as they stand, so what a user
//! closed there stays closed here whatever model runs. A project's
//! machine-local settings file is not read yet.

use crate::paths::Bases;
use crate::rules::{Rule, RuleError};
use serde::Deserialize;
use std::path::{Path, PathBuf};

/// Why the rules could not be loaded. keel does not start on one: running
/// without a rule the user wrote is worse than not running.
#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    #[error("cannot read {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{path} is not valid JSON: {message}")]
    Parse { path: PathBuf, message: String },
    #[error("{path}: {source}")]
    Rule {
        path: PathBuf,
        #[source]
        source: RuleError,
    },
}

/// The rules in force, by what they do.
#[derive(Clone, Debug, Default)]
pub struct Rules {
    pub deny: Vec<Rule>,
    pub ask: Vec<Rule>,
    pub allow: Vec<Rule>,
    /// Things the user should know: an allow rule left out, for one.
    pub notes: Vec<String>,
}

#[derive(Deserialize, Default)]
struct SettingsFile {
    #[serde(default)]
    permissions: RuleList,
}

/// Rules as they are written.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct RuleList {
    pub allow: Vec<String>,
    pub ask: Vec<String>,
    pub deny: Vec<String>,
}

/// Where to look.
#[derive(Clone, Debug)]
pub struct Sources {
    pub home: PathBuf,
    pub cwd: PathBuf,
    /// The rules of the user's own keel config.
    pub own: RuleList,
    /// Read Claude Code's settings files too.
    pub claude: bool,
    /// More settings files, such as one a host writes for a session.
    pub extra: Vec<PathBuf>,
    /// Whether the project may allow things. Its deny and ask rules always
    /// hold; its allow rules came with the code, so they wait for trust.
    pub trust_project: bool,
}

/// Load the rules of every source.
pub fn load(sources: &Sources) -> Result<Rules, SettingsError> {
    let mut rules = Rules::default();
    let bases = |root: &Path| Bases {
        home: sources.home.clone(),
        root: root.to_path_buf(),
        cwd: sources.cwd.clone(),
    };
    let here = bases(&sources.cwd);
    add(
        &mut rules,
        Path::new("keel's config.toml"),
        &sources.own,
        &here,
        true,
    )?;
    if sources.claude {
        let user = sources.home.join(".claude");
        add_file(&mut rules, &user.join("settings.json"), &bases(&user), true)?;
        if let Some(root) = project_root(&sources.cwd, &sources.home) {
            let file = root.join(".claude").join("settings.json");
            add_file(&mut rules, &file, &bases(&root), sources.trust_project)?;
        }
    }
    for path in &sources.extra {
        add_file(&mut rules, path, &here, true)?;
    }
    Ok(rules)
}

/// The nearest folder from `cwd` up that has a `.claude`, the home folder's
/// own aside.
fn project_root(cwd: &Path, home: &Path) -> Option<PathBuf> {
    cwd.ancestors()
        .find(|d| *d != home && d.join(".claude").is_dir())
        .map(Path::to_path_buf)
}

fn add_file(
    rules: &mut Rules,
    path: &Path,
    bases: &Bases,
    trust: bool,
) -> Result<(), SettingsError> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(source) => {
            return Err(SettingsError::Read {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    if text.trim().is_empty() {
        return Ok(());
    }
    let file: SettingsFile = serde_json::from_str(&text).map_err(|e| SettingsError::Parse {
        path: path.to_path_buf(),
        message: e.to_string(),
    })?;
    add(rules, path, &file.permissions, bases, trust)
}

fn add(
    rules: &mut Rules,
    path: &Path,
    from: &RuleList,
    bases: &Bases,
    trust: bool,
) -> Result<(), SettingsError> {
    let strict = |text: &String| {
        Rule::parse(text, bases).map_err(|source| SettingsError::Rule {
            path: path.to_path_buf(),
            source,
        })
    };
    for text in &from.deny {
        rules.deny.push(strict(text)?);
    }
    for text in &from.ask {
        rules.ask.push(strict(text)?);
    }
    if !trust {
        if !from.allow.is_empty() {
            rules.notes.push(format!(
                "{} has allow rules ({}); they wait until the folder is in `trust` in keel's config",
                path.display(),
                from.allow.len()
            ));
        }
        return Ok(());
    }
    for text in &from.allow {
        // An allow rule keel cannot read only means one more question.
        match Rule::parse(text, bases) {
            Ok(rule) => rules.allow.push(rule),
            Err(e) => rules.notes.push(format!("{}: {e}", path.display())),
        }
    }
    Ok(())
}
