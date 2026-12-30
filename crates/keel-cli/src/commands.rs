//! The commands that list or change what is kept, with no prompt shown:
//! `keel sessions`, `keel models`, `keel agents` and `keel rewind`.
//!
//! What they write is plain lines for a person or a script. Every word that
//! came from a file, a model or a session goes through `clean` first.

use crate::deny::DenyAll;
use crate::factory::Factory;
use crate::{rewind, show};
use anyhow::{anyhow, bail};
use keel_core::checkpoint::Checkpointer;
use keel_core::event::{Event, EventKind};
use keel_core::host::{HostFactory, OpenFrom, OpenRequest};
use keel_core::ids::CheckpointId;
use keel_core::provider::{ModelInfo, Provider};
use keel_core::store::{SessionMeta, SessionStore, StoreError};
use keel_tui::theme::clean;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// How many sessions a search shows.
const SEARCH_ROOM: usize = 20;

/// Write lines to standard output. A reader that went away ends it quietly.
fn say(lines: impl IntoIterator<Item = String>) {
    let mut out = std::io::stdout().lock();
    for line in lines {
        if writeln!(out, "{line}").is_err() {
            return;
        }
    }
}

/// Tell the person something beside the output.
fn tell(words: &str) {
    let _ = writeln!(std::io::stderr().lock(), "keel: {}", clean(words));
}

/// One session on a line: its short id, its age, its model, where it ran
/// and its title.
fn session_row(meta: &SessionMeta, now: jiff::Timestamp) -> String {
    format!(
        "{}  {:>4}  {}  {}  {}",
        meta.id.short(),
        rewind::age(now, meta.created_at),
        show::one_line(&meta.model),
        clean(&meta.cwd.display().to_string()),
        show::one_line(meta.title.as_deref().unwrap_or(""))
    )
    .trim_end()
    .to_string()
}

/// `keel sessions`: the sessions the user started, newest first. With words,
/// the sessions that say them.
pub async fn sessions(factory: &Arc<Factory>, query: &[String]) -> anyhow::Result<()> {
    if !query.is_empty() {
        return search(factory, &query.join(" ")).await;
    }
    let metas = factory.list(None).await?;
    if metas.is_empty() {
        say(["no sessions yet".to_string()]);
        return Ok(());
    }
    let now = jiff::Timestamp::now();
    say(metas.iter().map(|meta| session_row(meta, now)));
    Ok(())
}

async fn search(factory: &Arc<Factory>, query: &str) -> anyhow::Result<()> {
    let hits = match factory.store().search(query, SEARCH_ROOM).await {
        Ok(hits) => hits,
        Err(StoreError::Unsupported(_)) => bail!("these sessions cannot be searched"),
        Err(e) => return Err(e.into()),
    };
    if hits.is_empty() {
        say([format!("no session says {query:?}")]);
        return Ok(());
    }
    say(hits.iter().map(|hit| {
        format!(
            "{}  {}  {}",
            hit.id.short(),
            show::one_line(hit.title.as_deref().unwrap_or("(no title)")),
            show::one_line(&hit.snippet)
        )
    }));
    Ok(())
}

fn price(info: &ModelInfo) -> String {
    match info.pricing {
        Some(p) if p == keel_core::Pricing::FREE => "free".to_string(),
        Some(p) => format!("{} in / {} out per MTok", p.input, p.output),
        None => "price unknown".to_string(),
    }
}

/// `keel models`: the models keel knows, then those each local server has,
/// then the short names.
pub async fn models(factory: &Arc<Factory>, cwd: &Path) -> anyhow::Result<()> {
    let (_, providers) = factory.settings(cwd)?;
    let mut lines = Vec::new();
    for info in keel_anthropic::catalog() {
        lines.push(format!(
            "anthropic/{}  {} window  {} out  {}",
            info.id,
            keel_tui::fmt_tokens(info.context_window),
            keel_tui::fmt_tokens(u64::from(info.max_output_tokens)),
            price(&info)
        ));
    }
    for (name, ollama) in &providers.ollamas {
        match ollama.list_models().await {
            Ok(models) if models.is_empty() => lines.push(format!("{name}: no models pulled")),
            Ok(models) => {
                for info in models {
                    lines.push(format!(
                        "{name}/{}  {}",
                        show::one_line(&info.id),
                        price(&info)
                    ));
                }
            }
            Err(e) => lines.push(format!(
                "{name}: not reachable ({})",
                show::one_line(&e.to_string())
            )),
        }
    }
    let aliases = providers.registry.aliases();
    if !aliases.is_empty() {
        lines.push(String::new());
        for (alias, target) in aliases {
            lines.push(format!("{alias} = {target}"));
        }
    }
    say(lines);
    Ok(())
}

/// `keel agents`: who a session started in `cwd` can hand a task to.
pub fn agents(factory: &Arc<Factory>, cwd: &Path) -> anyhow::Result<()> {
    let (catalog, notes) = factory.catalog(cwd)?;
    for note in &notes {
        tell(note);
    }
    let agents = catalog.agents();
    if agents.is_empty() {
        say(["no agents".to_string()]);
        return Ok(());
    }
    let names: Vec<String> = agents.iter().map(|a| show::one_line(&a.name)).collect();
    let wide = names.iter().map(|n| n.chars().count()).max().unwrap_or(0);
    say(agents.iter().zip(&names).map(|(agent, name)| {
        let mut row = format!("{name:<wide$}  {}", show::one_line(&agent.description));
        if let Some(model) = &agent.model {
            row.push_str(&format!("  (on {})", show::one_line(model)));
        }
        row
    }));
    Ok(())
}

