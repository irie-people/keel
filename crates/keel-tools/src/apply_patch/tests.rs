use super::*;
use crate::ReadTool;
use keel_core::PathGuard;
use keel_core::testing::test_tool_context;
use proptest::prelude::*;
use similar::TextDiff;
use std::sync::Arc;

/// A folder holding `files`, each already read by the session.
pub(super) async fn folder(files: &[(&str, &str)]) -> (tempfile::TempDir, ToolContext) {
    let dir = tempfile::tempdir().unwrap();
    let ctx = test_tool_context(dir.path());
    for (name, content) in files {
        let path = dir.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, content).unwrap();
        ReadTool
            .call(json!({"file_path": name}), &ctx)
            .await
            .unwrap();
    }
    (dir, ctx)
}

pub(super) async fn apply(ctx: &ToolContext, patch: &str) -> Result<ToolOutput, ToolError> {
    ApplyPatchTool.call(json!({"patch": patch}), ctx).await
}

pub(super) fn text(dir: &tempfile::TempDir, name: &str) -> String {
    std::fs::read_to_string(dir.path().join(name)).unwrap()
}

/// The refusal of a patch.
pub(super) async fn refusal(ctx: &ToolContext, patch: &str) -> String {
    apply(ctx, patch).await.unwrap_err().to_string()
}

const ONE: &str = "--- a/a.txt\n+++ b/a.txt\n@@ -1,3 +1,3 @@\n one\n-two\n+2\n three\n";

#[tokio::test]
async fn changes_one_file_and_reports_the_lines() {
    let (dir, ctx) = folder(&[("a.txt", "one\ntwo\nthree\n")]).await;
    let out = apply(&ctx, ONE).await.unwrap();
    assert_eq!(text(&dir, "a.txt"), "one\n2\nthree\n");
    assert_eq!(
        out.text_content(),
        format!("Edited {} +1 −1", dir.path().join("a.txt").display())
    );
    assert_eq!(out.display.as_deref(), Some("+1 −1"));
    // What it wrote counts as read.
    ctx.files
        .check_before_edit(&dir.path().join("a.txt"))
        .unwrap();
}

#[tokio::test]
async fn takes_a_git_diff_over_changed_new_and_deleted_files() {
    let (dir, ctx) = folder(&[("a.txt", "one\ntwo\nthree\n"), ("old.txt", "bye\n")]).await;
    let patch = "diff --git a/a.txt b/a.txt\n\
index 1111111..2222222 100644\n\
--- a/a.txt\n\
+++ b/a.txt\n\
@@ -1,3 +1,3 @@ heading\n\
\x20one\n\
-two\n\
+2\n\
\x20three\n\
diff --git a/sub/new.txt b/sub/new.txt\n\
new file mode 100644\n\
index 0000000..3333333\n\
--- /dev/null\n\
+++ b/sub/new.txt\n\
@@ -0,0 +1,2 @@\n\
+hello\n\
+world\n\
diff --git a/empty b/empty\n\
new file mode 100644\n\
index 0000000..e69de29\n\
diff --git a/old.txt b/old.txt\n\
deleted file mode 100644\n\
index 4444444..0000000\n\
--- a/old.txt\n\
+++ /dev/null\n\
@@ -1 +0,0 @@\n\
-bye\n";
    let out = apply(&ctx, patch).await.unwrap().text_content();
    assert_eq!(text(&dir, "a.txt"), "one\n2\nthree\n");
    assert_eq!(text(&dir, "sub/new.txt"), "hello\nworld\n");
    assert_eq!(text(&dir, "empty"), "");
    assert!(!dir.path().join("old.txt").exists());
    assert!(out.contains("Created") && out.contains("Deleted"), "{out}");
    assert!(ctx.files.last_read(&dir.path().join("old.txt")).is_none());
    assert!(
        ctx.files
            .last_read(&dir.path().join("sub/new.txt"))
            .is_some()
    );
}

