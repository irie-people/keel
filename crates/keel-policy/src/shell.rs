//! Taking a shell command line apart far enough to hold each command in it to
//! the permission rules. This is not a shell: whatever it cannot follow for
//! certain it calls opaque, and an opaque line is never allowed by a rule.

/// How deep `bash -c '…'` and `$(…)` are followed.
const MAX_DEPTH: usize = 4;

/// One simple command of a line.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Part {
    /// The words, quotes removed, leading `NAME=value` settings and wrappers
    /// such as `env` and `timeout 5` left out.
    pub words: Vec<String>,
    /// Every word as it was written, wrappers and redirection targets included.
    pub all_words: Vec<String>,
    /// It writes a file by redirection (`>`, `>>`); `>/dev/null` and `2>&1` do not count.
    pub writes: bool,
}

impl Part {
    /// The command as rules match it: the words with one space between them.
    pub fn text(&self) -> String {
        self.words.join(" ")
    }
}

/// A command line taken apart.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Line {
    pub parts: Vec<Part>,
    /// Something in it cannot be judged from the text: a substitution, a
    /// here-document, a variable as the command, an unclosed quote.
    pub opaque: bool,
}

/// Take `command` apart.
pub fn analyse(command: &str) -> Line {
    let mut line = Line::default();
    walk(command, 0, &mut line);
    line
}

#[derive(Default)]
struct Word {
    text: String,
    started: bool,
}

struct Walker<'a> {
    line: &'a mut Line,
    part: Part,
    raw: Vec<String>,
    word: Word,
    /// The next word is a redirection's target: `Some(true)` when it is written.
    redirect: Option<bool>,
    depth: usize,
}

impl Walker<'_> {
    fn end_word(&mut self) {
        if !self.word.started {
            return;
        }
        let text = std::mem::take(&mut self.word.text);
        self.word.started = false;
        self.part.all_words.push(text.clone());
        match self.redirect.take() {
            Some(true) if text != "/dev/null" => self.part.writes = true,
            Some(_) => {}
            None => self.raw.push(text),
        }
    }

    fn end_part(&mut self) {
        self.end_word();
        self.redirect = None;
        let raw = std::mem::take(&mut self.raw);
        let mut part = std::mem::take(&mut self.part);
        if part.all_words.is_empty() {
            return;
        }
        part.words = unwrap_command(&raw);
        if let Some(script) = inline_script(&part.words) {
            walk(&script, self.depth + 1, self.line);
        }
        if part.words.first().is_some_and(|w| w.contains('$')) {
            self.line.opaque = true;
        }
        self.line.parts.push(part);
    }
}

fn walk(command: &str, depth: usize, line: &mut Line) {
    if depth > MAX_DEPTH {
        line.opaque = true;
        return;
    }
    let chars: Vec<char> = command.chars().collect();
    let mut w = Walker {
        line,
        part: Part::default(),
        raw: Vec::new(),
        word: Word::default(),
        redirect: None,
        depth,
    };
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        match c {
            '\\' => {
                // A backslash before a newline joins the lines.
                if next != Some('\n')
                    && let Some(n) = next
                {
                    w.word.text.push(n);
                    w.word.started = true;
                }
                i += 1;
            }
            '\'' => {
                w.word.started = true;
                match chars[i + 1..].iter().position(|&x| x == '\'') {
                    Some(end) => {
                        w.word.text.extend(&chars[i + 1..i + 1 + end]);
                        i += end + 1;
                    }
                    None => {
                        w.line.opaque = true;
                        w.word.text.extend(&chars[i + 1..]);
                        i = chars.len();
                    }
                }
            }
            '"' => {
                w.word.started = true;
                i += 1;
                let mut closed = false;
                while i < chars.len() {
                    match chars[i] {
                        '"' => {
                            closed = true;
                            break;
                        }
                        '\\' if matches!(chars.get(i + 1), Some('"' | '\\' | '$' | '`')) => {
                            w.word.text.push(chars[i + 1]);
                            i += 1;
                        }
                        '`' => i = substitution(&chars, i, '`', &mut w),
                        '$' if chars.get(i + 1) == Some(&'(') => {
                            i = substitution(&chars, i + 1, '(', &mut w);
                        }
                        other => w.word.text.push(other),
                    }
                    i += 1;
                }
                if !closed {
                    w.line.opaque = true;
                }
            }
            '`' => i = substitution(&chars, i, '`', &mut w),
            '$' if next == Some('(') => i = substitution(&chars, i + 1, '(', &mut w),
            '$' if next == Some('\'') => {
                // $'…' can spell any character in escapes.
                w.line.opaque = true;
            }
            '<' | '>' if next == Some('(') => i = substitution(&chars, i + 1, '(', &mut w),
            '#' if !w.word.started => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
                continue;
            }
            '>' | '<' => {
                // `2>` and `&>`: the digits before are the descriptor, not a word.
                if w.word.started && w.word.text.chars().all(|d| d.is_ascii_digit()) {
                    w.word = Word::default();
                } else {
                    w.end_word();
                }
                if c == '<' && next == Some('<') {
                    w.line.opaque = true;
                }
                while matches!(chars.get(i + 1), Some('>' | '<' | '|')) {
                    i += 1;
                }
                if chars.get(i + 1) == Some(&'&') {
                    // 2>&1 and >&2 name a descriptor; >&file writes a file.
                    i += 1;
                    let fd = matches!(chars.get(i + 1), Some(d) if d.is_ascii_digit() || *d == '-');
                    w.redirect = Some(c == '>' && !fd);
                } else {
                    w.redirect = Some(c == '>');
                }
            }
            '&' if next == Some('>') => w.end_word(),
            '&' | '|' | ';' | '\n' | '(' | ')' => w.end_part(),
            '{' | '}' if !w.word.started && next.is_none_or(char::is_whitespace) => w.end_part(),
            c if c.is_whitespace() => w.end_word(),
            c => {
                w.word.text.push(c);
                w.word.started = true;
            }
        }
        i += 1;
    }
    w.end_part();
}

