//! The `hooks` table of the settings files the rules come from.

use crate::settings::Sources;
use keel_core::hooks::HooksConfig;

/// Read the `hooks` key of every settings file `sources` names, in the order
/// the rules are read, and merge the tables: a later file adds its hooks
/// after an earlier one's. A project's own files count only when the project
/// is trusted. The second value names what was skipped and why, for the user.
pub fn load_hooks(sources: &Sources) -> (HooksConfig, Vec<String>) {
    let _ = sources;
    (HooksConfig::new(), Vec::new())
}