#[tokio::test]
async fn takes_diff_u_headers_with_dates_and_epoch_for_missing_files() {
    let (dir, ctx) = folder(&[("a b.txt", "x\n"), ("gone.txt", "y\n")]).await;
    let patch = "diff -ruN one/a b.txt two/a b.txt\n\
--- a b.txt\t2026-01-02 10:00:00.000000000 +0000\n\
+++ a b.txt\t2026-01-02 10:00:01.000000000 +0000\n\
@@ -1 +1 @@\n\
-x\n\
+X\n\
--- n.txt\t1970-01-01 00:00:00.000000000 +0000\n\
+++ n.txt\t2026-01-02 10:00:01.000000000 +0000\n\
@@ -0,0 +1 @@\n\
+n\n\
--- gone.txt\t2026-01-02 10:00:00.000000000 +0000\n\
+++ gone.txt\t1970-01-01 00:00:00.000000000 +0000\n\
@@ -1 +0,0 @@\n\
-y\n";
    apply(&ctx, patch).await.unwrap();
    assert_eq!(text(&dir, "a b.txt"), "X\n");
    assert_eq!(text(&dir, "n.txt"), "n\n");
    assert!(!dir.path().join("gone.txt").exists());
}

#[tokio::test]
async fn reads_git_quoted_names() {
    let (dir, ctx) = folder(&[("é.txt", "x\n")]).await;
    let patch = "--- \"a/\\303\\251.txt\"\n+++ \"b/\\303\\251.txt\"\n@@ -1 +1 @@\n-x\n+y\n";
    apply(&ctx, patch).await.unwrap();
    assert_eq!(text(&dir, "é.txt"), "y\n");
}

#[tokio::test]
async fn finds_hunks_whose_line_numbers_have_drifted() {
    let file = "a\nb\nc\nd\ne\nf\ng\nh\n";
    let (dir, ctx) = folder(&[("a.txt", file)]).await;
    // Both headers are wrong, one too low and one far past the end.
    let patch =
        "--- a.txt\n+++ a.txt\n@@ -1,2 +1,2 @@\n c\n-d\n+D\n@@ -90,2 +90,2 @@\n g\n-h\n+H\n";
    apply(&ctx, patch).await.unwrap();
    assert_eq!(text(&dir, "a.txt"), "a\nb\nc\nD\ne\nf\ng\nH\n");
}

#[tokio::test]
async fn refuses_a_hunk_that_fits_twice_unless_its_header_points_at_one() {
    let file = "x\n-\ny\nx\n-\ny\n";
    let (dir, ctx) = folder(&[("a.txt", file)]).await;
    let patch =
        |start: usize| format!("--- a.txt\n+++ a.txt\n@@ -{start},2 +{start},2 @@\n x\n--\n+=\n");
    let message = refusal(&ctx, &patch(9)).await;
    assert!(
        message.contains("more than one place (lines 1, 4)"),
        "{message}"
    );
    assert!(message.contains("a.txt: hunk 1 of 1"), "{message}");
    assert_eq!(text(&dir, "a.txt"), file);
    apply(&ctx, &patch(4)).await.unwrap();
    assert_eq!(text(&dir, "a.txt"), "x\n-\ny\nx\n=\ny\n");
}

#[tokio::test]
async fn one_hunk_that_does_not_fit_leaves_every_file_alone() {
    let (dir, ctx) = folder(&[("a.txt", "one\ntwo\nthree\n"), ("b.txt", "b\n")]).await;
    let patch = format!("{ONE}--- b.txt\n+++ b.txt\n@@ -1 +1 @@\n-nope\n+yes\n");
    let message = refusal(&ctx, &patch).await;
    assert!(message.contains("b.txt: hunk 1 of 1"), "{message}");
    assert!(message.contains("not found:\n-nope"), "{message}");
    assert_eq!(text(&dir, "a.txt"), "one\ntwo\nthree\n");
    assert_eq!(text(&dir, "b.txt"), "b\n");
    // Context that differs only in spacing is not a fit.
    let spaced = ONE.replace(" one\n", " one \n");
    assert!(refusal(&ctx, &spaced).await.contains("does not fit"));
}

#[tokio::test]
async fn honours_the_no_line_break_marker() {
    let (dir, ctx) = folder(&[("a.txt", "a\nb")]).await;
    let marker = "\\ No newline at end of file\n";
    let message = refusal(&ctx, "--- a.txt\n+++ a.txt\n@@ -2 +2 @@\n-b\n+c\n").await;
    assert!(message.contains("line breaks differ"), "{message}");
    // Removed without one, added with one.
    let patch = format!("--- a.txt\n+++ a.txt\n@@ -2 +2 @@\n-b\n{marker}+c\n");
    apply(&ctx, &patch).await.unwrap();
    assert_eq!(text(&dir, "a.txt"), "a\nc\n");
    // And back again.
    let patch = format!("--- a.txt\n+++ a.txt\n@@ -2 +2 @@\n-c\n+b\n{marker}");
    apply(&ctx, &patch).await.unwrap();
    assert_eq!(text(&dir, "a.txt"), "a\nb");
    // The marker on a line with others after it would join them.
    let patch = format!("--- a.txt\n+++ a.txt\n@@ -1 +1 @@\n-a\n+z\n{marker}");
    assert!(refusal(&ctx, &patch).await.contains("joined"));
    assert_eq!(text(&dir, "a.txt"), "a\nb");
}

