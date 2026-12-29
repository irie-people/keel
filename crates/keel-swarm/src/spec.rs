//! What the model is shown of `Task`. Every request carries it, so it has a
//! fixed budget, and the agents' names and purposes share what is left of it.

use keel_core::ToolSpec;
use keel_core::ext::AgentDef;
use keel_core::util::estimate_tokens;
use serde_json::json;

/// The most the whole spec may cost, in tokens.
pub(crate) const MAX_TOKENS: u64 = 160;

/// The agent a task goes to when it names none.
pub(crate) const DEFAULT_AGENT: &str = "general";

const DESCRIPTION: &str = "Give a subagent a task; returns its report. It sees only the prompt, \
     so say all it needs. isolation: edit in a separate git worktree. Agents: ";

/// The spec, with as much about `agents` as fits.
pub(crate) fn build(agents: &[AgentDef]) -> ToolSpec {
    // The default first, so that a long list never cuts it off.
    let (first, rest): (Vec<&AgentDef>, Vec<&AgentDef>) =
        agents.iter().partition(|a| a.name == DEFAULT_AGENT);
    let agents: Vec<&AgentDef> = first.into_iter().chain(rest).collect();

    for words in (2..=8).rev() {
        let list: Vec<String> = agents.iter().map(|a| entry(a, words)).collect();
        let spec = with(&list.join("; "));
        if fits(&spec) {
            return spec;
        }
    }
    let names: Vec<&str> = agents.iter().map(|a| a.name.as_str()).collect();
    let spec = with(&names.join(", "));
    if fits(&spec) {
        return spec;
    }
    // Too many even so. A call that names an unknown agent is answered with
    // the whole list, so the rest can still be found.
    let mut list = String::new();
    for name in names {
        let longer = format!("{list}{name}, ");
        if fits(&with(&format!("{longer}…"))) {
            list = longer;
        }
    }
    with(&format!("{list}…"))
}

fn with(agents: &str) -> ToolSpec {
    ToolSpec::new(
        "Task",
        format!("{DESCRIPTION}{agents}"),
        json!({
            "type": "object",
            "properties": {
                "prompt": {"type": "string"},
                "agent": {"type": "string"},
                "isolation": {"type": "string", "enum": ["worktree"]}
            },
            "required": ["prompt"]
        }),
    )
}

fn fits(spec: &ToolSpec) -> bool {
    serde_json::to_string(spec).is_ok_and(|json| estimate_tokens(&json) <= MAX_TOKENS)
}

/// `name: the first words of its description`.
fn entry(agent: &AgentDef, words: usize) -> String {
    let about: Vec<&str> = agent.description.split_whitespace().take(words).collect();
    let about = about.join(" ");
    let about = about.trim_end_matches(|c: char| c.is_ascii_punctuation());
    if about.is_empty() {
        agent.name.clone()
    } else {
        format!("{}: {about}", agent.name)
    }
}
