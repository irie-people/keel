//! The only commands "always" opens with more words than it was given, and
//! which words each then covers. Listing what is covered, and not what is
//! dangerous, is what keeps an option nobody thought of outside.

use crate::shell::Part;
use crate::shell::options::{GIT, Options};
use crate::shell::part_reads;

enum Covers {
    /// What makes the command a read.
    Reads,
    Listed(Options),
    /// `cargo`, whose words after `--` go to the program it builds.
    Cargo,
}

const fn listed(
    flags: &'static str,
    valued: &'static str,
    long: &'static [&'static str],
    alone: &'static [&'static str],
) -> Covers {
    Covers::Listed(Options {
        flags,
        valued,
        long,
        alone,
    })
}

const GH: Covers = listed(
    "c",
    "qsLAlRSaBH",
    &[
        "json", "jq", "state", "limit", "author", "label", "repo", "color", "search", "assignee",
        "base", "head",
    ],
    &["comments", "name-only", "patch"],
);

const DOCKER: Covers = listed(
    "aqls",
    "fn",
    &["filter", "format", "last"],
    &["all", "quiet", "no-trunc", "latest", "size", "digests"],
);

/// Each reads, or does one act in the project that no listed option turns
/// into another. Every other command is offered word for word, since a list
/// of the dangerous ones would never end.
const PREFIXES: &[(&str, Covers)] = &[
    ("ls", Covers::Reads),
    ("cat", Covers::Reads),
    ("head", Covers::Reads),
    ("tail", Covers::Reads),
    ("wc", Covers::Reads),
    ("grep", Covers::Reads),
    ("pwd", Covers::Reads),
    ("which", Covers::Reads),
    ("stat", Covers::Reads),
    ("du", Covers::Reads),
    ("df", Covers::Reads),
    ("diff", Covers::Reads),
    ("cmp", Covers::Reads),
    ("basename", Covers::Reads),
    ("dirname", Covers::Reads),
    ("realpath", Covers::Reads),
    ("readlink", Covers::Reads),
    ("jq", Covers::Reads),
    (
        "mkdir",
        listed("pv", "m", &["mode"], &["parents", "verbose"]),
    ),
    (
        "touch",
        listed(
            "acmh",
            "rtdA",
            &["reference", "date", "time"],
            &["no-create"],
        ),
    ),
    ("cargo build", Covers::Cargo),
    ("cargo check", Covers::Cargo),
    ("cargo clippy", Covers::Cargo),
    ("cargo test", Covers::Cargo),
    ("cargo tree", Covers::Cargo),
    (
        "git add",
        listed(
            "AunvfNp",
            "",
            &[],
            &[
                "all",
                "update",
                "dry-run",
                "verbose",
                "force",
                "intent-to-add",
                "patch",
            ],
        ),
    ),
    ("git blame", Covers::Listed(GIT)),
    (
        "git commit",
        listed(
            "asvqn",
            "mFCc",
            &["message", "file"],
            &[
                "all",
                "signoff",
                "amend",
                "no-edit",
                "allow-empty",
                "verbose",
                "quiet",
                "no-verify",
            ],
        ),
    ),
    ("git ls-files", Covers::Listed(GIT)),
    ("git rev-parse", Covers::Listed(GIT)),
    ("git stash list", Covers::Listed(GIT)),
    ("git status", Covers::Listed(GIT)),
    ("gh issue list", GH),
    ("gh issue view", GH),
    ("gh pr diff", GH),
    ("gh pr list", GH),
    ("gh pr view", GH),
    ("docker images", DOCKER),
    ("docker ps", DOCKER),
];

const CARGO: Options = Options {
    flags: "qv",
    valued: "pjF",
    long: &[
        "package",
        "exclude",
        "profile",
        "bin",
        "test",
        "example",
        "bench",
        "features",
        "jobs",
        "color",
        "message-format",
        "depth",
        "edges",
        "prune",
        "invert",
    ],
    alone: &[
        "workspace",
        "all",
        "release",
        "lib",
        "bins",
        "tests",
        "examples",
        "benches",
        "doc",
        "all-targets",
        "all-features",
        "no-default-features",
        "locked",
        "offline",
        "frozen",
        "quiet",
        "verbose",
        "no-run",
        "no-fail-fast",
        "keep-going",
        "duplicates",
    ],
};

/// After `--`: what a test run and clippy's lints take.
const CARGO_AFTER: Options = Options {
    flags: "q",
    valued: "DWAF",
    long: &["test-threads", "skip"],
    alone: &[
        "nocapture",
        "exact",
        "ignored",
        "include-ignored",
        "show-output",
        "list",
        "quiet",
    ],
};

fn entry(words: &[String]) -> Option<(usize, &'static Covers)> {
    PREFIXES.iter().find_map(|(prefix, covers)| {
        let mut given = words.iter();
        let fits = prefix
            .split(' ')
            .all(|w| given.next().is_some_and(|x| x == w));
        fits.then(|| (prefix.split(' ').count(), covers))
    })
}

/// The listed prefix these words start with.
pub(crate) fn prefix_of(words: &[String]) -> Option<&'static str> {
    PREFIXES.iter().map(|(p, _)| *p).find(|prefix| {
        let mut given = words.iter();
        prefix
            .split(' ')
            .all(|w| given.next().is_some_and(|x| x == w))
    })
}

/// Whether a prefix rule accepted at a prompt may speak for this command.
pub(crate) fn covers(part: &Part) -> bool {
    if reaches_out(&part.words) {
        return false;
    }
    let Some((skip, covers)) = entry(&part.words) else {
        // A prefix the host added for a program not listed here.
        return true;
    };
    let args = &part.words[skip..];
    match covers {
        Covers::Reads => part_reads(part),
        Covers::Listed(options) => options.accept(args),
        Covers::Cargo => {
            let at = args.iter().position(|a| a == "--").unwrap_or(args.len());
            // cargo's own `--` only when no option before it takes it.
            let taken = at > 0 && at < args.len() && CARGO.takes_next(&args[at - 1]);
            !taken
                && CARGO.accept(&args[..at])
                && CARGO_AFTER.accept(&args[(at + 1).min(args.len())..])
        }
    }
}

/// Options that take `git` or `cargo` to other files or programs, refused
/// under every prefix, a wider one than the list's too (`git:*`).
fn reaches_out(words: &[String]) -> bool {
    let starts: &[&str] = match words.first().map(String::as_str) {
        Some("git") => &["--out", "--ext", "--textc"],
        Some("cargo") => &["--config", "--manifest-path", "--target-dir", "-Z", "-C"],
        _ => return false,
    };
    words
        .iter()
        .any(|w| starts.iter().any(|s| w.starts_with(s)))
}