/// A substitution whose opening mark is at `open`: its commands are judged as
/// parts of the line too, and the line is opaque. Returns the closing mark's index.
fn substitution(chars: &[char], open: usize, mark: char, w: &mut Walker<'_>) -> usize {
    w.line.opaque = true;
    w.word.started = true;
    let mut depth = 0usize;
    let mut end = chars.len();
    for (i, &c) in chars.iter().enumerate().skip(open) {
        match (mark, c) {
            ('`', '`') if i > open => {
                end = i;
                break;
            }
            ('(', '(') => depth += 1,
            ('(', ')') => {
                depth -= 1;
                if depth == 0 {
                    end = i;
                    break;
                }
            }
            _ => {}
        }
    }
    let inner: String = chars[(open + 1).min(end)..end].iter().collect();
    walk(&inner, w.depth + 1, w.line);
    end
}

fn is_setting(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty()
            && !name.starts_with(|c: char| c.is_ascii_digit())
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// The command under its wrappers: `FOO=1 sudo -n timeout 5 git push` is `git push`.
fn unwrap_command(words: &[String]) -> Vec<String> {
    let mut rest = words;
    loop {
        while rest.first().is_some_and(|w| is_setting(w)) {
            rest = &rest[1..];
        }
        let Some(first) = rest.first() else {
            return Vec::new();
        };
        let name = first.rsplit('/').next().unwrap_or(first);
        // The wrapper's options that take a value of their own, and how many
        // plain words it takes before the command.
        let (valued, plain): (&[&str], usize) = match name {
            "sudo" | "doas" => (&["-u", "-g", "-h", "-p", "-C", "-T"], 0),
            "env" => (&["-u", "-C", "-S", "-P"], 0),
            "nice" => (&["-n"], 0),
            "timeout" | "gtimeout" => (&["-s", "-k", "--signal", "--kill-after"], 1),
            "xargs" => (&["-I", "-n", "-P", "-L", "-s", "-E", "-d", "-J", "-R"], 0),
            "command" | "builtin" | "exec" | "nohup" | "time" | "caffeinate" | "stdbuf"
            | "then" | "do" | "else" | "if" | "while" | "until" | "!" => (&[], 0),
            _ => {
                let mut out = rest.to_vec();
                out[0] = name.to_string();
                return out;
            }
        };
        rest = &rest[1..];
        while let Some(w) = rest.first() {
            if !w.starts_with('-') || w == "-" {
                break;
            }
            let skip = 1 + usize::from(valued.contains(&w.as_str()));
            rest = &rest[skip.min(rest.len())..];
        }
        rest = &rest[plain.min(rest.len())..];
    }
}

/// The script of `bash -c '…'` and `eval …`.
fn inline_script(words: &[String]) -> Option<String> {
    let name = words.first()?.as_str();
    match name {
        "eval" => Some(words[1..].join(" ")),
        "sh" | "bash" | "zsh" | "dash" | "ksh" | "fish" => {
            let at = words
                .iter()
                .position(|w| w.starts_with('-') && !w.starts_with("--") && w.ends_with('c'))?;
            words.get(at + 1).cloned()
        }
        _ => None,
    }
}

/// Commands that only read, whatever their arguments.
const READERS: &[&str] = &[
    "ls", "cat", "head", "tail", "wc", "pwd", "echo", "printf", "which", "type", "file", "stat",
    "du", "df", "grep", "egrep", "fgrep", "cut", "tr", "uniq", "nl", "diff", "cmp", "basename",
    "dirname", "realpath", "readlink", "date", "uname", "whoami", "id", "true", "false", "test",
    "[", "jq", "shasum", "md5", "cd", "seq",
];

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
        // Only settings (`FOO=1`): nothing runs.
        return true;
    };
    // `PATH=. ls` runs another ls, and a wrapper such as sudo or xargs adds
    // powers of its own: only the bare command counts.
    if part.all_words.first() != part.words.first() {
        return false;
    }
    let args = &part.words[1..];
    match name {
        "git" => {
            args.first()
                .is_some_and(|s| GIT_READERS.contains(&s.as_str()))
                && !args.iter().any(|a| {
                    a.starts_with("--output") || a.starts_with("--ext-diff") || a == "--textconv"
                })
        }
        "find" => !args.iter().any(|a| {
            ["-exec", "-ok", "-delete", "-fprint", "-fls"]
                .iter()
                .any(|bad| a.starts_with(bad))
        }),
        "rg" => !args
            .iter()
            .any(|a| a.starts_with("--pre") || a.starts_with("--hostname-bin")),
        "sort" => !args.iter().any(|a| {
            a.starts_with("-o") || a.starts_with("--output") || a.starts_with("--compress")
        }),
        // `date -s` and `date 0101…` set the clock.
        "date" => args.iter().all(|a| a.starts_with('+') || a == "-u"),
        _ => READERS.contains(&name),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(command: &str) -> Vec<String> {
        analyse(command).parts.iter().map(Part::text).collect()
    }

    #[test]
    fn splits_every_joint() {
        assert_eq!(
            texts("cd src && cargo test | tail -5; echo done & ls || pwd\nwc -l x"),
            [
                "cd src",
                "cargo test",
                "tail -5",
                "echo done",
                "ls",
                "pwd",
                "wc -l x"
            ]
        );
        assert_eq!(texts("(cd a; rm b)"), ["cd a", "rm b"]);
        assert_eq!(texts("{ rm b; }"), ["rm b"]);
    }

    #[test]
    fn quotes_hide_joints_and_join_words() {
        assert_eq!(texts("echo 'a && b' \"c; d\""), ["echo a && b c; d"]);
        assert_eq!(texts(r#"g"i"t pu\sh"#), ["git push"]);
        assert!(analyse("echo 'open").opaque);
        assert!(analyse("echo \"open").opaque);
    }

    #[test]
    fn substitutions_are_judged_and_opaque() {
        for c in [
            "echo $(rm -rf x)",
            "echo \"$(rm -rf x)\"",
            "echo `rm -rf x`",
            "diff <(rm -rf x) y",
        ] {
            let line = analyse(c);
            assert!(line.opaque, "{c}");
            assert!(line.parts.iter().any(|p| p.text() == "rm -rf x"), "{c}");
        }
        assert!(!analyse("echo $HOME").opaque);
        assert!(analyse("$CMD now").opaque);
        assert!(analyse("cat <<EOF\nhi\nEOF").opaque);
        assert!(analyse("$'\\x72m' x").opaque);
    }

    #[test]
    fn wrappers_come_off() {
        for c in [
            "FOO=1 git push",
            "sudo -n -u alice git push",
            "env A=b git push",
            "timeout -k 3 5 git push",
            "nice -n 10 nohup git push",
            "/usr/bin/git push",
            "if git push; then true; fi",
        ] {
            assert_eq!(texts(c)[0], "git push", "{c}");
        }
        assert!(texts("bash -lc 'cd x && git push'").contains(&"git push".to_string()));
        assert!(texts("eval git push").contains(&"git push".to_string()));
    }

    #[test]
    fn redirections_that_write_are_seen() {
        assert!(analyse("echo x > out.txt").parts[0].writes);
        assert!(analyse("echo x >>out.txt").parts[0].writes);
        assert!(analyse("make &> log").parts.iter().any(|p| p.writes));
        assert!(!analyse("make 2>&1").parts[0].writes);
        assert!(!analyse("ls missing 2>/dev/null").parts[0].writes);
        assert!(!analyse("wc -l < in.txt").parts[0].writes);
        assert_eq!(analyse("ls 2>/dev/null").parts[0].text(), "ls");
        assert!(
            analyse("cat < in.txt").parts[0]
                .all_words
                .contains(&"in.txt".to_string())
        );
    }

    #[test]
    fn readers_are_told_from_the_rest() {
        for c in [
            "ls -la src",
            "git status -sb && git log --oneline -5 | head -3",
            "grep -rn foo . 2>/dev/null",
            "find . -name '*.rs'",
        ] {
            assert!(only_reads(&analyse(c)), "{c}");
        }
        for c in [
            "",
            "rm x",
            "ls > files.txt",
            "find . -delete",
            "find . -execdir rm {} +",
            "git push",
            "git diff --output=x",
            "cat $(ls)",
            "sort -o x x",
            "PATH=. ls",
            "sudo cat x",
            "ls | xargs rm",
            "ls | xargs cat",
            "date -s tomorrow",
        ] {
            assert!(!only_reads(&analyse(c)), "{c}");
        }
    }
}
