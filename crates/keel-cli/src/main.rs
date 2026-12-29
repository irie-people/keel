//! The `keel` binary: the composition root that wires the crates together.
//!
//! `keel [TASK]` runs a session at the terminal ([`repl`]); `keel -p TASK`
//! runs one task and prints the answer, as text or as JSON ([`print`],
//! [`output`]). `keel acp` serves an editor and `keel mcp` another agent
//! ([`serve`]); `keel sessions`, `keel models`, `keel agents` and
//! `keel rewind` list or change what is kept ([`commands`]).
//!
//! Every one of them opens its sessions through the one [`factory`], which
//! builds a session from the flags, the config files and the environment:
//! the model ([`providers`]), what it may do ([`access`]), its tools, hooks,
//! MCP servers, skills and checkpoints.
#![forbid(unsafe_code)]

mod access;
mod commands;
mod deny;
mod factory;
mod gate;
#[cfg(test)]
mod lab;
mod lock;
mod logging;
mod mcp_file;
mod output;
mod print;
mod providers;
mod repl;
mod rewind;
mod serve;
mod show;
mod signals;

use crate::factory::{Env, Factory, Flags};
use crate::output::OutputFormat;
use crate::repl::CLOSE_WAIT;
use clap::{Args, Parser, Subcommand};
use keel_core::host::{HostFactory, OpenFrom};
use keel_core::permission::PermissionMode;
use keel_core::provider::Effort;
use keel_core::store::SessionStore;
use keel_tui::Console;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

/// A coding agent in your terminal, on the model you choose.
#[derive(Parser, Debug)]
#[command(
    name = "keel",
    version = keel_core::VERSION,
    about = "A coding agent in your terminal, on the model you choose",
    args_conflicts_with_subcommands = true,
    after_help = "With standard input from a pipe and no -p, each line is one prompt \
                  and the slash commands work, as at the terminal."
)]
pub struct Cli {
    /// The first message. Without one keel shows a prompt.
    pub task: Vec<String>,

    #[command(flatten)]
    pub session: SessionArgs,

    /// Print mode: run the task, write the final answer to stdout and exit.
    ///
    /// Without a task, all of standard input is the task. With one, what is
    /// piped in goes to the model after it, as in:
    /// git diff | keel -p "review this". No one is asked anything: what the
    /// permission mode does not allow is refused. keel's own slash commands
    /// (/compact, /mode and the like) belong to the prompt and are not run
    /// here; a skill or a command of yours is.
    #[arg(short = 'p', long)]
    pub print: bool,

    /// What print mode writes: text, json (one object when it ends) or
    /// stream-json (one line per event as it happens, then the result).
    #[arg(long, value_name = "FORMAT", requires = "print", value_parser = parse_format)]
    pub output_format: Option<OutputFormat>,

    /// Resume a session by its id, or by a unique start or end of it.
    #[arg(long, value_name = "ID", conflicts_with_all = ["continue_last", "fork"])]
    pub resume: Option<String>,

    /// Resume the newest session started in this directory.
    #[arg(short = 'c', long = "continue", conflicts_with = "fork")]
    pub continue_last: bool,

    /// Start from a copy of a session, named as for --resume. The first
    /// stays as it is.
    #[arg(long, value_name = "ID")]
    pub fork: Option<String>,

    #[command(subcommand)]
    pub command: Option<Command>,
}

/// What every way of running sessions takes.
#[derive(Args, Debug, Clone, Default)]
pub struct SessionArgs {
    /// The model: an alias (opus, sonnet, haiku, fable), provider/model
    /// (ollama/qwen4:35b) or a model id. Default: the config's, else the
    /// local model Ollama has loaded, else its first, else opus.
    #[arg(short, long, env = "KEEL_MODEL", value_name = "SPEC")]
    pub model: Option<String>,

    /// auto (work without stopping, ask only to leave the project or the
    /// sandbox), default, acceptEdits, plan or bypassPermissions. Default: the
    /// config's, else auto.
    #[arg(long = "permission-mode", value_name = "MODE", value_parser = parse_mode)]
    pub permission_mode: Option<PermissionMode>,

    /// One more settings file with permission rules and hooks, in the form
    /// of Claude Code's settings.json. May be given more than once.
    #[arg(long, value_name = "FILE")]
    pub settings: Vec<PathBuf>,

