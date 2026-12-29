//! What a person approves, what a failed patch leaves behind, and which lines
//! a patch may change.

use super::tests::{apply, folder, refusal, text};
use super::*;

/// A part that creates `name`.
fn new_file(name: &str) -> String {
    format!("--- /dev/null\n+++ b/{name}\n@@ -0,0 +1 @@\n+x\n")
}

fn line(patch: &str) -> String {
    ApplyPatchTool.describe(&json!({"patch": patch}))
}

#[test]
fn the_prompt_line_says_when_a_file_is_outside_the_folder() {
    assert_eq!(
        line(&new_file("../../outside.txt")),
        "ApplyPatch ../../outside.txt"
    );
}

#[test]
fn a_long_list_never_leaves_out_a_file_outside_the_folder() {
    let inside: String = (0..40)
        .map(|i| new_file(&format!("src/file{i}.rs")))
        .collect();
    let outside = ["../up", "/etc/hosts", "~/.profile", "a/../../over"];
    let patch = inside.clone() + &outside.map(new_file).concat() + &inside.replace("src/", "lib/");
    let line = line(&patch);
    assert!(
        line.starts_with(
            "ApplyPatch 84 files: ../up, /etc/hosts, ~/.profile, a/../../over, src/file0.rs"
        ),
        "{line}"
    );
    assert!(line.ends_with(" more") && line.len() < 160, "{line}");
}

#[cfg(unix)]
#[tokio::test]
async fn a_rolled_back_change_of_a_link_is_still_a_link() {
    // `d` is written as a file, so `d/x` cannot be.
    let fails = new_file("d") + &new_file("d/x");
    for part in [
        "--- a/link\n+++ /dev/null\n@@ -1 +0,0 @@\n-r\n",
        "--- a/link\n+++ b/link\n@@ -1 +1 @@\n-r\n+s\n",
    ] {
        let (dir, ctx) = folder(&[("real", "r\n")]).await;
        std::os::unix::fs::symlink("real", dir.path().join("link")).unwrap();
        crate::ReadTool
            .call(json!({"file_path": "link"}), &ctx)
            .await
            .unwrap();
        let message = refusal(&ctx, &format!("{part}{fails}")).await;
        assert!(message.contains("nothing was changed"), "{message}");
        assert_eq!(message.matches("i/o error").count(), 1, "{message}");
        assert_eq!(
            std::fs::read_link(dir.path().join("link")).unwrap(),
            Path::new("real")
        );
        assert_eq!(text(&dir, "real"), "r\n");
        ctx.files
            .check_before_edit(&dir.path().join("link"))
            .unwrap();
    }
}

#[cfg(unix)]
#[tokio::test]
async fn one_new_file_named_two_ways_is_refused() {
    let (dir, ctx) = folder(&[]).await;
    std::fs::create_dir(dir.path().join("real")).unwrap();
    std::os::unix::fs::symlink("real", dir.path().join("door")).unwrap();
    let patch = new_file("real/sub/n") + &new_file("door/sub/n");
    assert!(refusal(&ctx, &patch).await.contains("appears twice"));
    assert!(!dir.path().join("real/sub").exists());
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn one_file_named_in_two_cases_is_refused() {
    let (dir, ctx) = folder(&[("a.txt", "1\n2\n")]).await;
    crate::ReadTool
        .call(json!({"file_path": "A.txt"}), &ctx)
        .await
        .unwrap();
    let patch = "--- a.txt\n+++ a.txt\n@@ -1 +1 @@\n-1\n+one\n\
                 --- A.txt\n+++ A.txt\n@@ -2 +2 @@\n-2\n+two\n";
    let out = apply(&ctx, patch).await;
    let now = text(&dir, "a.txt");
    assert!(out.is_err() || now == "one\ntwo\n", "{now:?} {out:?}");
}

#[tokio::test]
async fn a_later_hunk_of_a_drifted_file_is_never_guessed() {
    // The patch was made before three lines were added at the top. Its second
    // hunk means the last `k }`, and its header's line now holds the first.
    let file = "n1\nn2\nn3\nstart\nk\n}\nf\nk\n}\n";
    let (dir, ctx) = folder(&[("a", file)]).await;
    let patch = "--- a\n+++ a\n@@ -1 +1 @@\n-start\n+START\n@@ -5,2 +5,2 @@\n-k\n+K\n }\n";
    let message = refusal(&ctx, patch).await;
    assert!(
        message.contains("hunk 2 of 2 fits in more than one place (lines 5, 8)"),
        "{message}"
    );
    assert_eq!(text(&dir, "a"), file);
}

#[tokio::test]
async fn a_later_hunk_is_found_as_far_off_as_the_one_before_it() {
    // Two look-alike blocks; only the drift says which the second hunk means.
    let file = "n\nstart\nx\nk\n}\ny\nk\n}\n";
    let (dir, ctx) = folder(&[("a", file)]).await;
    let patch = "--- a\n+++ a\n@@ -1 +1 @@\n-start\n+START\n@@ -6,2 +6,2 @@\n-k\n+K\n }\n";
    apply(&ctx, patch).await.unwrap();
    assert_eq!(text(&dir, "a"), "n\nSTART\nx\nk\n}\ny\nK\n}\n");
}

#[tokio::test]
async fn an_absurd_line_number_is_refused() {
    let (dir, ctx) = folder(&[("a", "x\ny\n")]).await;
    let patch = format!("--- a\n+++ a\n@@ -{},2 +1,2 @@\n x\n-y\n+z\n", usize::MAX);
    assert!(refusal(&ctx, &patch).await.contains("out of range"));
    assert_eq!(text(&dir, "a"), "x\ny\n");
}

#[tokio::test]
async fn a_git_new_empty_file_then_a_plain_diff_gives_both() {
    let (dir, ctx) = folder(&[("a", "x\n")]).await;
    let patch = "diff --git a/e b/e\nnew file mode 100644\n--- a\n+++ a\n@@ -1 +1 @@\n-x\n+y\n";
    apply(&ctx, patch).await.unwrap();
    assert_eq!(text(&dir, "e"), "");
    assert_eq!(text(&dir, "a"), "y\n");
}
