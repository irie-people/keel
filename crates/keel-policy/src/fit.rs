//! How much of a call a rule speaks about, for a hook's `if`.

use crate::paths::{Bases, real_path};
use crate::rules::{Rule, RuleError};
use crate::{session, shell};
use keel_core::permission::PolicyCall;
use std::path::PathBuf;

/// How much of a call a rule fits, least first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Fit {
    No,
    /// Some of it, a command with more around it than the rule says, or a
    /// line that cannot be read for certain.
    Part,
    /// All of it: the line is one bare command the rule covers, or the rule
    /// covers every file the call names, where it really lies.
    Whole,
}

/// How much of `call` the rule `rule` fits. A rule that is only a tool's name
/// fits every call of that tool.
pub fn fit(rule: &str, call: &PolicyCall<'_>, bases: &Bases) -> Result<Fit, RuleError> {
    let rule = Rule::parse(rule, bases)?;
    if rule.whole_tool(call.tool) {
        return Ok(Fit::Whole);
    }
    if call.tool != "Bash" {
        // Where the files really are: a link does not bring one under a rule.
        let paths: Vec<PathBuf> = call.paths.iter().map(|p| real_path(p)).collect();
        let real = PolicyCall {
            paths: &paths,
            ..*call
        };
        return Ok(if rule.covers(&real) {
            Fit::Whole
        } else if rule.touches(call, None) || rule.touches(&real, None) {
            Fit::Part
        } else {
            Fit::No
        });
    }
    let command = call.input.get("command").and_then(|c| c.as_str());
    let line = shell::analyse(command.unwrap_or(""));
    // A rule for another tool says nothing about a command, read or not.
    if !rule.names(call.tool) {
        return Ok(Fit::No);
    }
    if line.opaque {
        return Ok(Fit::Part);
    }
    // Whole only for one command, as the rule says it and nothing around it.
    if let [part] = line.parts.as_slice()
        && session::allows(&rule, part)
    {
        return Ok(Fit::Whole);
    }
    let some = line.parts.iter().any(|p| rule.matches_command(p));
    Ok(if some { Fit::Part } else { Fit::No })
}
