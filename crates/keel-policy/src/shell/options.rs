//! The options each reader may be given. An option not listed here may write
//! or run something.

/// The options one program may be given and still only read.
pub(crate) struct Options {
    /// Letters of single-dash options that take no value.
    pub flags: &'static str,
    /// Letters after which the rest of the word is the option's value.
    pub valued: &'static str,
    /// Long options, spelled out in full, that take the next word as their
    /// value when written without `=`. One not known to take none is here.
    pub long: &'static [&'static str],
    /// Long options that never take the next word.
    pub alone: &'static [&'static str],
}

/// `jq` options that take two words, the second of which may be `--`.
const TWO_WORDS: &[&str] = &["--arg", "--argjson", "--slurpfile", "--rawfile"];

impl Options {
    /// Whether every option among `args` is listed. Each word that starts with
    /// a dash is looked at wherever it stands, since some programs take options
    /// after names; so a value that starts with one must be a number.
    pub(crate) fn accept(&self, args: &[String]) -> bool {
        let end = args.iter().position(|a| a == "--");
        // A `--` that an option takes as its value ends nothing: the program
        // goes on reading options after it.
        if let Some(at) = end
            && (at > 0 && self.takes_next(&args[at - 1])
                || at > 1 && TWO_WORDS.contains(&args[at - 2].as_str()))
        {
            return false;
        }
        args[..end.unwrap_or(args.len())]
            .iter()
            .filter_map(|a| a.strip_prefix('-'))
            .all(|option| {
                if let Some(long) = option.strip_prefix('-') {
                    let name = long.split('=').next().unwrap_or(long);
                    return self.long.contains(&name) || self.alone.contains(&name);
                }
                if option.chars().all(|c| c.is_ascii_digit()) {
                    return true;
                }
                for letter in option.chars() {
                    if self.valued.contains(letter) {
                        return true;
                    }
                    if !self.flags.contains(letter) {
                        return false;
                    }
                }
                true
            })
    }

    /// Whether `word` is an option that may take the word after it: a single
    /// dash word ending on a letter that takes a value, or a long option
    /// without `=` that is not known to take none.
    pub(crate) fn takes_next(&self, word: &str) -> bool {
        match word.strip_prefix('-') {
            Some(long) if long.starts_with('-') => {
                !long.contains('=') && !self.alone.contains(&&long[1..])
            }
            Some(short) => short
                .chars()
                .last()
                .is_some_and(|c| self.valued.contains(c)),
            None => false,
        }
    }
}

const fn options(
    flags: &'static str,
    valued: &'static str,
    long: &'static [&'static str],
    alone: &'static [&'static str],
) -> Options {
    Options {
        flags,
        valued,
        long,
        alone,
    }
}

