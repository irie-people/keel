//! Undoing a rewind takes away what the rewind brought back, whatever the copy
//! between them could say of the place.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{Lab, pipe, take};
use keel_checkpoint::GitCheckpoints;
use keel_core::checkpoint::Checkpointer;
use std::fs;
use std::path::PathBuf;

/// A checkpoint of `sub/gone` and `sub/kept`; the first is then removed and
/// `turn` does the rest.
async fn rewound(
    lab: &Lab,
    turn: impl FnOnce(&Lab),
) -> (GitCheckpoints, [keel_core::ids::CheckpointId; 2]) {
    lab.write("sub/gone", "before");
    lab.write("sub/kept", "k");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    lab.remove("sub/gone");
    turn(lab);
    let report = cp.restore(&one).await.unwrap();
    assert_eq!(lab.read("sub/gone"), "before", "{report:?}");
    (cp, [one, report.undo.unwrap()])
}

type Turn = (&'static str, fn(&Lab));
const TURNS: [Turn; 3] = [
    ("ignored", |lab| lab.write(".gitignore", "sub/\n")),
    ("closed", |lab| pipe(&lab.root().join("sub/.gitignore"))),
    ("not listed", |lab| pipe(&lab.root().join(".gitignore"))),
];

#[tokio::test]
async fn a_file_that_a_rewind_brought_back_goes_with_the_undo_and_comes_with_the_redo() {
    for (name, turn) in TURNS {
        let lab = Lab::new();
        let (cp, [_, undo]) = rewound(&lab, turn).await;
        let undone = cp.restore(&undo).await.unwrap();
        assert!(!lab.has("sub/gone"), "{name}: {undone:?}");
        assert_eq!(lab.read("sub/kept"), "k");
        let back = PathBuf::from("sub/gone");
        assert!(undone.removed.contains(&back), "{name}: {undone:?}");
        let redone = cp.restore(&undone.undo.unwrap()).await.unwrap();
        assert_eq!(lab.read("sub/gone"), "before", "{name}: {redone:?}");
    }
}

/// The user's own text in that place is in the copy, so it can come back.
#[tokio::test]
async fn what_was_written_there_since_can_be_had_again() {
    for (name, turn) in TURNS {
        let lab = Lab::new();
        let (cp, [_, undo]) = rewound(&lab, turn).await;
        lab.write("sub/gone", "mine");
        let undone = cp.restore(&undo).await.unwrap();
        assert!(!lab.has("sub/gone"), "{name}: {undone:?}");
        let redone = cp.restore(&undone.undo.unwrap()).await.unwrap();
        assert_eq!(lab.read("sub/gone"), "mine", "{name}: {redone:?}");
    }
}

#[tokio::test]
async fn what_cannot_be_taken_away_is_named() {
    type Put = fn(&Lab);
    let puts: [Put; 2] = [
        |lab| pipe(&lab.root().join("sub/gone")),
        |lab| {
            lab.write("sub/gone/.git/HEAD", "x");
        },
    ];
    for (name, turn) in TURNS {
        for put in puts {
            let lab = Lab::new();
            let (cp, [_, undo]) = rewound(&lab, turn).await;
            lab.remove("sub/gone");
            put(&lab);
            let undone = cp.restore(&undo).await.unwrap();
            assert!(lab.has("sub/gone"));
            let is_named = undone.skipped.iter().any(|p| p.starts_with("sub/gone"));
            assert!(is_named, "{name}: {undone:?}");
        }
    }
}

/// Such a file does not hide behind the folder's note in a comparison either.
#[tokio::test]
async fn a_comparison_with_the_undo_copy_shows_it() {
    let lab = Lab::new();
    let (cp, [_, undo]) = rewound(&lab, TURNS[0].1).await;
    let diff = cp.diff(&undo, None).await.unwrap();
    assert!(diff.contains("sub/gone"), "{diff}");
}

/// Copies of an earlier keel say nothing of free places.
#[tokio::test]
async fn an_ordinary_copy_says_nothing_of_free_places() {
    let lab = Lab::new();
    lab.write("a", "a");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    let git = |args: &[&str]| {
        let dir = format!("--git-dir={}", cp.repo().display());
        common::user_git(cp.repo(), &[&[dir.as_str()], args].concat())
    };
    let note = git(&["log", "--format=%b", &one.0]);
    assert!(
        note.contains("left_out") && !note.contains("free"),
        "{note}"
    );
    fs::write(lab.root().join("a"), "b").unwrap();
    cp.restore(&one).await.unwrap();
    assert_eq!(lab.read("a"), "a");
}

/// Below a file or a link nothing stands, however far up that is. The undo
/// takes away what the rewind put there, and gives that back.
#[tokio::test]
async fn what_stood_in_a_folders_place_comes_back_from_any_height() {
    type Put = fn(&Lab, &str);
    let puts: [Put; 2] = [
        |lab, at| lab.write(at, "the turn's"),
        |lab, at| std::os::unix::fs::symlink("b", lab.root().join(at)).unwrap(),
    ];
    for at in ["a", "a/b", "a/b/c"] {
        for put in puts {
            let lab = Lab::new();
            lab.write("a/b/c/f", "before");
            lab.write("a/b/c/g/h", "before");
            let cp = lab.checkpoints();
            let one = take(&cp, "one").await;
            fs::remove_dir_all(lab.root().join(at)).unwrap();
            // Rules that hide what comes back, though not a file in its place.
            lab.write(".gitignore", format!("/{at}/\n"));
            put(&lab, at);
            let report = cp.restore(&one).await.unwrap();
            assert_eq!(lab.read("a/b/c/g/h"), "before", "{at}: {report:?}");
            lab.write(".gitignore", format!("/{at}/\n"));
            let undone = cp.restore(&report.undo.unwrap()).await.unwrap();
            let now = lab.root().join(at).symlink_metadata().unwrap();
            assert!(!now.is_dir(), "{at}: {undone:?}");
            cp.restore(&undone.undo.unwrap()).await.unwrap();
            assert_eq!(lab.read("a/b/c/f"), "before", "{at}");
        }
    }
}

/// A file that no copy holds stays where it is, so no place below it is free:
/// what the user puts there later is not the rewind's to take away.
#[tokio::test]
async fn below_a_file_that_is_not_held_nothing_is_said_to_be_free() {
    let lab = Lab::new();
    lab.git(&["init", "--quiet"]);
    lab.write("out/keep", "before");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    fs::remove_dir_all(lab.root().join("out")).unwrap();
    fs::create_dir_all(lab.root().join(".git/info")).unwrap();
    lab.write(".git/info/exclude", "out\n");
    lab.write("out", "ignored");
    let report = cp.restore(&one).await.unwrap();
    assert!(report.skipped.contains(&"out/keep".into()), "{report:?}");
    assert_eq!(lab.read("out"), "ignored");
    lab.remove("out");
    lab.write("out/keep", "mine");
    let undone = cp.restore(&report.undo.unwrap()).await.unwrap();
    assert_eq!(lab.read("out/keep"), "mine", "{undone:?}");
}
