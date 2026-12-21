//! How a finished command is laid out as text for the model, and how a long
//! text is cut. Pure functions, so they are tested without a process.

use std::path::Path;

/// How a command ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Exit {
    /// Exited with this code.
    Code(i32),
    /// Killed by this signal.
    Signal(i32),
}

impl Exit {
    /// Whether the command counts as failed.
    pub(crate) fn failed(self) -> bool {
        self != Exit::Code(0)
    }
}

/// stdout, then stderr under a `[stderr]` marker, then the exit line when the
/// command failed. No output at all reads `(no output)`.
pub(crate) fn layout(stdout: &str, stderr: &str, exit: Option<Exit>) -> String {
    let out = stdout.trim_end_matches('\n');
    let err = stderr.trim_end_matches('\n');
    let mut text = String::new();
    if out.is_empty() && err.is_empty() {
        text.push_str("(no output)");
    } else {
        text.push_str(out);
        if !err.is_empty() {
            if !out.is_empty() {
                text.push('\n');
            }
            text.push_str("[stderr]\n");
            text.push_str(err);
        }
    }
    match exit {
        Some(Exit::Code(c)) if c != 0 => text.push_str(&format!("\n[exit code {c}]")),
        Some(Exit::Signal(s)) => text.push_str(&format!("\n[killed by signal {s}]")),
        _ => {}
    }
    text
}

/// A short line for the terminal.
pub(crate) fn display(text: &str, exit: Exit) -> String {
    match exit {
        Exit::Code(0) => format!("{} lines", text.lines().count()),
        Exit::Code(c) => format!("exit {c}"),
        Exit::Signal(s) => format!("signal {s}"),
    }
}

/// `text` cut to about `budget` bytes: the first half and the last half of the
/// budget around a marker that says how much went and where the whole text is.
/// Text within the budget comes back unchanged.
pub(crate) fn cut(text: &str, budget: usize, spilled_to: Option<&Path>) -> String {
    if text.len() <= budget {
        return text.to_string();
    }
    let half = budget / 2;
    let head_end = floor_boundary(text, half);
    let tail_start = ceil_boundary(text, text.len().saturating_sub(half));
    let gone = tail_start.saturating_sub(head_end);
    let marker = match spilled_to {
        Some(p) => format!(
            "\n… [{gone} bytes cut; the full output is in {}] …\n",
            p.display()
        ),
        None => format!("\n… [{gone} bytes cut] …\n"),
    };
    format!("{}{marker}{}", &text[..head_end], &text[tail_start..])
}

fn floor_boundary(s: &str, mut i: usize) -> usize {
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn ceil_boundary(s: &str, mut i: usize) -> usize {
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_stdout_only() {
        assert_eq!(layout("hi\n", "", Some(Exit::Code(0))), "hi");
    }

    #[test]
    fn layout_stdout_stderr_exit() {
        assert_eq!(
            layout("a\n", "b\n", Some(Exit::Code(3))),
            "a\n[stderr]\nb\n[exit code 3]"
        );
    }

    #[test]
    fn layout_stderr_only() {
        assert_eq!(layout("", "oops", Some(Exit::Code(0))), "[stderr]\noops");
    }

    #[test]
    fn layout_empty_says_so_and_still_reports_exit() {
        assert_eq!(layout("", "", Some(Exit::Code(0))), "(no output)");
        assert_eq!(
            layout("", "", Some(Exit::Code(1))),
            "(no output)\n[exit code 1]"
        );
    }

    #[test]
    fn layout_signal() {
        assert_eq!(
            layout("x", "", Some(Exit::Signal(9))),
            "x\n[killed by signal 9]"
        );
    }

    #[test]
    fn layout_without_exit_has_no_exit_line() {
        assert_eq!(layout("x", "", None), "x");
    }

    #[test]
    fn display_lines_and_exit() {
        assert_eq!(display("a\nb", Exit::Code(0)), "2 lines");
        assert_eq!(display("a", Exit::Code(2)), "exit 2");
        assert_eq!(display("a", Exit::Signal(9)), "signal 9");
    }

    #[test]
    fn cut_leaves_short_text_alone() {
        assert_eq!(cut("short", 100, None), "short");
    }

    #[test]
    fn cut_keeps_both_ends_and_counts() {
        let text = format!("{}{}", "a".repeat(100), "z".repeat(100));
        let out = cut(&text, 20, None);
        assert!(out.starts_with(&"a".repeat(10)));
        assert!(out.ends_with(&"z".repeat(10)));
        assert!(out.contains("[180 bytes cut]"));
    }

    #[test]
    fn cut_names_the_spill_file() {
        let text = "x".repeat(50);
        let out = cut(&text, 10, Some(Path::new("/tmp/alice/call.txt")));
        assert!(out.contains("the full output is in /tmp/alice/call.txt"));
    }

    #[test]
    fn cut_respects_char_boundaries() {
        let text = "é".repeat(100);
        let out = cut(&text, 15, None);
        assert!(out.contains("bytes cut"));
        assert!(out.starts_with('é'));
    }
}
