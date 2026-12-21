//! `keel sessions` and `keel models`.

use crate::setup;
use anyhow::Context as _;
use keel_core::provider::{ModelInfo, Provider};
use keel_core::store::SessionStore;
use keel_core::{KeelConfig, util};
use keel_store::FileStore;

/// `3m`, `2h`, `5d`: how long ago `ts` was.
pub fn age(now: jiff::Timestamp, ts: jiff::Timestamp) -> String {
    let secs = now.as_second().saturating_sub(ts.as_second()).max(0);
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3_600 {
        format!("{}m", secs / 60)
    } else if secs < 86_400 {
        format!("{}h", secs / 3_600)
    } else {
        format!("{}d", secs / 86_400)
    }
}

pub async fn sessions() -> anyhow::Result<()> {
    let store = FileStore::open(util::keel_data_dir().join("sessions"))?;
    let metas = store.list().await?;
    if metas.is_empty() {
        println!("no sessions yet");
        return Ok(());
    }
    let now = jiff::Timestamp::now();
    for m in metas {
        let title = m.title.as_deref().unwrap_or("");
        println!(
            "{}  {:>4}  {}  {}  {}",
            m.id.short(),
            age(now, m.created_at),
            m.model,
            m.cwd.display(),
            title
        );
    }
    Ok(())
}

fn price(info: &ModelInfo) -> String {
    match info.pricing {
        Some(p) if p == keel_core::Pricing::FREE => "free".to_string(),
        Some(p) => format!("{} in / {} out per MTok", p.input, p.output),
        None => "price unknown".to_string(),
    }
}

pub async fn models() -> anyhow::Result<()> {
    let cwd = std::env::current_dir().context("the working directory")?;
    let config = KeelConfig::load(&cwd)?;
    let providers = setup::providers(&config)?;
    for info in keel_anthropic::catalog() {
        println!(
            "anthropic/{}  {} window  {} out  {}",
            info.id,
            keel_tui::fmt_tokens(info.context_window),
            keel_tui::fmt_tokens(u64::from(info.max_output_tokens)),
            price(&info)
        );
    }
    for (name, ollama) in &providers.ollamas {
        match ollama.list_models().await {
            Ok(models) if models.is_empty() => println!("{name}: no models pulled"),
            Ok(models) => {
                for info in models {
                    println!("{name}/{}  {}", info.id, price(&info));
                }
            }
            Err(e) => println!("{name}: not reachable ({e})"),
        }
    }
    let aliases = providers.registry.aliases();
    if !aliases.is_empty() {
        println!();
        for (alias, target) in aliases {
            println!("{alias} = {target}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ages_read_well() {
        let now = jiff::Timestamp::from_second(1_000_000).unwrap();
        let at = |secs_ago: i64| jiff::Timestamp::from_second(1_000_000 - secs_ago).unwrap();
        assert_eq!(age(now, at(5)), "5s");
        assert_eq!(age(now, at(300)), "5m");
        assert_eq!(age(now, at(7_200)), "2h");
        assert_eq!(age(now, at(200_000)), "2d");
        assert_eq!(age(now, at(-10)), "0s");
    }
}
