//! The parts a session is put together from: the MCP servers it may start,
//! the folders its skills come from, its tools and its hooks.

use super::{Env, Flags};
use crate::access::Place;
use crate::mcp_file;
use keel_agent::TodoWriteTool;
use keel_core::config::{McpServerConfig, SubagentConfig};
use keel_core::ext::{AgentDef, Catalog};
use keel_core::hooks::{HookCall, HookRunner, HooksConfig, NoHooks, merge_hooks};
use keel_core::host::{ChildSpec, HostError};
use keel_core::permission::PolicyCall;
use keel_core::tool::{AccessKind, CALL_TOOL, ToolRegistry};
use keel_core::{KeelConfig, util};
use keel_exec::{ExecOptions, Sandbox, Shells};
use keel_hooks::{CommandHooks, HookEnv, IfCheck, IfFit};
use keel_mcp::{ClientOptions, McpClients, ServerState};
use keel_policy::{Bases, Fit};
use keel_store::FileStore;
use keel_tools::RecallTool;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The tool that loads a skill.
pub const SKILL_TOOL: &str = "Skill";
/// The tool that starts a subagent.
pub const TASK_TOOL: &str = "Task";
/// What the user is told about something of a project they do not trust.
const WAITS: &str = "wait until the folder is in `trust` in keel's config";
/// As many subagents at once on a model that runs on this machine, and on
/// one that does not, when the config names no number.
const LOCAL_AT_ONCE: u32 = 1;
const REMOTE_AT_ONCE: u32 = 4;

/// The MCP servers a session may start, and the files that named them.
pub struct Servers {
    pub table: BTreeMap<String, McpServerConfig>,
    pub files: Vec<PathBuf>,
}

/// Gather the servers: the config's, the project's `.mcp.json` when its
/// folder is trusted, each `--mcp-config` file, then those whoever opens the
/// session asks for. A later one wins a name.
pub fn mcp_servers(
    config: &KeelConfig,
    flags: &Flags,
    place: &Place<'_>,
    asked: BTreeMap<String, McpServerConfig>,
    notes: &mut Vec<String>,
) -> Result<Servers, HostError> {
    let mut table = config.mcp_servers.clone();
    let mut files = Vec::new();
    if let Some(path) = mcp_file::project_file(place.project, place.home) {
        files.push(path.clone());
        let trusted = path.parent().is_some_and(|dir| config.trusts(dir));
        match mcp_file::read(&path) {
            Ok(file) if trusted => {
                notes.extend(file.notes);
                table.extend(file.servers);
            }
            Ok(file) if !file.servers.is_empty() => notes.push(format!(
                "{} names MCP servers ({}); they {WAITS}",
                path.display(),
                file.servers.len()
            )),
            Ok(_) => {}
            Err(e) => notes.push(e),
        }
    }
    for path in &flags.mcp_configs {
        let file =
            mcp_file::read(path).map_err(|e| HostError::Failed(format!("--mcp-config: {e}")))?;
        files.push(util::real(path));
        notes.extend(file.notes);
        table.extend(file.servers);
    }
    table.extend(asked);
    Ok(Servers { table, files })
}

/// How keel names itself to a server, where a server's command starts, and
/// what of keel's environment it is not given: a server is someone else's
/// program, so it sees no more than a command or a hook does.
pub fn client_options(project: &Path) -> ClientOptions {
    ClientOptions {
        name: "keel".to_string(),
        version: keel_core::VERSION.to_string(),
        cwd: project.to_path_buf(),
        scrub_env_prefixes: ExecOptions::default().scrub_env_prefixes,
        ..ClientOptions::default()
    }
}

/// The servers that did not start, for the user.
pub fn server_notes(clients: &McpClients) -> Vec<String> {
    clients
        .status()
        .into_iter()
        .filter(|server| server.state == ServerState::Failed)
        .map(|server| {
            let why = server
                .error
                .unwrap_or_else(|| "no reason given".to_string());
            format!("the MCP server {} did not start: {why}", server.name)
        })
        .collect()
}

