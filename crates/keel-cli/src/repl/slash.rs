//! Lines that start with a slash: which are keel's own commands, which are
//! the session's, and what each of keel's own does.

use super::{Flow, Repl, promise};
use crate::{rewind, show};
use keel_core::CancellationToken;
use keel_core::context::ContextBudget;
use keel_core::ext::CommandInfo;
use keel_core::permission::PermissionMode;
use keel_mcp::ServerState;
use keel_tui::theme::Role;
use keel_tui::{Watch, fmt_duration_ms, status_line};

/// keel's own commands: the name, what to type after it, what it does.
const OWN: &[(&str, &str, &str)] = &[
    ("help", "", "this list"),
    (
        "status",
        "",
        "the model, the mode, how full its memory is and what it cost",
    ),
    (
        "mode",
        "MODE",
        "auto, default, acceptEdits, plan or bypassPermissions",
    ),
    (
        "permissions",
        "",
        "the rules that allow, ask or refuse, whatever the mode",
    ),
    (
        "compact",
        "[NOTE]",
        "make room: the talk so far becomes a note; NOTE says what to keep",
    ),
    (
        "rewind",
        "[N]",
        "go back to before one of your prompts, the files too",
    ),
    ("skills", "", "the skills and commands this session has"),
    ("agents", "", "the agents it can hand a task to"),
    ("mcp", "", "the MCP servers and how each is doing"),
    (
        "hooks",
        "",
        "your programs that run at moments of the session",
    ),
    ("exit", "", "leave (Ctrl-D, or Ctrl-C twice, does too)"),
];

/// The modes by name, for a line that says them.
const MODES: &str = "auto, default, acceptEdits, plan, bypassPermissions";

/// How many of the session's own commands `/help` shows.
const HELP_ROOM: usize = 12;

/// What a line is.
#[derive(Debug, PartialEq, Eq)]
pub enum Said {
    /// Words for the model.
    Words,
    /// One of the session's commands or skills: a prompt of its own, which
    /// the session fills in from its file.
    Command,
    /// One of keel's own commands, and what came after its name.
    Own(&'static str, String),
    /// A slash and a name that nothing answers to.
    Unknown(String),
}

/// Sort a line. keel's own names come first, then the session's; a slash
/// before a path is words like any other.
pub fn sort(line: &str, commands: &[CommandInfo]) -> Said {
    let Some(rest) = line.trim_start().strip_prefix('/') else {
        return Said::Words;
    };
    let (name, args) = match rest.split_once(char::is_whitespace) {
        Some((name, args)) => (name, args.trim()),
        None => (rest, ""),
    };
    if name.is_empty() {
        return Said::Words;
    }
    let own = match name.to_ascii_lowercase().as_str() {
        "quit" | "q" => Some("exit"),
        "?" => Some("help"),
        other => OWN
            .iter()
            .map(|(name, _, _)| *name)
            .find(|name| *name == other),
    };
    if let Some(own) = own {
        return Said::Own(own, args.to_string());
    }
    if commands.iter().any(|command| command.name == name) {
        return Said::Command;
    }
    if name.contains('/') {
        return Said::Words;
    }
    Said::Unknown(name.to_string())
}

/// `/name HINT`, as it is typed.
fn usage(name: &str, hint: &str) -> String {
    if hint.is_empty() {
        format!("/{name}")
    } else {
        format!("/{name} {hint}")
    }
}

impl Repl<'_> {
    /// Run one of keel's own commands.
    pub(super) async fn own(&mut self, name: &str, rest: &str) -> Flow {
        if name == "exit" {
            return Flow::Leave(self.left_at_prompt());
        }
        show::gap(self.console);
        match name {
            "help" => self.help(),
            "status" => self.status(),
            "mode" => self.mode(rest).await,
            "permissions" => self.permissions(),
            "compact" => self.compact(rest).await,
            "rewind" => self.rewind(rest).await,
            "skills" => self.skills(),
            "agents" => self.agents(),
            "mcp" => self.mcp(),
            "hooks" => self.hooks(),
            _ => {}
        }
        show::gap(self.console);
        Flow::Continue
    }