/// What `keel rewind` was asked.
pub struct RewindArgs {
    /// The prompt to go back to before, by its number in the list.
    pub number: Option<String>,
    /// The session, by its id or a unique start or end of it.
    pub session: Option<String>,
    pub keep_files: bool,
    /// The checkpoint a rewind printed, to put the files back to.
    pub undo: Option<String>,
}

/// `keel rewind`: list the prompts a session can go back to, go back to
/// before one, or put the files back as they were before a rewind.
pub async fn rewind(factory: &Arc<Factory>, cwd: &Path, args: RewindArgs) -> anyhow::Result<()> {
    let store = factory.store();
    let meta = match &args.session {
        Some(needle) => store.find(needle).await?,
        None => factory
            .list(Some(cwd))
            .await?
            .into_iter()
            .next()
            .ok_or_else(|| {
                anyhow!(
                    "no session has run in {} yet; --session ID names one from elsewhere",
                    cwd.display()
                )
            })?,
    };
    let short = meta.id.short().to_string();
    if let Some(id) = args.undo {
        return undo(factory, &meta, CheckpointId(id)).await;
    }

    let (_, events) = store.load(&meta.id).await?;
    let targets = rewind::targets(&events);
    let Some(number) = args.number else {
        let mut lines = vec![format!(
            "session {short} in {}",
            clean(&meta.cwd.display().to_string())
        )];
        if targets.is_empty() {
            lines.push("it has nothing to go back to yet".to_string());
        } else {
            let rows = rewind::rows(&targets, jiff::Timestamp::now());
            let wide = rows.iter().map(|(n, _)| n.len()).max().unwrap_or(1);
            lines.extend(rows.iter().map(|(n, words)| format!("{n:>wide$}  {words}")));
            lines.push(
                "keel rewind N goes back to before prompt N, the files too; \
                 --keep-files leaves the files as they are"
                    .to_string(),
            );
        }
        say(lines);
        return Ok(());
    };
    let target = rewind::pick(&targets, &number).map_err(|why| anyhow!(why))?;

    // The session is opened to be written to: its lock is taken, so a keel
    // that still has it open is not written under. Only what the rewind
    // itself says is passed on; a session's opening notes are for its user.
    let listening = Arc::new(AtomicBool::new(false));
    let heard = listening.clone();
    let sink: keel_core::EventSink = Arc::new(move |event: &Event| {
        if let EventKind::Warning { text } = &event.kind
            && heard.load(Ordering::SeqCst)
        {
            tell(text);
        }
    });
    let mut request = OpenRequest::new(meta.cwd.clone(), Arc::new(DenyAll), sink);
    request.from = OpenFrom::Resume(meta.id.clone());
    let host = factory.open(request).await?;
    listening.store(true, Ordering::SeqCst);
    let result = host.rewind(target.seq, !args.keep_files).await;
    listening.store(false, Ordering::SeqCst);
    host.close().await;
    let report = result?;

    let mut lines = vec![format!(
        "session {short} is back to before: {}",
        target.text
    )];
    match rewind::files_line(&report) {
        Some(line) => lines.push(format!("files: {line}")),
        None if args.keep_files => lines.push("files: not touched".to_string()),
        None if target.files => lines.push("files: they were as they were then".to_string()),
        None => {}
    }
    if let Some(undo) = &report.undo {
        lines.push(format!(
            "to put the files back as they were: keel rewind --session {short} --undo {undo}"
        ));
    }
    say(lines);
    Ok(())
}

/// Put the files of a session's folder back to a checkpoint a rewind took
/// just before it changed them. The conversation is not touched.
async fn undo(factory: &Arc<Factory>, meta: &SessionMeta, id: CheckpointId) -> anyhow::Result<()> {
    let project = meta.project_root.as_deref().unwrap_or(&meta.cwd);
    let (config, _) = factory.settings(project)?;
    let checkpoints = keel_checkpoint::GitCheckpoints::new(
        &factory.env().data_dir,
        &meta.cwd,
        &config.checkpoints,
    );
    let report = checkpoints.restore(&id).await?;
    for line in report.told() {
        tell(&line);
    }
    let short = meta.id.short();
    let mut lines = vec![format!(
        "files: {}",
        rewind::files_line(&report).unwrap_or_else(|| "nothing had changed".to_string())
    )];
    if let Some(undo) = &report.undo {
        lines.push(format!(
            "to take this back: keel rewind --session {short} --undo {undo}"
        ));
    }
    say(lines);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_row_prints_nothing_as_it_came() {
        let mut meta = SessionMeta::new("/home/alice/proj", "ollama/qwen3:4b");
        meta.title = Some("fix\x1b[2J the\ntests".to_string());
        let row = session_row(&meta, meta.created_at);
        assert!(row.starts_with(meta.id.short()), "{row}");
        assert!(
            row.ends_with("0s  ollama/qwen3:4b  /home/alice/proj  fix␛[2J the tests"),
            "{row}"
        );
        meta.title = None;
        let row = session_row(&meta, meta.created_at);
        assert!(row.ends_with("/home/alice/proj"), "{row:?}");
    }
}
