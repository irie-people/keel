//! Walking the folders and reading what each kind of file says about itself.

use super::frontmatter::{self, Document, scalar};
use super::{Files, read};
use keel_core::ext::{AgentDef, CommandInfo, SkillInfo};
use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use yaml_rust2::Yaml;

/// The longest description kept, in characters.
const MAX_DESCRIPTION: usize = 1536;
/// The longest name kept, in characters.
const MAX_NAME: usize = 64;
/// Folders under `commands/` this deep are still read.
const MAX_COMMAND_DEPTH: usize = 8;

/// Items by name, each with the file it came from (`None` when built in).
type Named<T> = BTreeMap<String, (T, Option<PathBuf>)>;
/// A command and the `commands/` folder it was found in.
type Command = (CommandInfo, PathBuf);

#[derive(Default)]
struct Scan {
    skills: Named<SkillInfo>,
    commands: Named<Command>,
    agents: Named<AgentDef>,
    notes: Vec<String>,
}

pub(super) fn scan(dirs: &[PathBuf], builtin: Vec<AgentDef>) -> (Files, Vec<String>) {
    let mut scan = Scan::default();
    for agent in builtin {
        scan.agents.insert(agent.name.clone(), (agent, None));
    }
    for dir in dirs {
        // A skill's folder is given to the model, so it has to hold from any cwd.
        let dir = std::path::absolute(dir).unwrap_or_else(|_| dir.clone());
        scan.skills(&dir.join("skills"));
        let commands = dir.join("commands");
        scan.commands(&commands, &commands, 0);
        scan.agents(&dir.join("agents"));
    }
    let (commands, command_files) = scan
        .commands
        .into_values()
        .filter_map(|((info, root), file)| file.map(|f| (info, (f, root))))
        .unzip();
    let files = Files {
        skills: scan.skills.into_values().map(|(s, _)| s).collect(),
        commands,
        command_files,
        agents: scan.agents.into_values().map(|(a, _)| a).collect(),
    };
    (files, scan.notes)
}

impl Scan {
    fn note(&mut self, path: &Path, what: &str) {
        self.notes.push(format!("{}: {what}", path.display()));
    }

    /// The entries of `dir` in name order, hidden ones left out. A folder
    /// that is not there holds nothing.
    fn entries(&mut self, dir: &Path) -> Vec<PathBuf> {
        let read = match std::fs::read_dir(dir) {
            Ok(read) => read,
            Err(e) if e.kind() == ErrorKind::NotFound => return Vec::new(),
            Err(e) => {
                self.note(dir, &format!("cannot be read: {e}"));
                return Vec::new();
            }
        };
        let mut paths = Vec::new();
        for entry in read {
            match entry {
                Ok(e) if !e.file_name().to_string_lossy().starts_with('.') => paths.push(e.path()),
                Ok(_) => {}
                Err(e) => self.note(dir, &format!("cannot be read: {e}")),
            }
        }
        paths.sort();
        paths
    }

    /// The file's text, or a note saying why not.
    fn text(&mut self, path: &Path, folder: &Path) -> Option<String> {
        read::inside(path, folder)
            .map_err(|e| self.note(path, &format!("cannot be read: {e}")))
            .ok()
    }

