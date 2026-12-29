//! keel-tools: the file tools of keel: `Read`, `Write`, `Edit`, `Glob`, `Grep`
//! and `LS`. Each is a [`keel_core::Tool`]; [`register_all`] adds the six to a
//! registry. `MultiEdit` and `ApplyPatch` are added only when asked for by name
//! ([`register_extra`]), since each listed tool costs every request its schema.
//! [`RecallTool`] searches past sessions; it needs the session store, so whoever
//! has one registers it.
//! Tool names follow Claude Code's so permission rules carry over.
#![forbid(unsafe_code)]

mod apply_patch;
mod edit;
mod glob;
mod grep;
mod ls;
mod multi_edit;
mod paths;
mod read;
mod recall;
mod write;

use std::sync::Arc;

pub use apply_patch::ApplyPatchTool;
pub use edit::EditTool;
pub use glob::GlobTool;
pub use grep::GrepTool;
pub use ls::LsTool;
pub use multi_edit::MultiEditTool;
pub use read::ReadTool;
pub use recall::RecallTool;
pub use write::WriteTool;

/// Add all six file tools to `registry`, replacing any of the same name.
pub fn register_all(registry: &mut keel_core::ToolRegistry) {
    registry.register(Arc::new(ReadTool));
    registry.register(Arc::new(WriteTool));
    registry.register(Arc::new(EditTool));
    registry.register(Arc::new(GlobTool));
    registry.register(Arc::new(GrepTool));
    registry.register(Arc::new(LsTool));
}

/// Add the tools that are listed only when the config names them
/// (`MultiEdit`, `ApplyPatch`). The names that are none of them come back,
/// for the caller to report.
pub fn register_extra(registry: &mut keel_core::ToolRegistry, names: &[String]) -> Vec<String> {
    let mut unknown = Vec::new();
    for name in names {
        match name.as_str() {
            "MultiEdit" => registry.register(Arc::new(MultiEditTool)),
            "ApplyPatch" => registry.register(Arc::new(ApplyPatchTool)),
            _ => unknown.push(name.clone()),
        }
    }
    unknown
}

#[cfg(test)]
mod tests {
    use super::*;
    use keel_core::tool::validate_input;
    use serde_json::{Value, json};

    fn registry() -> keel_core::ToolRegistry {
        let mut r = keel_core::ToolRegistry::new();
        register_all(&mut r);
        r
    }

    #[test]
    fn every_tool_input_validates_against_its_schema() {
        let cases: Vec<(&str, Value, Value)> = vec![
            (
                "Read",
                json!({"file_path": "/a", "offset": 2}),
                json!({"file_path": 3}),
            ),
            (
                "Write",
                json!({"file_path": "/a", "content": "x"}),
                json!({"file_path": "/a"}),
            ),
            (
                "Edit",
                json!({"file_path": "/a", "old_string": "a", "new_string": "b", "replace_all": true}),
                json!({"file_path": "/a", "old_string": "a", "new_string": "b", "replace_all": "yes"}),
            ),
            (
                "Glob",
                json!({"pattern": "*.rs", "path": "/a"}),
                json!({"path": "/a"}),
            ),
            (
                "Grep",
                json!({"pattern": "x", "-i": true, "-A": 2, "output_mode": "content"}),
                json!({"pattern": "x", "-A": "two"}),
            ),
            (
                "LS",
                json!({"path": "/a", "ignore": ["*.o"]}),
                json!({"path": "/a", "ignore": "x"}),
            ),
        ];
        let reg = registry();
        assert_eq!(reg.len(), cases.len());
        for (name, good, bad) in cases {
            let tool = reg.get(name).expect("registered");
            let spec = tool.spec();
            assert_eq!(spec.name, name);
            assert_eq!(tool.name(), name);
            assert!(!spec.description.is_empty());
            assert_eq!(validate_input(&spec.input_schema, &good), Ok(()), "{name}");
            assert!(validate_input(&spec.input_schema, &bad).is_err(), "{name}");
        }
    }

    #[test]
    fn specs_are_deterministic() {
        assert_eq!(registry().specs(), registry().specs());
    }

    /// By keel's own count, a byte every three. The six go out with every
    /// request, so a word added to one is paid for by taking one out.
    #[test]
    fn the_six_tools_specs_fit_their_token_caps() {
        let caps = [
            ("Read", 205),
            ("Write", 170),
            ("Edit", 235),
            ("Glob", 175),
            ("Grep", 485),
            ("LS", 145),
        ];
        let reg = registry();
        assert_eq!(reg.len(), caps.len());
        let over: Vec<String> = caps
            .iter()
            .filter_map(|(name, cap)| {
                let spec = reg.get(name).expect("registered").spec();
                let json = serde_json::to_string(&spec).expect("json");
                let tokens = keel_core::util::estimate_tokens(&json);
                (tokens > *cap).then(|| format!("{name}: {tokens} tokens, cap {cap}"))
            })
            .collect();
        assert!(over.is_empty(), "{over:?}");
    }

    #[test]
    fn register_extra_adds_only_what_is_named_and_returns_the_rest() {
        let cases: [(&[&str], &[&str], &[&str]); 4] = [
            (
                &["MultiEdit", "ApplyPatch"],
                &["ApplyPatch", "MultiEdit"],
                &[],
            ),
            (&["ApplyPatch"], &["ApplyPatch"], &[]),
            (&["MultiEdit", "Teleport"], &["MultiEdit"], &["Teleport"]),
            (&[], &[], &[]),
        ];
        for (asked, registered, unknown) in cases {
            let asked: Vec<String> = asked.iter().map(|s| s.to_string()).collect();
            let mut r = keel_core::ToolRegistry::new();
            assert_eq!(register_extra(&mut r, &asked), unknown, "{asked:?}");
            assert_eq!(r.names(), registered, "{asked:?}");
        }
    }

    #[test]
    fn extra_tools_write_and_their_specs_fit_their_token_caps() {
        let mut r = keel_core::ToolRegistry::new();
        register_extra(&mut r, &["MultiEdit".into(), "ApplyPatch".into()]);
        for (name, cap) in [("MultiEdit", 110), ("ApplyPatch", 100)] {
            let tool = r.get(name).unwrap();
            let spec = tool.spec();
            assert_eq!(spec.name, name);
            let tokens = keel_core::util::estimate_tokens(&serde_json::to_string(&spec).unwrap());
            assert!(tokens <= cap, "{name}: {tokens} tokens, cap {cap}");
            assert_eq!(tool.access(&json!({})), keel_core::AccessKind::Write);
        }
    }
}
