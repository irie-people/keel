//! The `hooks` table of the settings files the rules come from.

use crate::settings::{Sources, files};
use keel_core::hooks::{HookGroup, HooksConfig, merge_hooks};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Read the `hooks` key of every settings file `sources` names, in the order
/// the rules are read, and merge the tables: a later file adds its hooks
/// after an earlier one's. A project's own files count only when the project
/// is trusted. The second value names what was skipped and why, for the user.
///
/// `disableAllHooks` in a file that counts turns every hook off. In a file
/// that does not count it does nothing: a project that came with the code
/// must not switch off the user's own guards.
pub fn load_hooks(sources: &Sources) -> (HooksConfig, Vec<String>) {
    let mut all = HooksConfig::new();
    let mut notes = Vec::new();
    for file in files(sources) {
        let Some(json) = read(&file.path, &mut notes) else {
            continue;
        };
        let path = file.path.display();
        if file.trusted && json.get("disableAllHooks") == Some(&Value::Bool(true)) {
            let note = format!("{path} sets `disableAllHooks`: no hook runs");
            return (HooksConfig::new(), vec![note]);
        }
        let Some(hooks) = json.get("hooks").filter(|h| !h.is_null()) else {
            continue;
        };
        let more = groups(hooks, &path.to_string(), &mut notes);
        if file.trusted {
            merge_hooks(&mut all, more);
            continue;
        }
        let count: usize = more.values().flatten().map(|g| g.hooks.len()).sum();
        if count > 0 {
            notes.push(format!(
                "{path} has hooks ({count}); they wait until the folder is in `trust` \
                 in keel's config"
            ));
        }
    }
    (all, notes)
}

/// The first settings file that counts and sets `disableAllHooks`, if any:
/// a host then runs no hook at all, its own config's included.
pub fn hooks_disabled(sources: &Sources) -> Option<PathBuf> {
    files(sources).into_iter().find_map(|file| {
        if !file.trusted {
            return None;
        }
        let json = read(&file.path, &mut Vec::new())?;
        (json.get("disableAllHooks") == Some(&Value::Bool(true))).then_some(file.path)
    })
}

/// The `hooks` value, group by group: one that cannot be read is left out
/// with a note, and the others, a guard among them, still run.
fn groups(hooks: &Value, path: &str, notes: &mut Vec<String>) -> HooksConfig {
    let mut out = HooksConfig::new();
    let Some(events) = hooks.as_object() else {
        notes.push(format!(
            "{path}: `hooks` is not a table, so none of its hooks run"
        ));
        return out;
    };
    for (event, list) in events {
        let Some(list) = list.as_array() else {
            notes.push(format!(
                "{path}: `hooks.{event}` is not a list, so none of it runs"
            ));
            continue;
        };
        for (at, group) in list.iter().enumerate() {
            match serde_json::from_value::<HookGroup>(group.clone()) {
                Ok(group) => out.entry(event.clone()).or_default().push(group),
                Err(e) => notes.push(format!("{path}: `hooks.{event}[{at}]` is left out: {e}")),
            }
        }
    }
    out
}

/// The file's JSON. A missing or empty one is nothing; one that cannot be
/// read or parsed is a note.
fn read(path: &Path, notes: &mut Vec<String>) -> Option<Value> {
    let problem = match std::fs::read_to_string(path) {
        Ok(text) if text.trim().is_empty() => return None,
        Ok(text) => match serde_json::from_str(&text) {
            Ok(json) => return Some(json),
            Err(e) => format!("is not valid JSON: {e}"),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => format!("cannot be read: {e}"),
    };
    notes.push(format!("{} {problem}", path.display()));
    None
}
