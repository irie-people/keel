//! keel's own lines at the terminal: the margin, the signs and the colours
//! the renderer uses, so that what the binary says looks like what a session
//! says. Every word goes through [`clean`] first: a name from a file or a
//! model is never printed as it came.

use keel_tui::Console;
use keel_tui::layout::{Span, cut, paint, width, wrap};
use keel_tui::theme::{Role, clean, mark};

/// The empty columns every row starts with.
pub const MARGIN: &str = "  ";
/// The widest a table's first column gets.
const NAME_ROOM: usize = 28;

/// One row at the margin. `text` is painted and cleaned already.
pub fn row(console: &Console, text: &str) {
    console.ensure_line_start();
    if text.is_empty() {
        console.writeln("");
    } else {
        console.writeln(&format!("{MARGIN}{text}"));
    }
}

/// An empty row.
pub fn gap(console: &Console) {
    row(console, "");
}

/// A few words under a sign, wrapped the way the renderer wraps its notes.
fn signed(console: &Console, sign: &str, role: Role, words: &str) {
    let spans = [Span::new(role, clean(words))];
    let room = console.measure().saturating_sub(4);
    for (i, line) in wrap(&spans, room).iter().enumerate() {
        let sign = console.paint(role, if i == 0 { sign } else { " " });
        row(
            console,
            &format!("{sign} {}", paint(line, console.has_color())),
        );
    }
}

/// `· words`, quiet: something worth knowing that asks for nothing.
pub fn note(console: &Console, words: &str) {
    signed(console, mark::NOTE, Role::Quiet, words);
}

/// `✗ words`: something did not work.
pub fn fail(console: &Console, words: &str) {
    signed(console, mark::FAILED, Role::Needs, words);
}

/// `! words`: something to know before going on, as a session's own warnings
/// are drawn.
pub fn warn(console: &Console, words: &str) {
    signed(console, "!", Role::Warning, words);
}

/// `✓ words`: something was done.
pub fn good(console: &Console, words: &str) {
    signed(console, mark::DONE, Role::Good, words);
}

/// Words at the margin in one colour, wrapped.
pub fn say(console: &Console, role: Role, words: &str) {
    let spans = [Span::new(role, clean(words))];
    let room = console.measure().saturating_sub(MARGIN.len());
    for line in wrap(&spans, room) {
        row(console, &paint(&line, console.has_color()));
    }
}

/// What the user typed, shown where it was not seen as it was typed.
pub fn typed(console: &Console, text: &str) {
    console.ensure_line_start();
    console.writeln(&format!(
        "{} {}",
        console.paint(Role::Accent, mark::PROMPT),
        clean(text)
    ));
}

/// The rows of a table: names in one column, what they are beside them, one
/// row each. Words too long for the row are cut.
pub fn table_rows(console: &Console, rows: &[(String, String)]) -> Vec<String> {
    let names: Vec<String> = rows.iter().map(|(name, _)| one_line(name)).collect();
    let wide = names
        .iter()
        .map(|name| width(name))
        .max()
        .unwrap_or(0)
        .min(NAME_ROOM);
    let room = console.measure().saturating_sub(MARGIN.len());
    names
        .iter()
        .zip(rows)
        .map(|(name, (_, words))| {
            let name = cut(name, wide);
            let pad = " ".repeat(wide.saturating_sub(width(&name)));
            let words = cut(&one_line(words), room.saturating_sub(wide + 2).max(8));
            let gap = if words.is_empty() { "" } else { "  " };
            format!(
                "{}{pad}{gap}{}",
                console.paint(Role::Code, &name),
                console.paint(Role::Quiet, &words)
            )
            .trim_end()
            .to_string()
        })
        .collect()
}

/// Draw a table.
pub fn table(console: &Console, rows: &[(String, String)]) {
    for line in table_rows(console, rows) {
        row(console, &line);
    }
}

/// A table whose words are kept whole: what does not fit the row goes on
/// under its own column. For things the user has to read to the end, such
/// as a rule or the reason a server did not start.
pub fn facts(console: &Console, rows: &[(String, String)]) {
    let names: Vec<String> = rows.iter().map(|(name, _)| one_line(name)).collect();
    let wide = names
        .iter()
        .map(|name| width(name))
        .max()
        .unwrap_or(0)
        .min(NAME_ROOM);
    let room = console.measure().saturating_sub(MARGIN.len() + wide + 2);
    for (name, (_, words)) in names.iter().zip(rows) {
        let name = cut(name, wide);
        let pad = " ".repeat(wide.saturating_sub(width(&name)));
        let words = [Span::new(Role::Quiet, one_line(words))];
        for (i, line) in wrap(&words, room).iter().enumerate() {
            let head = if i == 0 {
                format!("{}{pad}", console.paint(Role::Code, &name))
            } else {
                " ".repeat(wide)
            };
            let line = format!("{head}  {}", paint(line, console.has_color()));
            row(console, line.trim_end());
        }
    }
}

/// Text made safe and put on one line.
pub fn one_line(text: &str) -> String {
    clean(text).split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `1 file`, `3 files`.
pub fn count(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_table_lines_its_words_up_and_prints_nothing_as_it_came() {
        let console = Console::recording(60, false);
        table(
            &console,
            &[
                ("/help".to_string(), "this list".to_string()),
                (
                    "/x\x1b[2K".to_string(),
                    "one\nline, however\tit came".to_string(),
                ),
            ],
        );
        assert_eq!(
            console.recorded(),
            "  /help   this list\n  /x␛[2K  one line, however it came\n"
        );
    }

    #[test]
    fn long_words_are_cut_to_the_row() {
        let console = Console::recording(30, false);
        let rows = table_rows(&console, &[("name".to_string(), "word ".repeat(20))]);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].ends_with('…'), "{rows:?}");
        assert!(width(&rows[0]) <= 29, "{rows:?}");
    }

    #[test]
    fn facts_keep_their_words_whole() {
        let console = Console::recording(40, false);
        facts(
            &console,
            &[
                (
                    "mode".to_string(),
                    "auto: It works on its own, and asks before it leaves this folder.".to_string(),
                ),
                ("sandbox".to_string(), "on".to_string()),
            ],
        );
        let drawn = console.recorded();
        let lines: Vec<&str> = drawn.lines().collect();
        assert!(lines.len() >= 3, "{drawn:?}");
        assert!(
            lines[0].starts_with("  mode     auto: It works"),
            "{drawn:?}"
        );
        // Two of margin, seven of name, two between.
        assert!(lines[1].starts_with("           "), "{drawn:?}");
        assert!(!lines[1].trim().is_empty(), "{drawn:?}");
        assert_eq!(lines.last(), Some(&"  sandbox  on"), "{drawn:?}");
        assert!(lines.iter().all(|line| width(line) <= 39), "{drawn:?}");
        let words: String = lines[..lines.len() - 1]
            .iter()
            .map(|line| line.trim())
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(
            words,
            "mode     auto: It works on its own, and asks before it leaves this folder."
        );
    }

    #[test]
    fn a_note_wraps_under_its_sign() {
        let console = Console::recording(24, false);
        note(&console, "one two three four five six seven");
        let drawn = console.recorded();
        let lines: Vec<&str> = drawn.lines().collect();
        assert!(lines.len() > 1, "{drawn:?}");
        assert!(lines[0].starts_with("  · one"), "{drawn:?}");
        assert!(lines[1].starts_with("    "), "{drawn:?}");
    }

    #[test]
    fn counts_read_well() {
        assert_eq!(count(1, "file", "files"), "1 file");
        assert_eq!(count(0, "file", "files"), "0 files");
    }
}