    /// `/help`: keel's commands, the session's own, and what the keys do.
    fn help(&self) {
        let console = self.console;
        let commands = self.host.commands();
        // One table in two parts, so that both share their columns.
        let mut rows: Vec<(String, String)> = OWN
            .iter()
            .map(|(name, hint, does)| (usage(name, hint), (*does).to_string()))
            .collect();
        rows.extend(commands.iter().take(HELP_ROOM).map(|command| {
            (
                usage(
                    &command.name,
                    command.argument_hint.as_deref().unwrap_or(""),
                ),
                command.description.clone(),
            )
        }));
        let lines = show::table_rows(console, &rows);
        let (own, theirs) = lines.split_at(OWN.len());
        for line in own {
            show::row(console, line);
        }
        if !theirs.is_empty() {
            show::gap(console);
            show::say(console, Role::Quiet, "And this session's own:");
            for line in theirs {
                show::row(console, line);
            }
            if commands.len() > HELP_ROOM {
                show::say(
                    console,
                    Role::Quiet,
                    &format!(
                        "and {} more; /skills lists them all.",
                        commands.len() - HELP_ROOM
                    ),
                );
            }
        }
        show::gap(console);
        show::say(
            console,
            Role::Quiet,
            "While it works, type and press Enter to tell it something; Ctrl-C stops it.",
        );
        show::say(
            console,
            Role::Quiet,
            "A line ending in \\ continues on the next; a paste keeps its lines.",
        );
    }

    /// `/status`: everything there is to know about the session, in rows.
    pub(super) fn status(&self) {
        let console = self.console;
        let status = self.host.status();
        let budget = ContextBudget::new(status.used_tokens, status.window);
        show::say(
            console,
            Role::Quiet,
            &status_line(&status.model, &status.usage, None, &budget, status.cost),
        );
        let mut rows = vec![
            (
                "mode".to_string(),
                format!(
                    "{}: {}",
                    status.mode,
                    promise(status.mode, self.extras.sandboxed)
                ),
            ),
            (
                "session".to_string(),
                format!(
                    "{} · {}",
                    self.host.id().short(),
                    show::count(status.turns as usize, "turn", "turns")
                ),
            ),
            (
                "folder".to_string(),
                self.extras.project.display().to_string(),
            ),
            (
                "sandbox".to_string(),
                if self.extras.sandboxed { "on" } else { "off" }.to_string(),
            ),
            (
                "hooks".to_string(),
                match self.extras.hooks.len() {
                    0 => "none".to_string(),
                    n => format!("{n}; /hooks lists them"),
                },
            ),
            ("mcp".to_string(), self.mcp_summary()),
            ("skills".to_string(), {
                let catalog = &self.extras.catalog;
                format!(
                    "{}, {}, {}",
                    show::count(catalog.skills().len(), "skill", "skills"),
                    show::count(catalog.commands().len(), "command", "commands"),
                    show::count(catalog.agents().len(), "agent", "agents"),
                )
            }),
        ];
        for shell in self.extras.shells.list() {
            rows.push((
                format!("running {}", shell.id),
                format!(
                    "{} · {}",
                    fmt_duration_ms(shell.elapsed.as_millis().try_into().unwrap_or(u64::MAX)),
                    shell.command
                ),
            ));
        }
        show::facts(console, &rows);
    }

    /// The MCP servers in a few words.
    fn mcp_summary(&self) -> String {
        let servers = self
            .extras
            .mcp
            .as_ref()
            .map(|clients| clients.status())
            .unwrap_or_default();
        if servers.is_empty() {
            return "none".to_string();
        }
        let ready = servers
            .iter()
            .filter(|server| server.state == ServerState::Ready)
            .count();
        let failed = servers
            .iter()
            .filter(|server| server.state == ServerState::Failed)
            .count();
        let tools: usize = servers.iter().map(|server| server.tools).sum();
        let mut words = format!(
            "{} ready with {}",
            ready,
            show::count(tools, "tool", "tools")
        );
        if failed > 0 {
            words.push_str(&format!(", {failed} did not start; /mcp says why"));
        }
        words
    }

    /// `/mode [MODE]`: say the mode, or change it.
    pub(super) async fn mode(&mut self, rest: &str) {
        let console = self.console;
        let sandboxed = self.extras.sandboxed;
        if rest.is_empty() {
            let mode = self.host.status().mode;
            show::note(
                console,
                &format!("Mode: {mode}. {}", promise(mode, sandboxed)),
            );
            show::note(console, &format!("/mode MODE changes it: {MODES}."));
            return;
        }
        let Some(mode) = PermissionMode::parse(rest) else {
            show::fail(
                console,
                &format!("There is no mode {rest}. The modes: {MODES}."),
            );
            return;
        };
        match self.host.set_mode(mode).await {
            Ok(()) => show::note(
                console,
                &format!("Mode: {mode}. {}", promise(mode, sandboxed)),
            ),
            Err(e) => show::fail(console, &format!("The mode stays as it was: {e}")),
        }
    }

