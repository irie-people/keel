//! Finding where each hunk goes in a file, and building the new text.

use super::parse::{Hunk, Line, Tag};

/// How many of a hunk's lines an error repeats.
const SHOWN_LINES: usize = 30;

/// `text` with every hunk applied. Context must match exactly; a hunk goes
/// where its header says, moved as far as the hunk before it was, else in the
/// one place it fits.
pub(super) fn apply(text: &str, hunks: &[Hunk]) -> Result<String, String> {
    let file: Vec<&str> = text.split_inclusive('\n').collect();
    let crlf = is_crlf(text)
        && !hunks
            .iter()
            .flat_map(|h| &h.lines)
            .any(|l| l.text.ends_with("\r\n") || l.text.ends_with('\r'));
    // A patch written with bare line breaks still fits a CRLF file, and what it
    // adds gets the file's own.
    let ending = |line: &Line| match line.text.strip_suffix('\n') {
        Some(body) if crlf => format!("{body}\r\n"),
        _ => line.text.clone(),
    };

    let mut placed: Vec<(usize, usize, Vec<String>)> = Vec::new();
    // How far from its header the last hunk was found.
    let mut drift: i128 = 0;
    for (n, hunk) in hunks.iter().enumerate() {
        let side = |without: Tag| -> Vec<String> {
            hunk.lines
                .iter()
                .filter(|l| l.tag != without)
                .map(&ending)
                .collect()
        };
        let (old, new) = (side(Tag::Add), side(Tag::Remove));
        let free = |at: usize| {
            placed
                .iter()
                .all(|(s, len, _)| !(at < s + len && *s < at + old.len()))
        };
        let fits = |at: usize| {
            at.checked_add(old.len())
                .and_then(|end| file.get(at..end))
                .is_some_and(|there| there == old.as_slice())
                && free(at)
        };
        // With no old lines the header's number is all there is: insert after
        // that line.
        let stated = if old.is_empty() {
            hunk.old_start
        } else {
            hunk.old_start.saturating_sub(1)
        };
        if stated.checked_add(old.len()).is_none() {
            return Err(format!(
                "hunk {} of {}: its header's line number is out of range",
                n + 1,
                hunks.len()
            ));
        }
        let shifted = usize::try_from(stated as i128 + drift)
            .ok()
            .filter(|&at| at != stated && fits(at));
        let at = if let Some(shifted) = shifted {
            // The header's own line fitting too leaves no way to tell which
            // of the two was meant.
            if fits(stated) {
                return Err(ambiguous(n, hunks.len(), hunk, &[stated, shifted]));
            }
            shifted
        } else if fits(stated) {
            stated
        } else {
            let found: Vec<usize> = if old.is_empty() {
                Vec::new()
            } else {
                (0..file.len()).filter(|&at| fits(at)).collect()
            };
            match found.as_slice() {
                [at] => *at,
                [] => return Err(not_found(n, hunks.len(), hunk, &file, &old)),
                many => return Err(ambiguous(n, hunks.len(), hunk, many)),
            }
        };
        drift = at as i128 - stated as i128;
        placed.push((at, old.len(), new));
    }

    placed.sort_by_key(|(at, len, _)| (*at, *len));
    let mut out: Vec<&str> = Vec::with_capacity(file.len());
    let mut done = 0;
    for (at, len, new) in &placed {
        out.extend_from_slice(&file[done..*at]);
        out.extend(new.iter().map(String::as_str));
        done = at + len;
    }
    out.extend_from_slice(&file[done..]);
    if out.iter().rev().skip(1).any(|l| !l.ends_with('\n')) {
        return Err(
            "a line without a line break would be joined to the next one: the \
                    \\ No newline at end of file marker is only for a file's last line"
                .to_string(),
        );
    }
    Ok(out.concat())
}

fn ambiguous(n: usize, total: usize, hunk: &Hunk, places: &[usize]) -> String {
    let lines: Vec<String> = places
        .iter()
        .take(5)
        .map(|at| (at + 1).to_string())
        .collect();
    format!(
        "hunk {} of {total} fits in more than one place (lines {}); add more context. It looks \
         for:\n{}",
        n + 1,
        lines.join(", "),
        shown(hunk)
    )
}

fn is_crlf(text: &str) -> bool {
    text.contains('\n') && text.matches('\n').count() == text.matches("\r\n").count()
}

fn not_found(n: usize, total: usize, hunk: &Hunk, file: &[&str], old: &[String]) -> String {
    let mut message = format!("hunk {} of {total} does not fit", n + 1);
    if old.is_empty() {
        message.push_str(&format!(
            ": it adds after line {}, but the file has {} lines",
            hunk.old_start,
            file.len()
        ));
        return message;
    }
    let bare = |l: &str| l.trim_end_matches(['\r', '\n']).to_string();
    let wanted: Vec<String> = old.iter().map(|l| bare(l)).collect();
    let there: Vec<String> = file.iter().map(|l| bare(l)).collect();
    if there.windows(wanted.len()).any(|w| w == wanted) {
        message.push_str(
            ": the lines are there but their line breaks differ (a last line without one needs \
             \\ No newline at end of file after it)",
        );
    }
    message.push_str(". These lines were not found:\n");
    message.push_str(&shown(hunk));
    message
}

/// The lines a hunk looks for, as the patch has them.
fn shown(hunk: &Hunk) -> String {
    let old: Vec<String> = hunk
        .lines
        .iter()
        .filter(|l| l.tag != Tag::Add)
        .map(|l| {
            let mark = if l.tag == Tag::Remove { '-' } else { ' ' };
            format!("{mark}{}", l.text.trim_end_matches(['\r', '\n']))
        })
        .collect();
    let mut out = old
        .iter()
        .take(SHOWN_LINES)
        .cloned()
        .collect::<Vec<_>>()
        .join("\n");
    if old.len() > SHOWN_LINES {
        out.push_str(&format!("\n… {} more lines", old.len() - SHOWN_LINES));
    }
    out
}