    /// A file that names MCP servers to start, in the form of a project's
    /// .mcp.json. May be given more than once.
    #[arg(long = "mcp-config", value_name = "FILE")]
    pub mcp_config: Vec<PathBuf>,

    /// Run the session as one of the agents `keel agents` lists: with its
    /// prompt, its tools and its model.
    #[arg(long, value_name = "NAME")]
    pub agent: Option<String>,

    /// Run commands without the sandbox: each one then needs a yes or a rule.
    #[arg(long)]
    pub no_sandbox: bool,

    /// Run no hooks, whoever set them up.
    #[arg(long)]
    pub no_hooks: bool,

    /// Keep no copies of the files to go back to.
    #[arg(long)]
    pub no_checkpoints: bool,

    /// Start no MCP server, whoever names one.
    #[arg(long)]
    pub no_mcp: bool,

    /// How hard the model thinks: low, medium, high, xhigh or max.
    #[arg(long, value_name = "LEVEL", value_parser = parse_effort)]
    pub effort: Option<Effort>,

    /// The most tokens one reply may have.
    #[arg(long, value_name = "N")]
    pub max_tokens: Option<u32>,

    /// Show the model's thinking, dimmed, as it streams.
    #[arg(long)]
    pub show_thinking: bool,

    /// Log at debug level (to keel.log in the data directory).
    #[arg(short, long)]
    pub verbose: bool,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// List the sessions kept on this machine, newest first; with words,
    /// the sessions that say them.
    Sessions {
        /// Words to look for in what was said.
        query: Vec<String>,
    },
    /// List the models keel knows, with their windows and prices.
    Models,
    /// List the agents a session started here can hand a task to.
    Agents,
    /// Serve an editor over the Agent Client Protocol, on standard input
    /// and output.
    Acp {
        #[command(flatten)]
        session: SessionArgs,
    },
    /// Serve keel's sessions as MCP tools, on standard input and output, so
    /// that another agent can start and follow them.
    Mcp {
        #[command(flatten)]
        session: SessionArgs,
    },
    /// Take a session back to before one of its prompts, the files too.
    /// Without a number, list the prompts it can go back to.
    Rewind {
        /// The prompt to go back to before, by its number in the list.
        number: Option<String>,

        /// The session, by its id or a unique start or end of it. Default:
        /// the newest started in this directory.
        #[arg(long, value_name = "ID")]
        session: Option<String>,

        /// Take back the talk only, and leave the files as they are.
        #[arg(long)]
        keep_files: bool,

        /// Put the files back as they were before a rewind, by the
        /// checkpoint it printed.
        #[arg(long, value_name = "CHECKPOINT", conflicts_with_all = ["number", "keep_files"])]
        undo: Option<String>,
    },
}

fn parse_mode(s: &str) -> Result<PermissionMode, String> {
    PermissionMode::parse(s).ok_or_else(|| {
        format!(
            "unknown permission mode {s:?} (auto, default, acceptEdits, plan, bypassPermissions)"
        )
    })
}

fn parse_effort(s: &str) -> Result<Effort, String> {
    Effort::parse(s).ok_or_else(|| format!("unknown effort {s:?} (low, medium, high, xhigh, max)"))
}

fn parse_format(s: &str) -> Result<OutputFormat, String> {
    OutputFormat::parse(s)
        .ok_or_else(|| format!("unknown output format {s:?} (text, json, stream-json)"))
}

impl SessionArgs {
    fn flags(self) -> Flags {
        Flags {
            model: self.model,
            mode: self.permission_mode,
            effort: self.effort,
            max_tokens: self.max_tokens,
            show_thinking: self.show_thinking,
            settings: self.settings,
            mcp_configs: self.mcp_config,
            no_sandbox: self.no_sandbox,
            no_hooks: self.no_hooks,
            no_checkpoints: self.no_checkpoints,
            no_mcp: self.no_mcp,
            agent: self.agent,
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("keel: cannot start the runtime: {e}");
            return ExitCode::from(2);
        }
    };
    let code = runtime.block_on(run(cli));
    // A read of standard input that will never end must not keep keel here.
    runtime.shutdown_timeout(Duration::from_millis(250));
    code
}

