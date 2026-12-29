//! Contents and names that look like something else: the words keel and
//! git say to each other, keel's own draft files, git's own file names.
//! They are only bytes and only names.
mod common;

use common::{Lab, contents, names, take};
use keel_core::checkpoint::Checkpointer;
use std::fs;
use std::os::unix::fs::symlink;

/// What a file holds may look like the words keel and git say to each other.
#[tokio::test]
async fn bytes_that_look_like_the_talk_with_git_come_back_as_they_were() {
    let lab = Lab::new();
    let chunk = 256 * 1024;
    let odd: Vec<(&str, Vec<u8>)> = vec![
        ("empty", Vec::new()),
        ("stream", b"blob\nmark :1\ndata 3\nabc\ndone\n".to_vec()),
        (
            "header",
            b"0123456789abcdef0123456789abcdef01234567 blob 2\nhi\n".to_vec(),
        ),
        ("missing", b"aa missing\n".to_vec()),
        ("nuls", vec![0u8; 4097]),
        ("no-end", b"no line end".to_vec()),
        ("just-under", vec![b'u'; chunk - 1]),
        ("just", vec![b'j'; chunk]),
        ("just-over", vec![b'o'; chunk + 1]),
        ("three", vec![b't'; 3 * chunk + 17]),
        ("crlf", b"a\r\nb\r\n".to_vec()),
    ];
    for (name, bytes) in &odd {
        lab.write(name, bytes);
    }
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    let before = contents(&lab.root());
    for (name, _) in &odd {
        lab.write(name, "changed by the turn");
    }
    let report = cp.restore(&one).await.unwrap();
    assert_eq!(report.restored.len(), odd.len(), "{report:?}");
    assert!(report.skipped.is_empty(), "{report:?}");
    assert_eq!(contents(&lab.root()), before);
    for (name, bytes) in &odd {
        assert_eq!(&fs::read(lab.root().join(name)).unwrap(), bytes, "{name}");
    }
    // And the turn's state comes back by the undo.
    let back = cp.restore(&report.undo.unwrap()).await.unwrap();
    assert_eq!(back.restored.len(), odd.len(), "{back:?}");
    for (name, _) in &odd {
        assert_eq!(lab.read(name), "changed by the turn");
    }
}

#[tokio::test]
async fn names_that_could_be_taken_for_something_else_are_only_names() {
    let lab = Lab::new();
    let long = "n".repeat(255);
    let names = [
        " leading",
        "trailing ",
        "back\\slash",
        ":colon",
        "#hash",
        "!bang",
        "a\rb",
        ".keel-0123456789abcdef0123456789abcdef",
        "--export-marks=x",
        "dir with space/ in/x",
        "marks",
        "index",
        "HEAD",
        long.as_str(),
    ];
    for name in names {
        lab.write(name, name);
    }
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    let before = contents(&lab.root());
    for name in &names[..7] {
        lab.write(name, "changed");
    }
    for name in &names[7..] {
        lab.remove(name);
    }
    lab.write("made by the turn", "x");
    let report = cp.restore(&one).await.unwrap();
    assert!(report.skipped.is_empty(), "{report:?}");
    assert_eq!(report.removed.len(), 1, "{report:?}");
    assert_eq!(contents(&lab.root()), before);
}

/// The turn put a link where a file was; the file comes back in the link's
/// place, and what the link named is not written.
#[tokio::test]
async fn a_link_in_a_files_place_is_replaced_not_followed() {
    let lab = Lab::new();
    let outside = lab.root().with_file_name("outside.txt");
    fs::write(&outside, "the user's own").unwrap();
    lab.write("notes.txt", "before");
    lab.write("deep/er/notes.txt", "before");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    for name in ["notes.txt", "deep/er/notes.txt"] {
        lab.remove(name);
        symlink(&outside, lab.root().join(name)).unwrap();
    }
    let report = cp.restore(&one).await.unwrap();
    assert_eq!(fs::read_to_string(&outside).unwrap(), "the user's own");
    for name in ["notes.txt", "deep/er/notes.txt"] {
        let meta = lab.root().join(name).symlink_metadata().unwrap();
        assert!(meta.is_file(), "{name}: {report:?}");
        assert_eq!(lab.read(name), "before");
    }
    // The undo puts the links back, and still writes nothing through them.
    cp.restore(&report.undo.unwrap()).await.unwrap();
    assert!(lab.root().join("notes.txt").is_symlink());
    assert_eq!(fs::read_to_string(&outside).unwrap(), "the user's own");
}

/// A checkpoint of nothing, then files, then back: the folder is empty again.
#[tokio::test]
async fn a_rewind_to_an_empty_folder_empties_it_and_the_undo_fills_it() {
    let lab = Lab::new();
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    lab.write("a/b/c.txt", "c");
    lab.write("d.txt", "d");
    let report = cp.restore(&one).await.unwrap();
    assert_eq!(report.removed.len(), 2, "{report:?}");
    assert!(contents(&lab.root()).is_empty());
    cp.restore(&report.undo.unwrap()).await.unwrap();
    assert_eq!(lab.read("a/b/c.txt"), "c");
    assert_eq!(lab.read("d.txt"), "d");
}

/// One name in its two forms, on a volume that takes them for one: the file is
/// there once, with the checkpoint's text, and the undo brings the other back.
#[tokio::test]
async fn a_name_whose_form_changed_is_one_file() {
    let (composed, parted) = ("caf\u{e9}", "cafe\u{301}");
    for [then, now] in [[composed, parted], [parted, composed]] {
        let lab = Lab::new();
        lab.write(&format!("{then}/{then}.txt"), "before");
        if !lab.has(now) {
            return; // Two names here.
        }
        let cp = lab.checkpoints();
        let one = take(&cp, "one").await;
        lab.remove(&format!("{then}/{then}.txt"));
        fs::remove_dir(lab.root().join(then)).unwrap();
        lab.write(&format!("{now}/{now}.txt"), "after");
        let report = cp.restore(&one).await.unwrap();
        assert_eq!(names(&lab.root()).len(), 1, "{report:?}");
        assert_eq!(
            names(&lab.root().join(then)),
            [format!("{then}.txt")],
            "{report:?}"
        );
        assert_eq!(lab.read(&format!("{then}/{then}.txt")), "before");
        assert!(report.skipped.is_empty(), "{report:?}");
        let undone = cp.restore(&report.undo.unwrap()).await.unwrap();
        assert_eq!(
            names(&lab.root().join(now)),
            [format!("{now}.txt")],
            "{undone:?}"
        );
        assert_eq!(lab.read(&format!("{now}/{now}.txt")), "after");
    }
}

/// Names are kept and told as the disk has them.
#[tokio::test]
async fn names_are_stored_as_the_disk_has_them() {
    let lab = Lab::new();
    let all = ["caf\u{e9}", "e\u{301}", "\u{212b}"];
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    for name in all {
        lab.write(name, "x");
    }
    let report = cp.restore(&one).await.unwrap();
    let mut removed: Vec<_> = report.removed.iter().map(|p| p.to_str().unwrap()).collect();
    removed.sort_unstable();
    let mut all = all.to_vec();
    all.sort_unstable();
    assert_eq!(removed, all);
}