/// Whether `dir` holds skills, commands or agents.
fn holds_extensions(dir: &Path) -> bool {
    ["skills", "commands", "agents"]
        .iter()
        .any(|kind| dir.join(kind).is_dir())
}

/// The folders skills, commands and agents are read from, a later one
/// winning a name: keel's own config folder, the folders the config lists,
/// then the project's `.keel`. What comes with a project counts only when
/// the user trusts its folder. Another harness's folders are read when the
/// config lists them, never by default.
pub fn extension_dirs(
    config: &KeelConfig,
    env: &Env,
    place: &Place<'_>,
    notes: &mut Vec<String>,
) -> Vec<PathBuf> {
    let mut dirs = vec![env.config_dir.clone()];
    let project_trusted = config.trusts(place.project);
    for entry in &config.extensions.dirs {
        let dir = util::expand_tilde(entry);
        if dir.is_absolute() {
            dirs.push(dir);
        } else if project_trusted {
            dirs.push(place.project.join(dir));
        } else {
            notes.push(format!(
                "extensions.dirs names {entry}, a folder of this project; its skills {WAITS}"
            ));
        }
    }
    let own = place
        .project
        .ancestors()
        .filter(|dir| *dir != place.home)
        .map(|dir| dir.join(".keel"))
        .find(|keel| keel.is_dir() && *keel != env.config_dir);
    if let Some(keel) = own {
        let trusted = keel.parent().is_some_and(|dir| config.trusts(dir));
        if trusted {
            dirs.push(keel);
        } else if holds_extensions(&keel) {
            notes.push(format!(
                "{} has skills, commands or agents; they {WAITS}",
                keel.display()
            ));
        }
    }
    dirs
}

/// The config's limits for subagents, with the number that may run at once
/// filled in: a model on this machine answers one request at a time.
pub fn subagents(config: &KeelConfig, local: bool) -> SubagentConfig {
    let mut limits = config.subagents.clone();
    if limits.max_parallel == 0 {
        limits.max_parallel = if local { LOCAL_AT_ONCE } else { REMOTE_AT_ONCE };
    }
    limits
}

/// What a session's tools are made from.
pub struct ToolParts<'a> {
    pub config: &'a KeelConfig,
    pub store: Arc<FileStore>,
    pub sandbox: Option<Sandbox>,
    pub spill_dir: PathBuf,
    pub catalog: Arc<dyn Catalog>,
    pub mcp: Option<Arc<McpClients>>,
    /// Set for a subagent: it never gets a tool its parent lacks.
    pub child: Option<&'a ChildSpec>,
    /// The agent the session runs as, which may name its tools.
    pub def: Option<&'a AgentDef>,
    /// For the Task tool. Its `parent_tools` is filled in here.
    pub task: keel_swarm::TaskDeps,
}

pub struct Built {
    pub registry: ToolRegistry,
    pub shells: Shells,
    pub notes: Vec<String>,
}

/// A tool's name in a list that may also say `Bash(git log:*)`.
fn tool_of(entry: &str) -> &str {
    entry.split('(').next().unwrap_or(entry).trim()
}

/// Whether the entry of an agent's tool list names `tool`. `mcp__server`
/// names every tool of that server.
fn names(entry: &str, tool: &str) -> bool {
    let entry = tool_of(entry);
    entry == tool
        || (entry.starts_with("mcp__")
            && tool
                .strip_prefix(entry)
                .is_some_and(|rest| rest.starts_with("__")))
}

/// Whether a session with this parent and this agent definition has `tool`.
fn keeps(tool: &str, child: Option<&ChildSpec>, def: Option<&AgentDef>) -> bool {
    if child.is_some_and(|child| !child.parent_tools.iter().any(|have| have == tool)) {
        return false;
    }
    let Some(def) = def else {
        return true;
    };
    if def.disallowed_tools.iter().any(|entry| names(entry, tool)) {
        return false;
    }
    match &def.tools {
        Some(tools) => tools.iter().any(|entry| names(entry, tool)),
        None => true,
    }
}