async fn run(cli: Cli) -> ExitCode {
    let Cli {
        task,
        session,
        print,
        output_format,
        resume,
        continue_last,
        fork,
        command,
    } = cli;
    match command {
        None => {
            let from = From {
                resume,
                continue_last,
                fork,
            };
            sessions_at_the_terminal(task, session, print, output_format, from).await
        }
        Some(Command::Acp { session }) => serve(session, Server::Acp).await,
        Some(Command::Mcp { session }) => serve(session, Server::Mcp).await,
        Some(command) => {
            logging::init(false);
            // `keel rewind` opens a session only to take it back: nothing of
            // its user's is to start for that.
            let flags = Flags {
                no_hooks: true,
                no_mcp: true,
                ..Flags::default()
            };
            let (factory, cwd) = match start(flags) {
                Ok(started) => started,
                Err(code) => return code,
            };
            match command {
                Command::Sessions { query } => exit_of(commands::sessions(&factory, &query).await),
                Command::Models => exit_of(commands::models(&factory, &cwd).await),
                Command::Agents => exit_of(commands::agents(&factory, &cwd)),
                Command::Rewind {
                    number,
                    session,
                    keep_files,
                    undo,
                } => {
                    let args = commands::RewindArgs {
                        number,
                        session,
                        keep_files,
                        undo,
                    };
                    let work = async { exit_of(commands::rewind(&factory, &cwd, args).await) };
                    guarded(&factory, true, work).await
                }
                Command::Acp { .. } | Command::Mcp { .. } => ExitCode::from(2),
            }
        }
    }
}

/// The factory every session is opened through, and the folder keel was
/// started in.
fn start(flags: Flags) -> Result<(Arc<Factory>, PathBuf), ExitCode> {
    let cwd = std::env::current_dir().map_err(|e| {
        eprintln!("keel: cannot tell which folder this is: {e}");
        ExitCode::from(2)
    })?;
    let factory = Factory::new(flags, Env::real()).map_err(|e| {
        eprintln!("keel: {e}");
        ExitCode::from(2)
    })?;
    Ok((factory, cwd))
}

/// Which session the user asked for.
struct From {
    resume: Option<String>,
    continue_last: bool,
    fork: Option<String>,
}

impl From {
    /// A new session, a stored one, or a copy of one.
    async fn find(self, factory: &Arc<Factory>, cwd: &Path) -> Result<OpenFrom, String> {
        let store = factory.store();
        if let Some(needle) = self.resume {
            let meta = store.find(&needle).await.map_err(|e| e.to_string())?;
            return Ok(OpenFrom::Resume(meta.id));
        }
        if let Some(needle) = self.fork {
            let meta = store.find(&needle).await.map_err(|e| e.to_string())?;
            return Ok(OpenFrom::Fork {
                of: meta.id,
                before: None,
            });
        }
        if self.continue_last {
            let newest = factory
                .list(Some(cwd))
                .await
                .map_err(|e| e.to_string())?
                .into_iter()
                .next();
            return match newest {
                Some(meta) => Ok(OpenFrom::Resume(meta.id)),
                None => Err(format!("no session has run in {} yet", cwd.display())),
            };
        }
        Ok(OpenFrom::New)
    }
}

/// `keel [TASK]` and `keel -p`: one session, at the prompt or for one task.
async fn sessions_at_the_terminal(
    task: Vec<String>,
    args: SessionArgs,
    print: bool,
    format: Option<OutputFormat>,
    from: From,
) -> ExitCode {
    logging::init(args.verbose);
    let asked_to_show = args.show_thinking;
    let (factory, cwd) = match start(args.flags()) {
        Ok(started) => started,
        Err(code) => return code,
    };
    let from = match from.find(&factory, &cwd).await {
        Ok(from) => from,
        Err(e) => {
            eprintln!("keel: {e}");
            return ExitCode::from(2);
        }
    };
    // A config that cannot be read is told of when the session opens.
    let show_thinking = asked_to_show
        || factory
            .settings(&cwd)
            .is_ok_and(|(config, _)| config.show_thinking.unwrap_or(false));
    let task = (!task.is_empty()).then(|| task.join(" "));

    let console = Console::new();
    console.install_panic_hook();
    let code = if print {
        let start = print::Start {
            cwd,
            from,
            task,
            show_thinking,
            format: format.unwrap_or_default(),
        };
        guarded(&factory, false, print::run(&console, &factory, start)).await
    } else {
        let start = repl::Start {
            cwd,
            from,
            task,
            show_thinking,
        };
        guarded(&factory, false, repl::run(&console, &factory, start)).await
    };
    console.restore();
    code
}