#[tokio::test]
async fn keeps_crlf_line_endings_however_the_patch_is_written() {
    let crlf = "one\r\ntwo\r\nthree\r\n";
    let as_git = "--- a.txt\n+++ a.txt\n@@ -1,3 +1,3 @@\n one\r\n-two\r\n+2\r\n three\r\n";
    let bare = ONE.replace("a/a.txt", "a.txt").replace("b/a.txt", "a.txt");
    let all_crlf = bare.replace('\n', "\r\n");
    for patch in [as_git, &bare, &all_crlf] {
        let (dir, ctx) = folder(&[("a.txt", crlf)]).await;
        apply(&ctx, patch).await.unwrap();
        assert_eq!(text(&dir, "a.txt"), "one\r\n2\r\nthree\r\n", "{patch:?}");
    }
}

#[tokio::test]
async fn hunk_lines_that_look_like_headers_are_only_lines() {
    // Removing "-- x" and adding "++ y" writes what looks like a file header,
    // and with CRLF endings like the header of a CRLF patch.
    let (dir, ctx) = folder(&[("a.txt", "-- x\r\n")]).await;
    apply(
        &ctx,
        "--- a.txt\n+++ a.txt\n@@ -1 +1 @@\n--- x\r\n+++ y\r\n",
    )
    .await
    .unwrap();
    assert_eq!(text(&dir, "a.txt"), "++ y\r\n");
}

/// Closes one file name.
struct Closed;

impl PathGuard for Closed {
    fn readable(&self, path: &Path) -> bool {
        path.file_name().is_none_or(|n| n != "secret")
    }
}

#[tokio::test]
async fn refuses_the_whole_patch_when_the_guard_closes_one_file() {
    let (dir, mut ctx) = folder(&[("a.txt", "one\ntwo\nthree\n")]).await;
    ctx.guard = Arc::new(Closed);
    let patch = format!("{ONE}--- /dev/null\n+++ b/secret\n@@ -0,0 +1 @@\n+s\n");
    let err = apply(&ctx, &patch).await.unwrap_err();
    assert!(matches!(err, ToolError::PermissionDenied(_)), "{err:?}");
    assert_eq!(text(&dir, "a.txt"), "one\ntwo\nthree\n");
    assert!(!dir.path().join("secret").exists());
}

#[test]
fn paths_name_every_file_the_patch_does() {
    let input = json!({"patch": format!(
        "{ONE}--- /dev/null\n+++ b/sub/new\n@@ -0,0 +1 @@\n+s\n\
         --- a/../up\n+++ /dev/null\n@@ -1 +0,0 @@\n-s\n\
         --- x.orig\n+++ x\n@@ -1 +1 @@\n-s\n+t\n"
    )});
    let cwd = Path::new("/home/alice/project");
    let expected: Vec<PathBuf> = [
        "project/a.txt",
        "project/sub/new",
        "up",
        "project/x.orig",
        "project/x",
    ]
    .iter()
    .map(|p| Path::new("/home/alice").join(p))
    .collect();
    assert_eq!(ApplyPatchTool.paths(&input, cwd), expected);
    assert!(
        ApplyPatchTool
            .describe(&input)
            .starts_with("ApplyPatch 5 files: ../up, a.txt, sub/new")
    );
}

#[tokio::test]
async fn a_write_that_fails_part_way_puts_everything_back() {
    let (dir, ctx) = folder(&[("a.txt", "one\ntwo\nthree\n"), ("old.txt", "bye\n")]).await;
    // `made/d` is written as a file, so `made/d/x` cannot be.
    let patch = format!(
        "{ONE}--- a/old.txt\n+++ /dev/null\n@@ -1 +0,0 @@\n-bye\n\
         --- /dev/null\n+++ b/made/d\n@@ -0,0 +1 @@\n+d\n\
         --- /dev/null\n+++ b/made/d/x\n@@ -0,0 +1 @@\n+x\n"
    );
    let message = refusal(&ctx, &patch).await;
    assert!(message.contains("nothing was changed"), "{message}");
    assert_eq!(text(&dir, "a.txt"), "one\ntwo\nthree\n");
    assert_eq!(text(&dir, "old.txt"), "bye\n");
    assert!(!dir.path().join("made").exists());
    // The restored files still count as read.
    ctx.files
        .check_before_edit(&dir.path().join("a.txt"))
        .unwrap();
    ctx.files
        .check_before_edit(&dir.path().join("old.txt"))
        .unwrap();
}

