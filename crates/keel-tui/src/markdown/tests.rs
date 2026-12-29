use super::*;

fn set(text: &str, width: usize) -> Vec<String> {
    let mut md = Markdown::new(width, false);
    let mut rows = md.push(text);
    rows.extend(md.finish());
    rows
}

const SAMPLE: &str = "# The build\n\nIt **failed** on `Store.swift`, and the *reason* is \
    the sandbox: see [the docs](https://example.com/a) for more on it.\n\n\n- one thing that \
    is long enough to need a second row\n  - [x] done\n  - [ ] not yet\n1. first\n\n> a quote\n\n\
    ```rust\nfn main() {}\n```\n\n| name | what |\n|---|:-:|\n| a | the first |\n| bb | b |\n\n---\nend\n";

#[test]
fn a_document_reads_as_it_is_meant_to() {
    assert_eq!(
        set(SAMPLE, 44),
        [
            "The build",
            "",
            "It failed on Store.swift, and the reason is",
            "the sandbox: see the docs",
            "(https://example.com/a) for more on it.",
            "",
            "• one thing that is long enough to need a",
            "  second row",
            "  ✓ done",
            "  ○ not yet",
            "1. first",
            "",
            "▎ a quote",
            "",
            "│ fn main() {}",
            "",
            "name  what",
            "────  ─────────",
            "a     the first",
            "bb    b",
            "",
            "────────────────────────────────────────",
            "end",
        ]
    );
}

#[test]
fn it_is_the_same_however_it_is_cut_into_pieces() {
    let whole = set(SAMPLE, 44);
    for size in [1, 2, 3, 7, 50] {
        let mut md = Markdown::new(44, false);
        let mut rows = Vec::new();
        for piece in SAMPLE.as_bytes().chunks(size) {
            rows.extend(md.push(std::str::from_utf8(piece).unwrap()));
        }
        rows.extend(md.finish());
        assert_eq!(rows, whole, "in pieces of {size}");
    }
}

#[test]
fn a_paragraph_comes_row_by_row_with_the_open_one_as_the_tail() {
    let mut md = Markdown::new(20, false);
    assert!(md.push("one two three").is_empty());
    assert_eq!(md.tail(), "one two three");
    assert_eq!(md.push(" four five six"), ["one two three four"]);
    assert_eq!(md.tail(), "five six");
    // An open mark holds the rows back until it is known what it is.
    assert!(md.push(" **seven eight nine ten").is_empty());
    assert_eq!(md.push("**, so"), ["five six seven eight"]);
    assert_eq!(md.finish(), ["nine ten, so"]);
    assert_eq!(md.tail(), "");
}

#[test]
fn names_and_sums_are_not_marks() {
    for text in [
        "a snake_case_name here",
        "2 * 3 * 4",
        "a ** b",
        "x[0] and y[1]",
        "5 > 3",
    ] {
        assert_eq!(set(text, 60), [text]);
    }
    assert_eq!(set(r"\*not bold\*", 60), ["*not bold*"]);
}

#[test]
fn a_wide_table_wraps_its_widest_column() {
    let text = "| file | why |\n|---|---|\n| a.rs | it holds the thing that was asked for |\n";
    let rows = set(text, 24);
    assert!(rows.iter().all(|r| width(r) <= 24), "{rows:?}");
    assert_eq!(rows[2], "a.rs  it holds the thing");
    assert_eq!(rows[3], "      that was asked for");
}

#[test]
fn colours_carry_the_roles() {
    let mut md = Markdown::new(60, true);
    let rows = md.push("## Now\n**b** `c`\n");
    assert_eq!(
        rows,
        ["\x1b[1;35mNow\x1b[0m", "\x1b[1mb\x1b[0m \x1b[36mc\x1b[0m"]
    );
}

#[test]
fn nothing_in_the_text_can_drive_the_terminal() {
    assert_eq!(set("a\x1b[2Jb", 60), ["a␛[2Jb"]);
}