    /// `/permissions`: the rules in force, the strictest first, and what
    /// decides where no rule speaks.
    pub(super) fn permissions(&self) {
        let console = self.console;
        let written = self.extras.rules.written();
        let always = self.extras.rules.session_rules();
        let kinds = [
            ("deny", &written.deny),
            ("ask", &written.ask),
            ("allow", &written.allow),
            ("always", &always),
        ];
        let rows: Vec<(String, String)> = kinds
            .iter()
            .flat_map(|(kind, rules)| rules.iter().map(|rule| (kind.to_string(), rule.clone())))
            .collect();
        let mode = self.host.status().mode;
        let decides = format!("Mode: {mode}. {}", promise(mode, self.extras.sandboxed));
        if rows.is_empty() {
            show::note(console, "No rules are set, so the mode decides.");
            show::note(console, &decides);
        } else {
            show::facts(console, &rows);
            show::gap(console);
            show::say(
                console,
                Role::Quiet,
                "deny refuses, ask asks and allow lets through, whatever the mode; \
                 always is what you allowed for this session. Where no rule speaks, \
                 the mode decides.",
            );
            show::note(console, &decides);
        }
        show::say(
            console,
            Role::Quiet,
            "Rules are written in keel's config, under permissions, or in a settings \
             file in the form of Claude Code's settings.json.",
        );
    }

    /// `/compact [NOTE]`: make room now. Ctrl-C stops it.
    async fn compact(&mut self, rest: &str) {
        let console = self.console;
        let host = self.host.clone();
        let cancel = CancellationToken::new();
        let instructions = (!rest.is_empty()).then(|| rest.to_string());
        show::note(console, "Making room… (Ctrl-C stops it)");
        let mut watching = self.tty;
        let result = {
            let work = host.compact(instructions, cancel.clone());
            tokio::pin!(work);
            loop {
                tokio::select! {
                    result = &mut work => break result,
                    watch = console.watch_interrupt(), if watching => {
                        watching = false;
                        if watch == Watch::Interrupt {
                            cancel.cancel();
                        }
                    }
                    () = self.interrupts.next() => cancel.cancel(),
                }
            }
        };
        if let Err(e) = result {
            show::fail(console, &format!("Could not make room: {e}"));
        }
    }

    /// `/rewind`: list the prompts to go back to. `/rewind N` goes back to
    /// before the Nth, the files too; `/rewind N talk` leaves the files;
    /// `/rewind undo` puts the files back as they were before the last one.
    async fn rewind(&mut self, rest: &str) {
        let console = self.console;
        let mut words = rest.split_whitespace();
        let first = words.next();
        let second = words.next();
        if first == Some("undo") {
            self.rewind_undo().await;
            return;
        }
        let events = match self.host.history().await {
            Ok(events) => events,
            Err(e) => {
                show::fail(console, &format!("Could not read the talk so far: {e}"));
                return;
            }
        };
        let targets = rewind::targets(&events);
        let Some(number) = first else {
            if targets.is_empty() {
                show::note(console, "There is nothing to go back to yet.");
                return;
            }
            show::table(console, &rewind::rows(&targets, jiff::Timestamp::now()));
            show::gap(console);
            show::say(
                console,
                Role::Quiet,
                "/rewind N goes back to before prompt N, the files too. \
                 /rewind N talk leaves the files as they are.",
            );
            return;
        };
        let files = match second {
            None => true,
            Some("talk") => false,
            Some(other) => {
                show::fail(
                    console,
                    &format!(
                        "{other} is not something /rewind knows; say /rewind N or /rewind N talk."
                    ),
                );
                return;
            }
        };
        let target = match rewind::pick(&targets, number) {
            Ok(target) => target,
            Err(why) => {
                show::fail(console, &format!("Not gone back: {why}."));
                return;
            }
        };
        match self.host.rewind(target.seq, files).await {
            Ok(report) => {
                if let Some(line) = rewind::files_line(&report) {
                    show::note(console, &format!("Files: {line}."));
                }
                show::note(console, &format!("You had said: {}", target.text));
                if report.undo.is_some() {
                    self.undo = report.undo;
                    show::note(
                        console,
                        "/rewind undo puts the files back as they were just now.",
                    );
                }
            }
            Err(e) => show::fail(console, &format!("Not gone back: {e}")),
        }
    }

    /// Put the files back as they were before the last rewind changed them.
    async fn rewind_undo(&mut self) {
        let console = self.console;
        let Some(id) = self.undo.take() else {
            show::note(
                console,
                "No rewind changed the files, so there is nothing to undo.",
            );
            return;
        };
        match self.extras.checkpoints.restore(&id).await {
            Ok(report) => {
                for line in report.told() {
                    show::warn(console, &line);
                }
                let line = rewind::files_line(&report)
                    .unwrap_or_else(|| "nothing had changed".to_string());
                show::good(
                    console,
                    &format!("The files are as they were before the rewind: {line}."),
                );
                show::note(console, "The talk stays where it went back to.");
                self.undo = report.undo;
            }
            Err(e) => {
                show::fail(console, &format!("Could not put the files back: {e}"));
                self.undo = Some(id);
            }
        }
    }

