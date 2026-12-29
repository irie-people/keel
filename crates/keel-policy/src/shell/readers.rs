//! Which commands only read. A command is a reader, and every option it is
//! given is one listed here as doing nothing else: an option that is not
//! listed may write or run something, so the command is not a read.

use super::options::{GIT, of};
use super::{Line, Part};

/// `git` subcommands that only read.
const GIT_READERS: &[&str] = &[
    "status",
    "diff",
    "log",
    "show",
    "blame",
    "rev-parse",
    "ls-files",
    "ls-tree",
    "describe",
    "shortlog",
    "cat-file",
    "merge-base",
    "rev-list",
];

/// What `find` may be asked: tests and printing, never deleting or running.
const FIND: &[&str] = &[
    "name",
    "iname",
    "path",
    "ipath",
    "regex",
    "iregex",
    "type",
    "xtype",
    "maxdepth",
    "mindepth",
    "size",
    "mtime",
    "mmin",
    "atime",
    "amin",
    "ctime",
    "cmin",
    "newer",
    "empty",
    "print",
    "print0",
    "printf",
    "prune",
    "o",
    "a",
    "not",
    "and",
    "or",
    "follow",
    "L",
    "H",
    "P",
    "E",
    "user",
    "group",
    "perm",
    "links",
    "inum",
    "samefile",
    "readable",
    "writable",
    "executable",
    "depth",
    "xdev",
    "mount",
    "ls",
    "quit",
    "true",
    "false",
    "nouser",
    "nogroup",
    "lname",
    "ilname",
    "d",
    "s",
    "x",
];

/// The operators of `test`, each a word of its own. `-v` and `-R` are absent:
/// a subscript in the name they are given can run a command.
const TEST: &[&str] = &[
    "a", "b", "c", "d", "e", "f", "g", "h", "k", "n", "o", "p", "r", "s", "t", "u", "w", "x", "z",
    "G", "L", "O", "S", "eq", "ne", "lt", "le", "gt", "ge", "nt", "ot", "ef",
];

/// Readers where a word the shell makes up could be an option that writes or
/// runs, so only words as written count.
const AS_WRITTEN: &[&str] = &["diff", "file", "find", "git", "rg", "sort", "uniq"];

/// Whether the whole line only reads: every command is a known reader, none
/// writes by redirection and nothing is opaque.
pub fn only_reads(line: &Line) -> bool {
    !line.opaque && !line.parts.is_empty() && line.parts.iter().all(part_reads)
}

/// Whether one command only reads.
pub fn part_reads(part: &Part) -> bool {
    if part.writes {
        return false;
    }
    let Some(name) = part.words.first().map(String::as_str) else {
        // A setting on its own (`PATH=./bin`) changes what the next one runs.
        return part.redirects_only;
    };
    // `PATH=. ls` runs another ls, and a wrapper such as sudo or xargs adds
    // powers of its own: only the bare command counts.
    if part.all_words.first() != part.words.first() {
        return false;
    }
    if part.loose && AS_WRITTEN.contains(&name) {
        return false;
    }
    let args = &part.words[1..];
    let listed = || of(name).is_some_and(|o| o.accept(args));
    match name {
        // Nothing they are given does more than print.
        "echo" | "true" | "false" => true,
        "git" => args
            .first()
            .is_some_and(|sub| GIT_READERS.contains(&sub.as_str()) && GIT.accept(&args[1..])),
        "find" => args
            .iter()
            .filter_map(|a| a.strip_prefix('-'))
            .all(|a| FIND.contains(&a) || a.starts_with(|c: char| c.is_ascii_digit())),
        "test" | "[" => args
            .iter()
            .filter_map(|a| a.strip_prefix('-'))
            .all(|a| TEST.contains(&a) || a.starts_with(|c: char| c.is_ascii_digit())),
        "printf" => prints(args),
        // `date -s` and `date 0101…` set the clock.
        "date" => args.iter().all(|a| a.starts_with('+') || a == "-u"),
        // The second name uniq is given is the file it writes.
        "uniq" => listed() && uniq_names(args) < 2,
        _ => listed(),
    }
}

/// Whether `printf` only prints: `-v` and `%n` set variables, and a format the
/// shell makes up could hold either.
fn prints(args: &[String]) -> bool {
    let ended = args.first().is_some_and(|a| a == "--");
    let Some(format) = args.get(usize::from(ended)) else {
        return true;
    };
    // An option before `--`, or a format the shell may make up after it.
    if !ended && format.starts_with('-') || format.starts_with(['{', '*', '?', '[']) {
        return false;
    }
    let sets = format.split('%').skip(1).any(|spec| {
        spec.trim_start_matches(|c: char| "-+ #'0123456789.*hlLjzt".contains(c))
            .starts_with('n')
    });
    !sets && !format.contains('$')
}

/// How many files `uniq` is given. After the first name, or `--`, every word
/// is a name, whatever it starts with.
fn uniq_names(args: &[String]) -> usize {
    let mut names = 0;
    let mut options = true;
    let mut value = false;
    for arg in args {
        // The value of the option before, whatever it looks like.
        if std::mem::take(&mut value) {
            continue;
        }
        if options && arg == "--" {
            options = false;
        } else if options && arg.len() > 1 && arg.starts_with('-') {
            value = matches!(arg.as_str(), "-f" | "-s" | "-w");
        } else {
            options = false;
            names += 1;
        }
    }
    names
}