/// Every tool the session has. A subagent, and a session that runs as an
/// agent, get the ones their definition and their parent leave them.
pub fn tools(parts: ToolParts<'_>) -> Built {
    let mut notes = Vec::new();
    let mut all = ToolRegistry::new();
    keel_tools::register_all(&mut all);
    for name in keel_tools::register_extra(&mut all, &parts.config.tools.extra) {
        notes.push(format!(
            "tools.extra names {name}, a tool keel does not have"
        ));
    }
    all.register(Arc::new(RecallTool::new(parts.store)));
    let handle = keel_exec::register_all(
        &mut all,
        ExecOptions {
            spill_dir: Some(parts.spill_dir),
            sandbox: parts.sandbox,
            ..ExecOptions::default()
        },
    );
    all.register(Arc::new(TodoWriteTool::new()));
    keel_ext::register(&mut all, parts.catalog);
    if let Some(clients) = parts.mcp {
        let inline = parts.config.tools.inline_tokens;
        notes.extend(keel_mcp::toolbox::register(&mut all, clients, inline));
    }

    let mut registry = if parts.child.is_none() && parts.def.is_none() {
        all
    } else {
        // A registry also finds tools through its sources, so one that is
        // narrowed is built anew: the sources come along only with the tool
        // that calls through them.
        let mut kept = ToolRegistry::new();
        for name in all.names() {
            if keeps(name, parts.child, parts.def)
                && let Some(tool) = all.get(name)
            {
                kept.register(tool);
            }
        }
        if kept.get(CALL_TOOL).is_some() {
            for source in all.sources() {
                kept.add_source(source.clone());
            }
        }
        kept
    };
    if keeps(TASK_TOOL, parts.child, parts.def) {
        let mut deps = parts.task;
        deps.parent_tools = registry.names().into_iter().map(str::to_string).collect();
        deps.parent_tools.push(TASK_TOOL.to_string());
        keel_swarm::register(&mut registry, deps);
    }
    Built {
        registry,
        shells: handle.shells,
        notes,
    }
}

/// A session's hooks, and what `/hooks` shows of them.
pub struct Hooks {
    pub runner: Arc<dyn HookRunner>,
    /// One line for each hook: its moment, its matcher, its command.
    pub lines: Vec<String>,
    pub notes: Vec<String>,
}

fn lines(table: &HooksConfig) -> Vec<String> {
    let mut out = Vec::new();
    for (event, groups) in table {
        for group in groups {
            let matcher = group.matcher.as_deref().filter(|m| !m.is_empty());
            for hook in &group.hooks {
                out.push(format!(
                    "{event}  {}  {}",
                    matcher.unwrap_or("*"),
                    hook.command
                ));
            }
        }
    }
    out
}

