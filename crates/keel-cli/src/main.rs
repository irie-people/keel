//! The `keel` binary: the composition root that wires the crates together.
//!
//! `keel [TASK]` runs a session in the terminal: the Anthropic and Ollama
//! providers, the file tools and Bash, the JSONL session store, the context
//! engine and the line-mode console. `keel -p TASK` runs one task and prints
//! the answer. `keel sessions` and `keel models` list what there is. The
//! flags, the config file and the environment are read in [`setup`]; the
//! prompt loop is in [`repl`].
#![forbid(unsafe_code)]

mod commands;
mod output;
mod repl;
mod setup;

use clap::{Parser, Subcommand};
use std::process::ExitCode;

/// A coding agent in your terminal, on the model you choose.
#[derive(Parser, Debug)]
#[command(
    name = "keel",
    version = keel_core::VERSION,
    about = "A coding agent in your terminal, on the model you choose",
    args_conflicts_with_subcommands = true
)]
pub struct Cli {
    /// The first message. Without one keel shows a prompt.
    pub task: Vec<String>,

    /// The model: an alias (opus, sonnet, haiku, fable), provider/model
    /// (ollama/qwen4:35b) or a model id. Default: the config's, else the
    /// local model Ollama has loaded, else its first, else opus.
    #[arg(short, long, env = "KEEL_MODEL", value_name = "SPEC")]
    pub model: Option<String>,

    /// auto (work without stopping, ask only to leave the project or the
    /// sandbox), default, acceptEdits, plan or bypassPermissions. Default: the
    /// config's, else auto.
    #[arg(long = "permission-mode", value_name = "MODE")]
    pub permission_mode: Option<String>,

    /// One more settings file with permission rules, in the form of Claude
    /// Code's settings.json. May be given more than once.
    #[arg(long, value_name = "FILE")]
    pub settings: Vec<std::path::PathBuf>,

    /// Run commands without the sandbox: each one then needs a yes or a rule.
    #[arg(long)]
    pub no_sandbox: bool,

    /// How hard the model thinks: low, medium, high, xhigh or max.
    #[arg(long, value_name = "LEVEL")]
    pub effort: Option<String>,

    /// The most tokens one reply may have.
    #[arg(long, value_name = "N")]
    pub max_tokens: Option<u32>,

    /// Print mode: run the task, write the final answer to stdout and exit.
    /// Without a task the task is read from stdin.
    #[arg(short = 'p', long)]
    pub print: bool,

    /// Resume a session by its id, or by a unique start or end of it.
    #[arg(long, value_name = "ID", conflicts_with = "continue_last")]
    pub resume: Option<String>,

    /// Resume the newest session started in this directory.
    #[arg(short = 'c', long = "continue")]
    pub continue_last: bool,

    /// Show the model's thinking, dimmed, as it streams.
    #[arg(long)]
    pub show_thinking: bool,

    /// Log at debug level (to keel.log in the data directory).
    #[arg(short, long)]
    pub verbose: bool,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// List the sessions kept on this machine, newest first.
    Sessions,
    /// List the models keel knows, with their windows and prices.
    Models,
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
    runtime.block_on(run(cli))
}

async fn run(cli: Cli) -> ExitCode {
    setup::init_logging(cli.verbose);
    match &cli.command {
        Some(Command::Sessions) => return exit_of(commands::sessions().await),
        Some(Command::Models) => return exit_of(commands::models().await),
        None => {}
    }
    let console = keel_tui::Console::new();
    console.install_panic_hook();
    let task = if cli.task.is_empty() {
        None
    } else {
        Some(cli.task.join(" "))
    };
    let prepared = match setup::prepare(&cli, console.clone()).await {
        Ok(p) => p,
        Err(e) => {
            console.restore();
            eprintln!("keel: {e:#}");
            return ExitCode::from(2);
        }
    };
    let code = repl::run(prepared, task).await;
    console.restore();
    code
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
