//! `Skill`: load a skill by name, or find one by words.

use super::listing::line;
use async_trait::async_trait;
use keel_core::ext::{Catalog, SkillInfo};
use keel_core::tool::{PathGuard, ToolRegistry};
use keel_core::{AccessKind, Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use serde_json::{Value, json};
use std::sync::Arc;

const MATCHES: usize = 10;
/// How much of a description a search result shows.
const RESULT_CUT: usize = 160;

/// Add the `Skill` tool to `registry` when the catalog has a skill the model
/// may load.
pub fn register(registry: &mut ToolRegistry, catalog: Arc<dyn Catalog>) {
    if catalog.skills().iter().any(|s| s.model_may_use) {
        registry.register(Arc::new(SkillTool { catalog }));
    }
}

struct SkillTool {
    catalog: Arc<dyn Catalog>,
}

fn field<'a>(input: &'a Value, key: &str) -> Option<&'a str> {
    let value = input.get(key)?.as_str()?.trim();
    (!value.is_empty()).then_some(value)
}

impl SkillTool {
    fn usable(&self) -> impl Iterator<Item = &SkillInfo> {
        self.catalog.skills().iter().filter(|s| s.model_may_use)
    }

    fn load(&self, name: &str, guard: &dyn PathGuard) -> Result<String, ToolError> {
        // A hidden or closed skill answers exactly as a missing one does.
        let open = |skill: &SkillInfo| {
            let file = skill.dir.join("SKILL.md");
            let real = std::fs::canonicalize(&file);
            guard.readable(&file) && real.is_ok_and(|real| guard.readable(&real))
        };
        if !self.usable().any(|s| s.name == name && open(s)) {
            return Err(ToolError::NotFound(format!("no skill named {name:?}")));
        }
        self.catalog
            .skill(name)
            .map_err(|e| ToolError::Failed(e.to_string()))
    }

    /// Skills that have the query's words, most words first; a word in the
    /// name counts for more than one in the description.
    fn search(&self, query: &str) -> String {
        let query = query.to_lowercase();
        let words: Vec<&str> = query.split_whitespace().collect();
        let mut hits: Vec<(usize, &SkillInfo)> = self
            .usable()
            .filter_map(|skill| {
                let name = skill.name.to_lowercase();
                let description = skill.description.to_lowercase();
                let score: usize = words
                    .iter()
                    .map(|w| {
                        2 * usize::from(name.contains(w)) + usize::from(description.contains(w))
                    })
                    .sum();
                (score > 0).then_some((score, skill))
            })
            .collect();
        // Stable, so equal scores stay in name order.
        hits.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        if hits.is_empty() {
            return "No skill matches.".to_string();
        }
        let lines: Vec<String> = hits
            .iter()
            .take(MATCHES)
            .map(|(_, skill)| line(skill, RESULT_CUT))
            .collect();
        lines.join("\n")
    }
}

#[async_trait]
impl Tool for SkillTool {
    fn name(&self) -> &str {
        "Skill"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "Skill",
            "Load a skill's instructions by name, or search skills by query.",
            json!({
                "type": "object",
                "properties": {
                    "name": {"type": "string"},
                    "query": {"type": "string"}
                }
            }),
        )
    }

    fn access(&self, _input: &Value) -> AccessKind {
        AccessKind::Read
    }

    fn describe(&self, input: &Value) -> String {
        match (field(input, "name"), field(input, "query")) {
            (Some(name), _) => format!("Skill {name}"),
            (None, Some(query)) => format!("Skill search {query}"),
            (None, None) => "Skill".to_string(),
        }
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        if ctx.cancel.is_cancelled() {
            return Err(ToolError::Cancelled);
        }
        let text = match (field(&input, "name"), field(&input, "query")) {
            (Some(name), _) => self.load(name, ctx.guard.as_ref())?,
            (None, Some(query)) => self.search(query),
            (None, None) => {
                return Err(ToolError::InvalidInput(
                    "give a skill's name, or a query to search for one".to_string(),
                ));
            }
        };
        Ok(ToolOutput::text(ctx.limits.fit(&text)))
    }
}
