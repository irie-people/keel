//! Going back: the prompts a session can be taken back to, and the words for
//! what a rewind did. The prompt loop's `/rewind` and `keel rewind` share it.

use crate::show;
use keel_core::RewindReport;
use keel_core::event::{Event, EventKind, InputOrigin, in_force};
use keel_core::ids::Seq;

/// A prompt the conversation can be taken back to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub seq: Seq,
    pub at: jiff::Timestamp,
    /// What the user said, on one line.
    pub text: String,
    /// The files were copied since, so they can go back too.
    pub files: bool,
}

/// The prompts to go back to, newest first: what the user said themselves,
/// of the events still in force. What was said while a turn ran is part of
/// that turn, and what keel wrote is not the user's.
pub fn targets(events: &[Event]) -> Vec<Target> {
    let mut out: Vec<Target> = in_force(events)
        .into_iter()
        .filter_map(|event| match &event.kind {
            EventKind::UserMessage {
                message,
                origin:
                    InputOrigin::Terminal
                    | InputOrigin::Argument
                    | InputOrigin::Host
                    | InputOrigin::Subagent,
            } => Some(Target {
                seq: event.seq,
                at: event.ts,
                text: show::one_line(&message.text()),
                files: events.iter().any(|e| {
                    matches!(&e.kind,
                            EventKind::CheckpointTaken { before, .. } if *before >= event.seq)
                }),
            }),
            _ => None,
        })
        .collect();
    out.reverse();
    out
}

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

/// The list as a table: a number to name each prompt by, then its age and
/// its words. A prompt whose files cannot go back says so.
pub fn rows(targets: &[Target], now: jiff::Timestamp) -> Vec<(String, String)> {
    targets
        .iter()
        .enumerate()
        .map(|(i, target)| {
            let files = if target.files { "" } else { " (talk only)" };
            (
                (i + 1).to_string(),
                format!("{} ago{files}  {}", age(now, target.at), target.text),
            )
        })
        .collect()
}

/// The prompt a user names by its number in the list, 1 the newest.
pub fn pick<'a>(targets: &'a [Target], number: &str) -> Result<&'a Target, String> {
    if targets.is_empty() {
        return Err("there is nothing to go back to yet".to_string());
    }
    let n: usize = number
        .parse()
        .map_err(|_| format!("{number} is not a number from the list"))?;
    n.checked_sub(1)
        .and_then(|i| targets.get(i))
        .ok_or_else(|| format!("the list goes from 1 to {}", targets.len()))
}

/// What a rewind did to the files, in a few words; `None` when it touched
/// none and left none. What it left is named by [`RewindReport::told`]: a
/// session says those lines itself, an undo without one prints them.
pub fn files_line(report: &RewindReport) -> Option<String> {
    let mut parts = Vec::new();
    if !report.restored.is_empty() {
        parts.push(format!(
            "{} put back",
            show::count(report.restored.len(), "file", "files")
        ));
    }
    if !report.removed.is_empty() {
        parts.push(format!(
            "{} removed",
            show::count(report.removed.len(), "file", "files")
        ));
    }
    let (files, folders) = report.left();
    if !files.is_empty() {
        parts.push(show::count(
            files.len(),
            "file left as it is",
            "files left as they are",
        ));
    }
    if !folders.is_empty() {
        parts.push(show::count(
            folders.len(),
            "folder left as it is",
            "folders left as they are",
        ));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keel_core::Message;
    use keel_core::ids::CheckpointId;

    fn said(seq: Seq, text: &str, origin: InputOrigin) -> Event {
        Event::new(
            seq,
            EventKind::UserMessage {
                message: Message::user(text),
                origin,
            },
        )
    }

    #[test]
    fn the_users_own_prompts_are_listed_newest_first() {
        let events = vec![
            said(1, "first\nthing", InputOrigin::Argument),
            said(2, "said while it ran", InputOrigin::Steer),
            Event::new(
                3,
                EventKind::CheckpointTaken {
                    id: CheckpointId("c1".into()),
                    before: 1,
                },
            ),
            said(4, "second", InputOrigin::Terminal),
            said(5, "keel's own", InputOrigin::Loop),
        ];
        let found = targets(&events);
        let texts: Vec<&str> = found.iter().map(|t| t.text.as_str()).collect();
        assert_eq!(texts, ["second", "first thing"]);
        assert!(!found[0].files, "nothing was copied since the second");
        assert!(found[1].files);
        assert_eq!(pick(&found, "2").map(|t| t.seq), Ok(1));
        assert!(pick(&found, "3").is_err());
        assert!(pick(&found, "0").is_err());
        assert!(pick(&found, "x").is_err());
    }

    #[test]
    fn a_prompt_taken_back_is_not_offered_again() {
        let events = vec![
            said(1, "first", InputOrigin::Terminal),
            said(2, "second", InputOrigin::Terminal),
            Event::new(
                3,
                EventKind::Rewound {
                    to_seq: 2,
                    files: false,
                },
            ),
        ];
        let texts: Vec<String> = targets(&events).into_iter().map(|t| t.text).collect();
        assert_eq!(texts, ["first"]);
    }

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

    #[test]
    fn the_files_line_counts_what_changed() {
        assert_eq!(files_line(&RewindReport::default()), None);
        let report = RewindReport {
            restored: vec!["a".into(), "b".into()],
            removed: vec!["c".into()],
            ..RewindReport::default()
        };
        assert_eq!(
            files_line(&report).as_deref(),
            Some("2 files put back, 1 file removed")
        );
    }

    #[test]
    fn the_files_line_tells_files_that_were_left_from_folders() {
        let report = RewindReport {
            restored: vec!["a".into()],
            skipped: vec!["inner/".into(), "locked.txt".into(), "odd/".into()],
            ..RewindReport::default()
        };
        assert_eq!(
            files_line(&report).as_deref(),
            Some("1 file put back, 1 file left as it is, 2 folders left as they are")
        );
        let only_a_folder = RewindReport {
            skipped: vec!["inner/".into()],
            ..RewindReport::default()
        };
        assert_eq!(
            files_line(&only_a_folder).as_deref(),
            Some("1 folder left as it is")
        );
    }
}