#[tokio::test]
async fn what_it_changes_or_deletes_must_have_been_read_and_be_unchanged() {
    let (dir, ctx) = folder(&[]).await;
    std::fs::write(dir.path().join("a.txt"), "one\ntwo\nthree\n").unwrap();
    assert!(refusal(&ctx, ONE).await.contains("has not been read"));
    let delete = "--- a/a.txt\n+++ /dev/null\n@@ -1,3 +0,0 @@\n-one\n-two\n-three\n";
    assert!(refusal(&ctx, delete).await.contains("has not been read"));
    ReadTool
        .call(json!({"file_path": "a.txt"}), &ctx)
        .await
        .unwrap();
    std::fs::write(dir.path().join("a.txt"), "one\ntwo\nthree\nfour\n").unwrap();
    assert!(refusal(&ctx, ONE).await.contains("changed since"));
    assert_eq!(text(&dir, "a.txt"), "one\ntwo\nthree\nfour\n");
}

#[tokio::test]
async fn refuses_what_it_cannot_do_faithfully() {
    let (dir, ctx) = folder(&[("a.txt", "one\ntwo\nthree\n")]).await;
    let new = "--- /dev/null\n+++ b/a.txt\n@@ -0,0 +1 @@\n+x\n";
    let half = "--- a/a.txt\n+++ /dev/null\n@@ -1 +0,0 @@\n-one\n";
    let twice = format!("{ONE}{ONE}");
    let extra = ONE.replace(" three\n", " three\n+more\n");
    let short = ONE.replace(" three\n", "");
    let rename =
        "diff --git a/a.txt b/b.txt\nsimilarity index 100%\nrename from a.txt\nrename to b.txt\n";
    let mode = "diff --git a/a.txt b/a.txt\nold mode 100644\nnew mode 100755\n";
    let binary = "diff --git a/a.txt b/a.txt\nBinary files a/a.txt and b/a.txt differ\n";
    let absent = "--- a/no.txt\n+++ b/no.txt\n@@ -1 +1 @@\n-x\n+y\n";
    for (patch, says) in [
        (new, "already exists"),
        (half, "does not remove all"),
        (&twice, "appears twice"),
        (&extra, "outside a hunk"),
        (&short, "do not add up"),
        (rename, "renames"),
        (mode, "no hunks"),
        (binary, "binary"),
        (absent, "does not exist"),
        ("just words", "no file found"),
        ("@@ -1 +1 @@\n-x\n+y\n", "before any"),
        ("--- a\n+++ a\n@@ nonsense @@\n", "@@ -start,count"),
    ] {
        let message = refusal(&ctx, patch).await;
        assert!(message.contains(says), "{patch:?}: {message}");
    }
    assert_eq!(text(&dir, "a.txt"), "one\ntwo\nthree\n");
}

/// Texts of few distinct lines, so hunks have look-alike places, with either
/// line ending and sometimes no last line break.
fn any_text() -> impl Strategy<Value = String> {
    let line = prop_oneof![
        Just("a"),
        Just("b"),
        Just(""),
        Just("-- x"),
        Just("++ y"),
        Just("@@ z"),
        Just("\\ w")
    ];
    let ending = prop_oneof![4 => Just("\n"), 1 => Just("\r\n")];
    (
        proptest::collection::vec((line, ending), 0..25),
        "[ab]{0,2}",
    )
        .prop_map(|(lines, tail)| {
            lines
                .iter()
                .map(|(l, e)| format!("{l}{e}"))
                .collect::<String>()
                + &tail
        })
}

proptest! {
    #[test]
    fn a_diff_from_a_to_b_turns_a_into_b(a in any_text(), b in any_text()) {
        prop_assume!(a != b);
        let patch = TextDiff::from_lines(&a, &b)
            .unified_diff()
            .header("a/f", "b/f")
            .to_string();
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let got = rt.block_on(async {
            let (dir, ctx) = folder(&[("f", &a)]).await;
            apply(&ctx, &patch).await.map(|_| text(&dir, "f"))
        });
        prop_assert_eq!(got, Ok(b), "{:?}", patch);
    }
}