/// Read a hook's `if` as the permission rules would read it for this call.
fn if_check(tools: Arc<ToolRegistry>, bases: Bases) -> IfCheck {
    Arc::new(move |rule: &str, call: &HookCall| {
        let field = |name: &str| call.fields.get(name);
        let name = field("tool_name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let null = Value::Null;
        let input = field("tool_input").unwrap_or(&null);
        // A tool keel does not know changes nothing it can name.
        let (access, paths, contained) = match tools.get(name) {
            Some(tool) => (
                tool.access(input),
                tool.paths(input, &bases.cwd),
                tool.contained(input),
            ),
            None => (AccessKind::Read, Vec::new(), false),
        };
        let judged = PolicyCall {
            tool: name,
            input,
            access,
            paths: &paths,
            cwd: &bases.cwd,
            mode: call.mode,
            contained,
        };
        match keel_policy::fit(rule, &judged, &bases) {
            Ok(Fit::No) => IfFit::No,
            Ok(Fit::Part) => IfFit::Part,
            Ok(Fit::Whole) => IfFit::Whole,
            Err(_) => IfFit::Unknown,
        }
    })
}

/// The hooks of keel's config and of the settings files the rules come from.
/// A matcher that cannot be read is an error: the hook may be a guard.
pub fn hooks(
    config: &KeelConfig,
    flags: &Flags,
    place: &Place<'_>,
    tools: Arc<ToolRegistry>,
) -> Result<Hooks, String> {
    let none = |notes: Vec<String>| Hooks {
        runner: Arc::new(NoHooks),
        lines: Vec::new(),
        notes,
    };
    if flags.no_hooks {
        return Ok(none(Vec::new()));
    }
    let sources = place.sources(config, flags);
    if let Some(file) = keel_policy::hooks_disabled(&sources) {
        let note = format!("{} sets `disableAllHooks`: no hook runs", file.display());
        return Ok(none(vec![note]));
    }
    let mut table = config.hooks.clone();
    let (more, mut notes) = keel_policy::load_hooks(&sources);
    merge_hooks(&mut table, more);
    if table.is_empty() {
        return Ok(none(notes));
    }
    let root = keel_policy::project_root(place.project, place.home)
        .unwrap_or_else(|| place.project.to_path_buf());
    let bases = Bases {
        home: place.home.to_path_buf(),
        root,
        cwd: place.cwd.to_path_buf(),
    };
    let env = HookEnv {
        project_dir: place.project.to_path_buf(),
        scrub_env_prefixes: ExecOptions::default().scrub_env_prefixes,
        fits: Some(if_check(tools, bases)),
        ..HookEnv::default()
    };
    let hooks = CommandHooks::new(&table, env).map_err(|e| format!("the hooks: {e}"))?;
    notes.extend(hooks.warnings().iter().cloned());
    Ok(Hooks {
        lines: lines(&table),
        runner: Arc::new(hooks),
        notes,
    })
}

/// End what a session that will not start had begun.
pub async fn stop(shells: &Shells, mcp: Option<&Arc<McpClients>>) {
    shells.kill_all().await;
    if let Some(clients) = mcp {
        clients.shutdown().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn def(tools: Option<&[&str]>, disallowed: &[&str]) -> AgentDef {
        AgentDef {
            name: "reader".to_string(),
            description: String::new(),
            prompt: String::new(),
            tools: tools.map(|list| list.iter().map(|t| t.to_string()).collect()),
            disallowed_tools: disallowed.iter().map(|t| t.to_string()).collect(),
            model: None,
            max_turns: None,
        }
    }

    #[test]
    fn an_agent_keeps_the_tools_its_definition_names() {
        let reader = def(Some(&["Read", "Bash(git log:*)", "mcp__files"]), &[]);
        for (tool, kept) in [
            ("Read", true),
            ("Bash", true),
            ("mcp__files__list", true),
            ("mcp__filesystem__list", false),
            ("Write", false),
            ("Task", false),
        ] {
            assert_eq!(keeps(tool, None, Some(&reader)), kept, "{tool}");
        }
    }

    #[test]
    fn what_a_definition_forbids_is_out_whatever_it_lists() {
        let careful = def(Some(&["Read", "Write"]), &["Write", "mcp__files"]);
        assert!(keeps("Read", None, Some(&careful)));
        assert!(!keeps("Write", None, Some(&careful)));
        let open = def(None, &["mcp__files"]);
        assert!(keeps("Bash", None, Some(&open)));
        assert!(!keeps("mcp__files__list", None, Some(&open)));
    }

    #[test]
    fn local_models_run_one_subagent_at_a_time() {
        let mut config = KeelConfig::default();
        config.subagents.max_parallel = 0;
        assert_eq!(subagents(&config, true).max_parallel, 1);
        assert_eq!(subagents(&config, false).max_parallel, 4);
        config.subagents.max_parallel = 2;
        assert_eq!(subagents(&config, true).max_parallel, 2);
    }
}