/// The options of one reader.
pub(super) fn of(name: &str) -> Option<Options> {
    Some(match name {
        "ls" => options(
            "ABCFGHLOPRSTUWabcdefghiklmnopqrstuvwx1@",
            "",
            &["sort", "time"],
            &[
                "all",
                "almost-all",
                "color",
                "human-readable",
                "recursive",
                "reverse",
                "directory",
                "classify",
                "inode",
                "size",
            ],
        ),
        "cat" => options(
            "AbeEnstTuv",
            "",
            &[],
            &["number", "number-nonblank", "show-all", "squeeze-blank"],
        ),
        "head" => options("qv", "nc", &["lines", "bytes"], &["quiet", "verbose"]),
        "tail" => options(
            "qvfFr",
            "ncb",
            &["lines", "bytes"],
            &["follow", "quiet", "verbose"],
        ),
        "wc" => options(
            "lwcmL",
            "",
            &[],
            &["lines", "words", "bytes", "chars", "max-line-length"],
        ),
        "pwd" | "cd" => options("LP", "", &[], &[]),
        "which" => options("as", "", &[], &[]),
        "type" => options("afptP", "", &[], &[]),
        "stat" => options(
            "LlFnqrsxt",
            "fc",
            &["format", "printf"],
            &["dereference", "terse"],
        ),
        "du" => options(
            "shakcmgxHLPr",
            "d",
            &["max-depth", "exclude"],
            &[
                "summarize",
                "human-readable",
                "all",
                "total",
                "apparent-size",
            ],
        ),
        "df" => options(
            "hHkmgiPTalnb",
            "",
            &["type"],
            &["human-readable", "inodes", "total"],
        ),
        "grep" | "egrep" | "fgrep" => options(
            "abcEFGHhiIlLnoqrRsvwxzPUZT",
            "ABCemfd",
            &[
                "context",
                "after-context",
                "before-context",
                "max-count",
                "regexp",
                "file",
                "include",
                "exclude",
                "exclude-dir",
                "binary-files",
            ],
            &[
                "recursive",
                "ignore-case",
                "line-number",
                "files-with-matches",
                "files-without-match",
                "count",
                "only-matching",
                "word-regexp",
                "line-regexp",
                "invert-match",
                "extended-regexp",
                "fixed-strings",
                "perl-regexp",
                "basic-regexp",
                "quiet",
                "silent",
                "no-messages",
                "with-filename",
                "no-filename",
                "color",
                "colour",
                "null",
                "null-data",
                "text",
            ],
        ),
        "cut" => options(
            "nsz",
            "bcdf",
            &[
                "bytes",
                "characters",
                "delimiter",
                "fields",
                "output-delimiter",
            ],
            &["only-delimited", "complement"],
        ),
        "tr" => options(
            "cCdsuit",
            "",
            &[],
            &["delete", "squeeze-repeats", "complement", "truncate-set1"],
        ),
        "uniq" => options(
            "cdiu",
            "fsw",
            &[],
            &["count", "repeated", "unique", "ignore-case"],
        ),
        "nl" => options("p", "bdfhilnsvw", &[], &[]),
        "diff" => options(
            "abBcdeiNnqrstuwyEZ",
            "UCxXSW",
            &["unified", "context", "exclude"],
            &[
                "recursive",
                "brief",
                "ignore-all-space",
                "ignore-space-change",
                "ignore-blank-lines",
                "color",
                "side-by-side",
                "new-file",
            ],
        ),
        "cmp" => options(
            "bls",
            "ni",
            &[],
            &["silent", "quiet", "print-bytes", "verbose"],
        ),
        "basename" => options("az", "s", &["suffix"], &["multiple", "zero"]),
        "dirname" => options("z", "", &[], &["zero"]),
        "realpath" => options(
            "emqsLPz",
            "",
            &["relative-to"],
            &["canonicalize-existing", "no-symlinks"],
        ),
        "readlink" => options("femnqsvz", "", &[], &["canonicalize"]),
        "uname" => options("amnoprsv", "", &[], &["all"]),
        "whoami" => options("", "", &[], &[]),
        "id" => options("agGnruzP", "", &[], &["user", "group", "groups", "name"]),
        "jq" => options(
            "rjcnseSCMaR",
            "",
            &["arg", "argjson", "slurpfile", "rawfile", "indent"],
            &[
                "raw-output",
                "compact-output",
                "null-input",
                "slurp",
                "exit-status",
                "sort-keys",
                "raw-input",
                "tab",
                "join-output",
                "color-output",
                "monochrome-output",
            ],
        ),
        "shasum" => options(
            "btUpcqsw01",
            "a",
            &["algorithm"],
            &["check", "binary", "text"],
        ),
        "md5" => options("pqrtx", "s", &[], &[]),
        "seq" => options("w", "fst", &[], &[]),
        "file" => options(
            "bhiIkLNnrsv0",
            "",
            &[],
            &[
                "brief",
                "mime",
                "mime-type",
                "mime-encoding",
                "dereference",
                "no-dereference",
            ],
        ),
        "sort" => options(
            "bdfghiMnRrsuVzcCm",
            "ktS",
            &["field-separator", "key"],
            &[
                "reverse",
                "numeric-sort",
                "unique",
                "ignore-case",
                "human-numeric-sort",
                "version-sort",
                "stable",
                "check",
                "merge",
                "zero-terminated",
                "dictionary-order",
                "ignore-leading-blanks",
            ],
        ),
        "rg" => options(
            "iSsnNFwlcovqUHILu.",
            "gtTABCmerd",
            &[
                "glob",
                "type",
                "type-not",
                "context",
                "after-context",
                "before-context",
                "max-count",
                "max-depth",
                "color",
                "sort",
                "replace",
                "regexp",
            ],
            &[
                "files",
                "hidden",
                "no-ignore",
                "ignore-case",
                "smart-case",
                "case-sensitive",
                "line-number",
                "no-line-number",
                "fixed-strings",
                "word-regexp",
                "files-with-matches",
                "files-without-match",
                "count",
                "count-matches",
                "only-matching",
                "json",
                "heading",
                "no-heading",
                "multiline",
                "stats",
                "quiet",
                "invert-match",
                "follow",
            ],
        ),
        _ => return None,
    })
}

/// Options of the `git` subcommands that only read.
pub(crate) const GIT: Options = options(
    "sbvzpwqaMCRcetdromhiu",
    "nLSGUl",
    &[
        "since",
        "until",
        "author",
        "grep",
        "format",
        "date",
        "max-count",
        "skip",
        "unified",
    ],
    &[
        "short",
        "branch",
        "porcelain",
        "untracked-files",
        "ignored",
        "patch",
        "no-patch",
        "oneline",
        "stat",
        "shortstat",
        "numstat",
        "graph",
        "all",
        "decorate",
        "pretty",
        "follow",
        "name-only",
        "name-status",
        "reverse",
        "first-parent",
        "no-merges",
        "merges",
        "abbrev-commit",
        "abbrev",
        "cached",
        "staged",
        "exit-code",
        "quiet",
        "color",
        "no-color",
        "word-diff",
        "ignore-all-space",
        "show-toplevel",
        "abbrev-ref",
        "git-dir",
        "verify",
        "is-inside-work-tree",
        "others",
        "exclude-standard",
        "modified",
        "deleted",
        "stage",
        "tags",
        "always",
        "long",
        "dirty",
        "count",
        "is-ancestor",
        "no-index",
    ],
);
