//! The skills as the prompt names them.

use keel_core::ext::{Catalog, SkillInfo};
use keel_core::util::estimate_tokens;

const HEADER: &str = "Skills (load one with Skill):";
/// A description cut shorter than this says too little to be worth its room.
const MIN_CUT: usize = 24;

/// The lines that tell the model which skills it may load, cut to about
/// `max_tokens`. `None` when the catalog has no skill for the model.
pub fn listing(catalog: &dyn Catalog, max_tokens: u32) -> Option<String> {
    let skills: Vec<&SkillInfo> = catalog
        .skills()
        .iter()
        .filter(|s| s.model_may_use)
        .collect();
    let longest = skills.iter().map(|s| s.description.chars().count()).max()?;
    let fits = |text: &String| estimate_tokens(text) <= u64::from(max_tokens);

    let full = described(&skills, longest);
    if fits(&full) {
        return Some(full);
    }
    if longest > MIN_CUT && fits(&described(&skills, MIN_CUT)) {
        // The longest cut that still fits.
        let (mut low, mut high) = (MIN_CUT, longest);
        while high - low > 1 {
            let mid = low.midpoint(high);
            if fits(&described(&skills, mid)) {
                low = mid;
            } else {
                high = mid;
            }
        }
        return Some(described(&skills, low));
    }
    names(&skills, fits)
}

fn described(skills: &[&SkillInfo], cut: usize) -> String {
    let mut out = HEADER.to_string();
    for skill in skills {
        out.push('\n');
        out.push_str(&line(skill, cut));
    }
    out
}

/// `name: description`, the description held to `cut` characters.
pub(super) fn line(skill: &SkillInfo, cut: usize) -> String {
    if skill.description.is_empty() {
        return skill.name.clone();
    }
    if skill.description.chars().count() <= cut {
        return format!("{}: {}", skill.name, skill.description);
    }
    let kept: String = skill
        .description
        .chars()
        .take(cut.saturating_sub(1))
        .collect();
    format!("{}: {}…", skill.name, kept.trim_end())
}

/// As many names as fit, then how many are left and how to find them.
fn names(skills: &[&SkillInfo], fits: impl Fn(&String) -> bool) -> Option<String> {
    let mut out = HEADER.to_string();
    // The longest text that fitted: where its names end, and how many.
    let mut best = None;
    for shown in 0..=skills.len() {
        if shown > 0 {
            out.push('\n');
            out.push_str(&skills[shown - 1].name);
        }
        let end = out.len();
        if !fits(&out) {
            break;
        }
        out.push_str(&left_over(skills.len() - shown));
        if fits(&out) {
            best = Some((end, shown));
        }
        out.truncate(end);
    }
    let (end, shown) = best?;
    out.truncate(end);
    out.push_str(&left_over(skills.len() - shown));
    Some(out)
}

fn left_over(left: usize) -> String {
    if left == 0 {
        return String::new();
    }
    format!("\n{left} more: find them with Skill's query.")
}