enum Server {
    Acp,
    Mcp,
}

/// `keel acp` and `keel mcp`.
async fn serve(args: SessionArgs, server: Server) -> ExitCode {
    logging::init(args.verbose);
    let (factory, cwd) = match start(args.flags()) {
        Ok(started) => started,
        Err(code) => return code,
    };
    let work = async {
        match server {
            Server::Acp => serve::acp(&factory, cwd).await,
            Server::Mcp => serve::mcp(&factory, cwd).await,
        }
    };
    guarded(&factory, true, work).await
}

/// Run `work`. When keel is told to end meanwhile, the open sessions are
/// closed first: their last hooks run and what they started stops. With
/// `interrupt_too` an interrupt ends keel the same way; the prompt and print
/// mode answer interrupts themselves.
async fn guarded(
    factory: &Arc<Factory>,
    interrupt_too: bool,
    work: impl Future<Output = ExitCode>,
) -> ExitCode {
    tokio::pin!(work);
    let signal = tokio::select! {
        code = &mut work => return code,
        signal = signals::terminated(interrupt_too) => signal,
    };
    // The work is polled on while the sessions close: a turn that is being
    // stopped has to come to its end for its session to be free to close.
    let closing = tokio::time::timeout(CLOSE_WAIT, factory.close_all());
    tokio::pin!(closing);
    let mut working = true;
    loop {
        tokio::select! {
            closed = &mut closing => {
                if closed.is_err() {
                    tracing::warn!("the sessions took too long to close");
                }
                break;
            }
            _ = &mut work, if working => working = false,
        }
    }
    ExitCode::from(128 + signal)
}

fn exit_of(result: anyhow::Result<()>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("keel: {e:#}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn the_command_line_is_well_formed() {
        Cli::command().debug_assert();
    }

    #[test]
    fn a_task_and_its_flags_are_read() {
        let cli = Cli::parse_from([
            "keel",
            "--permission-mode",
            "plan",
            "--effort",
            "xhigh",
            "-p",
            "--output-format",
            "stream-json",
            "fix",
            "the",
            "test",
        ]);
        assert_eq!(cli.task, ["fix", "the", "test"]);
        assert!(cli.print);
        assert_eq!(cli.output_format, Some(OutputFormat::StreamJson));
        assert_eq!(cli.session.permission_mode, Some(PermissionMode::Plan));
        assert_eq!(cli.session.effort, Some(Effort::XHigh));
        assert!(cli.command.is_none());
    }

    #[test]
    fn what_cannot_be_meant_is_refused() {
        let refused = |args: &[&str]| Cli::try_parse_from(args).is_err();
        assert!(refused(&["keel", "--permission-mode", "yolo"]));
        assert!(refused(&["keel", "--effort", "lots"]));
        assert!(refused(&["keel", "-p", "--output-format", "yaml", "x"]));
        assert!(
            refused(&["keel", "--output-format", "json", "x"]),
            "a format is for print mode"
        );
        assert!(refused(&["keel", "--resume", "a", "--fork", "b"]));
        assert!(refused(&["keel", "-c", "--resume", "a"]));
        assert!(refused(&["keel", "rewind", "2", "--undo", "abc"]));
    }

    #[test]
    fn the_servers_and_rewind_take_their_own_flags() {
        let cli = Cli::parse_from(["keel", "acp", "--model", "sonnet", "--no-mcp"]);
        let Some(Command::Acp { session }) = cli.command else {
            panic!("not acp");
        };
        assert_eq!(session.model.as_deref(), Some("sonnet"));
        assert!(session.no_mcp);

        let cli = Cli::parse_from(["keel", "rewind", "2", "--session", "abc", "--keep-files"]);
        let Some(Command::Rewind {
            number,
            session,
            keep_files,
            undo,
        }) = cli.command
        else {
            panic!("not rewind");
        };
        assert_eq!(number.as_deref(), Some("2"));
        assert_eq!(session.as_deref(), Some("abc"));
        assert!(keep_files);
        assert!(undo.is_none());

        let cli = Cli::parse_from(["keel", "sessions", "the", "login", "bug"]);
        let Some(Command::Sessions { query }) = cli.command else {
            panic!("not sessions");
        };
        assert_eq!(query, ["the", "login", "bug"]);
    }
}