    fn skills(&mut self, root: &Path) {
        for dir in self.entries(root) {
            // `metadata` follows a link, so a linked skill folder is a folder.
            match std::fs::metadata(&dir) {
                Ok(meta) if meta.is_dir() => {}
                Ok(_) => continue,
                Err(e) => {
                    self.note(&dir, &format!("cannot be read: {e}"));
                    continue;
                }
            }
            let file = dir.join("SKILL.md");
            if matches!(std::fs::metadata(&file), Err(e) if e.kind() == ErrorKind::NotFound) {
                continue;
            }
            let Some(text) = self.text(&file, &dir) else {
                continue;
            };
            let doc = frontmatter::parse(&text);
            let mut problems: Vec<String> = doc.problem.iter().cloned().collect();
            let Some(folder) = dir.file_name().and_then(|n| n.to_str()) else {
                self.note(&dir, "the folder's name is not text");
                continue;
            };
            let name = match doc.text("name") {
                Some(name) if valid_name(&name) => name,
                _ => {
                    if doc.has("name") {
                        problems.push("name cannot be used".to_string());
                    }
                    folder.to_string()
                }
            };
            if !valid_name(&name) {
                self.note(&dir, "the folder's name cannot be a skill's name");
                continue;
            }
            let disabled = flag(&doc, "disable-model-invocation", &mut problems);
            let invocable = flag(&doc, "user-invocable", &mut problems);
            // Whatever could not be read may have been what keeps it from the model.
            if !problems.is_empty() {
                let why = problems.join("; ");
                self.note(
                    &file,
                    &format!("{why}; the model is not offered this skill"),
                );
            }
            let info = SkillInfo {
                name: name.clone(),
                description: description(&doc),
                model_may_use: problems.is_empty() && !disabled.unwrap_or(false),
                user_may_run: invocable.unwrap_or(true),
                dir,
            };
            add(&mut self.skills, &mut self.notes, "skill", name, info, file);
        }
    }

    fn commands(&mut self, root: &Path, dir: &Path, depth: usize) {
        for path in self.entries(dir) {
            // A linked folder is not entered: it could lead back here.
            if std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()) {
                if depth < MAX_COMMAND_DEPTH {
                    self.commands(root, &path, depth + 1);
                } else {
                    self.note(&path, "too deep to be read");
                }
                continue;
            }
            if path.extension().is_none_or(|e| e != "md") {
                continue;
            }
            let Some(name) = command_name(root, &path) else {
                self.note(&path, "the path cannot be a command's name");
                continue;
            };
            let Some(text) = self.text(&path, root) else {
                continue;
            };
            let doc = frontmatter::parse(&text);
            if let Some(problem) = &doc.problem {
                self.note(&path, problem);
            }
            let info = CommandInfo {
                name: name.clone(),
                description: description(&doc),
                argument_hint: doc.text("argument-hint").map(|h| one_line(&h)),
            };
            let info = (info, root.to_path_buf());
            add(
                &mut self.commands,
                &mut self.notes,
                "command",
                name,
                info,
                path,
            );
        }
    }

    fn agents(&mut self, root: &Path) {
        for path in self.entries(root) {
            if path.extension().is_none_or(|e| e != "md") || path.is_dir() {
                continue;
            }
            let Some(text) = self.text(&path, root) else {
                continue;
            };
            let doc = frontmatter::parse(&text);
            let mut problems: Vec<String> = doc.problem.iter().cloned().collect();
            let stem = path.file_stem().and_then(|s| s.to_str());
            let name = if doc.has("name") {
                doc.text("name")
            } else {
                stem.map(str::to_string)
            };
            let name = name.filter(|n| valid_name(n));
            if name.is_none() {
                problems.push("has no name that can be used".to_string());
            }
            let tools = tool_list(&doc, "tools", &mut problems);
            let disallowed = tool_list(&doc, "disallowedTools", &mut problems);
            let max_turns = max_turns(&doc, &mut problems);
            // A file that is only half read could give an agent more than it says.
            let Some(name) = name.filter(|_| problems.is_empty()) else {
                let why = problems.join("; ");
                self.note(&path, &format!("{why}; the agent is left out"));
                continue;
            };
            let agent = AgentDef {
                name: name.clone(),
                description: doc
                    .text("description")
                    .map(|d| one_line(&d))
                    .unwrap_or_default(),
                prompt: doc.body.trim().to_string(),
                tools,
                disallowed_tools: disallowed.unwrap_or_default(),
                model: doc.text("model").filter(|m| m != "inherit"),
                max_turns,
            };
            add(
                &mut self.agents,
                &mut self.notes,
                "agent",
                name,
                agent,
                path,
            );
        }
    }
}