    /// `/skills`: what the model can read up on, and what the user can run.
    fn skills(&self) {
        let console = self.console;
        let catalog = &self.extras.catalog;
        let mut rows: Vec<(String, String)> = Vec::new();
        for skill in catalog.skills() {
            let name = if skill.user_may_run {
                format!("/{}", skill.name)
            } else {
                skill.name.clone()
            };
            let only = if skill.model_may_use {
                ""
            } else {
                " (only when you run it)"
            };
            rows.push((name, format!("{}{only}", skill.description)));
        }
        for command in catalog.commands() {
            rows.push((
                usage(
                    &command.name,
                    command.argument_hint.as_deref().unwrap_or(""),
                ),
                command.description.clone(),
            ));
        }
        if rows.is_empty() {
            show::note(console, "This session has no skills or commands.");
            show::say(
                console,
                Role::Quiet,
                "A skill is a folder with a SKILL.md in it, in .keel/skills; a command \
                 is a .md file in .keel/commands. Both can also live in keel's config folder.",
            );
            return;
        }
        show::table(console, &rows);
        show::gap(console);
        show::say(
            console,
            Role::Quiet,
            "A name with a slash is one you can run; the model reads the others when it needs them.",
        );
    }

    /// `/agents`: who a task can be handed to.
    fn agents(&self) {
        let console = self.console;
        let rows: Vec<(String, String)> = self
            .extras
            .catalog
            .agents()
            .iter()
            .map(|agent| (agent.name.clone(), agent.description.clone()))
            .collect();
        if rows.is_empty() {
            show::note(console, "This session has no agents to hand a task to.");
            return;
        }
        show::table(console, &rows);
    }

    /// `/mcp`: each server and how it is doing.
    fn mcp(&self) {
        let console = self.console;
        let servers = self
            .extras
            .mcp
            .as_ref()
            .map(|clients| clients.status())
            .unwrap_or_default();
        if servers.is_empty() {
            show::note(console, "No MCP servers are set up for this session.");
            show::say(
                console,
                Role::Quiet,
                "They are named in keel's config, under mcp_servers, or in a project's .mcp.json.",
            );
            return;
        }
        let rows: Vec<(String, String)> = servers
            .into_iter()
            .map(|server| {
                let words = match server.state {
                    ServerState::Ready => {
                        format!("ready, {}", show::count(server.tools, "tool", "tools"))
                    }
                    ServerState::Failed => format!(
                        "did not start: {}",
                        server.error.as_deref().unwrap_or("no reason given")
                    ),
                    ServerState::Disabled => "switched off in the config".to_string(),
                };
                (server.name, words)
            })
            .collect();
        show::facts(console, &rows);
    }

    /// `/hooks`: the user's programs and when each runs.
    fn hooks(&self) {
        let console = self.console;
        if self.extras.hooks.is_empty() {
            show::note(console, "No hooks run in this session.");
            return;
        }
        for line in &self.extras.hooks {
            show::say(console, Role::Text, line);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(name: &str) -> CommandInfo {
        CommandInfo {
            name: name.to_string(),
            description: String::new(),
            argument_hint: None,
        }
    }

    #[test]
    fn a_line_is_sorted_by_its_first_word() {
        let commands = [command("review"), command("git:log"), command("help")];
        assert_eq!(sort("fix the test", &commands), Said::Words);
        assert_eq!(sort("/", &commands), Said::Words);
        assert_eq!(sort("/ what is this", &commands), Said::Words);
        assert_eq!(
            sort("/usr/bin/env is missing", &commands),
            Said::Words,
            "a path is not a command"
        );
        assert_eq!(sort("/help", &commands), Said::Own("help", String::new()));
        assert_eq!(sort("  /?", &commands), Said::Own("help", String::new()));
        assert_eq!(sort("/q", &commands), Said::Own("exit", String::new()));
        assert_eq!(sort("/QUIT", &commands), Said::Own("exit", String::new()));
        assert_eq!(
            sort("/mode  plan ", &commands),
            Said::Own("mode", "plan".to_string())
        );
        assert_eq!(
            sort("/compact keep the\nplan", &commands),
            Said::Own("compact", "keep the\nplan".to_string())
        );
        assert_eq!(sort("/review src/main.rs", &commands), Said::Command);
        assert_eq!(sort("/git:log", &commands), Said::Command);
        assert_eq!(
            sort("/Review", &commands),
            Said::Unknown("Review".to_string()),
            "the session's names are matched as they are written"
        );
        assert_eq!(sort("/tmp", &commands), Said::Unknown("tmp".to_string()));
    }

    #[test]
    fn every_own_command_is_sorted_as_its_own() {
        for (name, _, _) in OWN {
            assert_eq!(
                sort(&format!("/{name}"), &[]),
                Said::Own(name, String::new())
            );
        }
    }
}
