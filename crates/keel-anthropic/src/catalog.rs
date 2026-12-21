//! What keel knows about Claude models before asking the API.
//!
//! Prices and limits from Anthropic's public docs on 2026-12-21. Where a
//! number is wrong for a model, `list_models` corrects the limits at run time.

use keel_core::{ModelInfo, Pricing};

/// The registry name the catalog's entries carry until a provider renames them.
pub(crate) const DEFAULT_NAME: &str = "anthropic";

struct Entry {
    id: &'static str,
    display_name: &'static str,
    context_window: u64,
    max_output_tokens: u32,
    pricing: Pricing,
}

const M: i64 = 1_000_000;

const ENTRIES: &[Entry] = &[
    Entry {
        id: "claude-opus-5-6",
        display_name: "Claude Opus 5.6",
        context_window: 1_000_000,
        max_output_tokens: 128_000,
        pricing: Pricing::per_mtok(4 * M, 20 * M, 200_000),
    },
    Entry {
        id: "claude-opus-5-5",
        display_name: "Claude Opus 5.5",
        context_window: 1_000_000,
        max_output_tokens: 128_000,
        pricing: Pricing::per_mtok(4 * M, 20 * M, 200_000),
    },
    Entry {
        id: "claude-sonnet-5-6",
        display_name: "Claude Sonnet 5.6",
        context_window: 1_000_000,
        max_output_tokens: 64_000,
        pricing: Pricing::per_mtok(2 * M, 10 * M, 100_000),
    },
    Entry {
        id: "claude-sonnet-5-5",
        display_name: "Claude Sonnet 5.5",
        context_window: 1_000_000,
        max_output_tokens: 64_000,
        pricing: Pricing::per_mtok(2 * M, 10 * M, 100_000),
    },
    Entry {
        id: "claude-haiku-5-5",
        display_name: "Claude Haiku 5.5",
        context_window: 200_000,
        max_output_tokens: 64_000,
        pricing: Pricing::per_mtok(100_000, 500_000, 10_000),
    },
    Entry {
        id: "claude-fable-5-2",
        display_name: "Claude Fable 5.2",
        context_window: 1_000_000,
        max_output_tokens: 128_000,
        pricing: Pricing::per_mtok(8 * M, 40 * M, 200_000),
    },
    Entry {
        id: "claude-fable-5-1",
        display_name: "Claude Fable 5.1",
        context_window: 1_000_000,
        max_output_tokens: 128_000,
        pricing: Pricing::per_mtok(8 * M, 40 * M, 200_000),
    },
];

fn entry_info(e: &Entry, provider: &str) -> ModelInfo {
    ModelInfo {
        id: e.id.to_string(),
        provider: provider.to_string(),
        display_name: e.display_name.to_string(),
        context_window: e.context_window,
        max_output_tokens: e.max_output_tokens,
        supports_tools: true,
        supports_images: true,
        supports_thinking: true,
        supports_effort: true,
        supports_caching: true,
        pricing: Some(e.pricing),
    }
}

/// The static catalog of current Claude models, under the provider name
/// `anthropic`. Claude Opus 5.6 defaults to `medium` effort on the API side.
pub fn catalog() -> Vec<ModelInfo> {
    ENTRIES
        .iter()
        .map(|e| entry_info(e, DEFAULT_NAME))
        .collect()
}

/// The catalog entry for `id`, or Claude-wide defaults for any other
/// `claude-*` id; `None` for ids that are not Claude's.
pub(crate) fn lookup(provider: &str, id: &str) -> Option<ModelInfo> {
    if let Some(e) = ENTRIES.iter().find(|e| e.id == id) {
        return Some(entry_info(e, provider));
    }
    if id.starts_with("claude-") {
        let mut info = ModelInfo::unknown(provider, id);
        info.supports_tools = true;
        info.supports_images = true;
        info.supports_thinking = true;
        info.supports_effort = true;
        info.supports_caching = true;
        info.context_window = 200_000;
        info.max_output_tokens = 64_000;
        return Some(info);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use keel_core::Usd;

    #[test]
    fn prices_and_defaults() {
        let opus = lookup("anthropic", "claude-opus-5-5").unwrap();
        let p = opus.pricing.unwrap();
        assert_eq!(p.input, Usd::from_dollars(4));
        assert_eq!(p.cache_read, Usd::from_cents(20));
        assert_eq!(p.cache_write, Usd::from_micros(5_000_000));
        let haiku = lookup("anthropic", "claude-haiku-5-5").unwrap();
        assert_eq!(haiku.pricing.unwrap().cache_read, Usd::from_cents(1));
        let other = lookup("work", "claude-future-9").unwrap();
        assert_eq!(other.provider, "work");
        assert_eq!(other.context_window, 200_000);
        assert_eq!(other.max_output_tokens, 64_000);
        assert!(other.supports_effort && other.supports_caching);
        assert!(other.pricing.is_none());
        assert!(lookup("anthropic", "gpt-9").is_none());
        assert_eq!(catalog().len(), 7);
    }
}