/// A yes-or-no key, and a problem when it says neither.
fn flag(doc: &Document<'_>, key: &str, problems: &mut Vec<String>) -> Option<bool> {
    doc.flag(key).unwrap_or_else(|()| {
        problems.push(format!("{key} should be true or false"));
        None
    })
}

/// The names under `key`, `None` when the file does not write it. A value
/// that is no list is a problem, an empty one included: it was meant to narrow
/// the agent.
fn tool_list(doc: &Document<'_>, key: &str, problems: &mut Vec<String>) -> Option<Vec<String>> {
    if !doc.has(key) {
        return None;
    }
    let tools = match doc.get(key) {
        Some(Yaml::String(list)) => Some(split_list(list)),
        Some(Yaml::Array(items)) => items.iter().map(scalar).collect(),
        _ => None,
    };
    if tools.is_none() {
        problems.push(format!("{key} should be a list of names"));
    }
    tools
}

fn max_turns(doc: &Document<'_>, problems: &mut Vec<String>) -> Option<u32> {
    if !doc.has("maxTurns") {
        return None;
    }
    let turns = doc
        .text("maxTurns")
        .and_then(|t| t.parse().ok())
        .filter(|n| *n > 0);
    if turns.is_none() {
        problems.push("maxTurns should be a whole number above zero".to_string());
    }
    turns
}

/// Put `item` under `name`, saying so when it takes another's place.
fn add<T>(
    items: &mut Named<T>,
    notes: &mut Vec<String>,
    kind: &str,
    name: String,
    item: T,
    file: PathBuf,
) {
    let shown = file.display().to_string();
    if let Some((_, old)) = items.insert(name.clone(), (item, Some(file))) {
        let old = old.map_or_else(|| "the built-in".to_string(), |p| p.display().to_string());
        notes.push(format!("{kind} {name:?}: {shown} replaces {old}"));
    }
}

/// `git/commit.md` under `root` is `git:commit`.
fn command_name(root: &Path, path: &Path) -> Option<String> {
    let relative = path.strip_prefix(root).ok()?.with_extension("");
    let parts: Option<Vec<&str>> = relative.iter().map(|p| p.to_str()).collect();
    let name = parts?.join(":");
    valid_name(&name).then_some(name)
}

/// Characters that draw nothing, or change how what follows is shown.
fn hidden(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}')
        || matches!(c, '\u{2066}'..='\u{2069}' | '\u{feff}' | '\u{e000}'..='\u{f8ff}')
}

/// No name may be long, break the line it is listed on, or hide what it says.
fn valid_name(name: &str) -> bool {
    let bad = |c: char| hidden(c) || (c.is_whitespace() && c != ' ') || matches!(c, '<' | '>');
    !name.is_empty()
        && name.chars().count() <= MAX_NAME
        && name.trim() == name
        && !name.contains("  ")
        && !name.chars().any(bad)
}

/// The file's `description`, else the first line it has to say, on one line.
fn description(doc: &Document<'_>) -> String {
    let text = doc.text("description").unwrap_or_else(|| {
        doc.body
            .lines()
            .map(|l| l.trim().trim_start_matches('#').trim())
            .find(|l| !l.is_empty())
            .unwrap_or_default()
            .to_string()
    });
    one_line(&text)
}

fn one_line(text: &str) -> String {
    let words: Vec<String> = text
        .split_whitespace()
        .map(|w| w.chars().filter(|c| !hidden(*c)).collect::<String>())
        .filter(|w| !w.is_empty())
        .collect();
    words.join(" ").chars().take(MAX_DESCRIPTION).collect()
}

/// Split on commas, but not the ones inside `Bash(a, b)`.
fn split_list(list: &str) -> Vec<String> {
    let mut depth = 0usize;
    list.split(|c| {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ => {}
        }
        c == ',' && depth == 0
    })
    .map(str::trim)
    .filter(|t| !t.is_empty())
    .map(str::to_string)
    .collect()
}
