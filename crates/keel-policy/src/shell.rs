//! Taking a shell command line apart far enough to hold each command in it to
//! the permission rules. This is not a shell, so it fails closed: what it does
//! not positively understand makes the line opaque. An opaque line never only
//! reads and is never allowed by a rule, while deny and ask rules look for
//! their commands anywhere in its text.

pub(crate) mod options;
pub(crate) mod readers;
mod text;

pub use readers::{only_reads, part_reads};
use text::{anywhere, join_lines};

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
    /// A word holds a wildcard, a brace or a `$` the shell will expand, so the
    /// words here are not the words the command is given.
    pub loose: bool,
    /// Its input may come from a pipe or a `<`.
    pub fed: bool,
    /// `&&` follows it: what comes next runs only if it worked.
    pub and_next: bool,
    /// It is a redirection with no command and no setting.
    pub redirects_only: bool,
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
    /// Something in it cannot be judged from the text.
    pub opaque: bool,
    /// For an opaque line, every command that might be anywhere in it. Only
    /// deny and ask rules look here: matching too much is safe for them.
    pub found: Vec<Part>,
}

/// Take `command` apart.
pub fn analyse(command: &str) -> Line {
    let mut line = Line::default();
    let joined = join_lines(command);
    // A backslash at a line end does not join inside a comment, and telling
    // comments from the rest is the walk's own work: with both, give up.
    line.opaque = command.contains("\\\n") && command.contains('#');
    walk(&joined, 0, false, &mut line);
    if line.opaque {
        line.found = anywhere(&joined);
    }
    line
}

#[derive(Default)]
struct Word {
    text: String,
    started: bool,
    loose: bool,
    quoted: bool,
}

/// What the next word is to a redirection before it.
#[derive(Clone, Copy)]
enum Redirect {
    Read,
    Write,
    /// After `>&`: a descriptor, or else a file that is written.
    Copy,
    /// After `<&`: a descriptor and nothing else.
    CopyIn,
}

struct Walker<'a> {
    line: &'a mut Line,
    part: Part,
    raw: Vec<String>,
    word: Word,
    redirect: Option<Redirect>,
    depth: usize,
    /// A pipe leads into the next command.
    piped: bool,
    /// A group or a compound command, whose input reaches all inside it.
    grouped: bool,
}

impl Walker<'_> {
    fn end_word(&mut self) {
        if !self.word.started {
            return;
        }
        let word = std::mem::take(&mut self.word);
        let text = word.text;
        self.part.all_words.push(text.clone());
        let Some(redirect) = self.redirect.take() else {
            // `[` alone is the test command, not the start of a wildcard.
            self.part.loose |= word.loose && text != "[";
            self.raw.push(text);
            return;
        };
        // A name the shell makes up, or one that is a connection and no file.
        let network = text.starts_with("/dev/tcp/") || text.starts_with("/dev/udp/");
        self.line.opaque |= word.loose || network;
        let descriptor = text == "-" || text.chars().all(|c| c.is_ascii_digit());
        let writes = match redirect {
            Redirect::Read => false,
            Redirect::Write => true,
            Redirect::Copy => !descriptor,
            Redirect::CopyIn => {
                self.line.opaque |= !descriptor;
                false
            }
        };
        self.part.writes |= writes && text != "/dev/null";
    }

    fn end_part(&mut self) {
        self.end_word();
        // A redirection with no target: the walk has lost its place.
        self.line.opaque |= self.redirect.take().is_some();
        let raw = std::mem::take(&mut self.raw);
        let mut part = std::mem::take(&mut self.part);
        if part.all_words.is_empty() {
            return;
        }
        part.fed |= std::mem::take(&mut self.piped);
        part.words = unwrap_command(&raw);
        part.redirects_only = raw.is_empty();
        if let Some(script) = inline_script(&part.words) {
            walk(&script, self.depth + 1, part.fed, self.line);
        }
        if let Some(first) = part.words.first() {
            let first = first.as_str();
            // A command named by a variable, and the constructs whose words
            // set variables or are not commands at all.
            self.line.opaque |= first.contains('$')
                || matches!(
                    first,
                    "[[" | "case" | "coproc" | "for" | "function" | "select"
                );
        }
        self.grouped |= raw.first().is_some_and(|w| {
            matches!(
                w.as_str(),
                "if" | "while" | "until" | "for" | "case" | "done" | "fi" | "esac" | "exec"
            )
        });
        self.line.parts.push(part);
    }

    /// A `$` that is not a substitution.
    fn dollar(&mut self, rest: &[char], quoted: bool) {
        match rest.first() {
            // `$[…]` is arithmetic, which can set a variable.
            Some('[') => self.line.opaque = true,
            // `$'…'` and `$"…"` spell words in ways of their own.
            Some('\'' | '"') if !quoted => self.line.opaque = true,
            // Only `${NAME}`: the other forms can assign or run.
            Some('{') => {
                let name = rest[1..]
                    .iter()
                    .take_while(|c| c.is_ascii_alphanumeric() || **c == '_')
                    .count();
                self.line.opaque |= name == 0 || rest.get(1 + name) != Some(&'}');
            }
            _ => {}
        }
        self.word.text.push('$');
        self.word.started = true;
        self.word.loose = true;
    }

    /// A redirection starting at `at`; returns the index of its last mark.
    fn redirection(&mut self, chars: &[char], at: usize) -> usize {
        let word = &self.word;
        if word.started && !word.quoted && word.text.chars().all(|c| c.is_ascii_digit()) {
            // `2>`: the digits are the descriptor, not a word.
            self.word = Word::default();
        } else {
            // `{NAME}>file` sets NAME to the descriptor it opens.
            self.line.opaque |= word.started && word.text.starts_with('{');
            self.end_word();
        }
        self.line.opaque |= self.redirect.is_some();
        let mut i = at;
        while matches!(chars.get(i + 1), Some('>' | '<' | '|')) {
            i += 1;
        }
        let mark: String = chars[at..=i].iter().collect();
        let mut redirect = match mark.as_str() {
            "<" => Redirect::Read,
            ">" | ">>" | ">|" | "<>" => Redirect::Write,
            // A here-document, a here-string or no redirection keel knows.
            _ => {
                self.line.opaque = true;
                Redirect::Write
            }
        };
        self.part.fed |= mark.starts_with('<');
        if chars.get(i + 1) == Some(&'&') {
            i += 1;
            redirect = match mark.as_str() {
                ">" => Redirect::Copy,
                "<" => Redirect::CopyIn,
                _ => {
                    self.line.opaque = true;
                    Redirect::Write
                }
            };
        }
        self.redirect = Some(redirect);
        i
    }

    /// Whether a command may start here, so that `{` or `}` is its own mark.
    fn at_start(&self) -> bool {
        !self.word.started && self.part.all_words.is_empty() && self.redirect.is_none()
    }
}

fn walk(command: &str, depth: usize, fed: bool, line: &mut Line) {
    if depth > MAX_DEPTH {
        line.opaque = true;
        return;
    }
    let first = line.parts.len();
    let chars: Vec<char> = command.chars().collect();
    let mut w = Walker {
        line,
        part: Part::default(),
        raw: Vec::new(),
        word: Word::default(),
        redirect: None,
        depth,
        piped: fed,
        grouped: false,
    };
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        match c {
            '\\' => {
                match next {
                    // Left only where the lines could not be joined.
                    Some('\n') | None => w.line.opaque = true,
                    Some(n) => {
                        w.word.text.push(n);
                        w.word.started = true;
                        w.word.quoted = true;
                    }
                }
                i += 1;
            }
            '\'' => {
                w.word.started = true;
                w.word.quoted = true;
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
                w.word.quoted = true;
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
                        '\\' if chars.get(i + 1) == Some(&'\n') => w.line.opaque = true,
                        '`' => i = substitution(&chars, i, '`', &mut w),
                        '$' if chars.get(i + 1) == Some(&'(') => {
                            i = substitution(&chars, i + 1, '(', &mut w);
                        }
                        '$' => w.dollar(&chars[i + 1..], true),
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
            '$' => w.dollar(&chars[i + 1..], false),
            '<' | '>' if next == Some('(') => i = substitution(&chars, i + 1, '(', &mut w),
            '#' if !w.word.started => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
                continue;
            }
            '>' | '<' => i = w.redirection(&chars, i),
            '&' if next == Some('>') => w.end_word(),
            '&' if next == Some('&') => {
                w.end_word();
                w.part.and_next = true;
                w.end_part();
                i += 1;
            }
            '|' => {
                w.end_part();
                // `||` waits for the other command; `|` and `|&` feed the next.
                w.piped = next != Some('|');
                i += usize::from(matches!(next, Some('|' | '&')));
            }
            '(' => {
                // `((…))` is arithmetic, and `()` after a word defines a
                // function: neither is a group of commands.
                w.line.opaque |= next == Some('(') || w.word.started || !w.raw.is_empty();
                w.grouped = true;
                w.end_part();
            }
            '&' | ';' | '\n' | ')' => w.end_part(),
            '{' | '}' if !w.word.started && next.is_none_or(|n| is_blank(n) || n == ';') => {
                if w.at_start() {
                    w.grouped |= c == '{';
                } else {
                    // A word to the shell here, or a brace after `then`.
                    w.line.opaque = true;
                    w.word.text.push(c);
                    w.word.started = true;
                }
            }
            ' ' | '\t' => w.end_word(),
            c => {
                // Any other blank is a letter to the shell, though it looks like
                // a space: what the line does cannot be read off it.
                w.line.opaque |= c.is_whitespace() || c.is_control();
                w.word.loose |= matches!(c, '*' | '?' | '[' | '{');
                w.word.text.push(c);
                w.word.started = true;
            }
        }
        i += 1;
    }
    w.end_part();
    let grouped = w.grouped;
    // A `<` or a pipe may stand before a group or after it: with both in one
    // line, take every command of it as fed.
    let parts = &mut line.parts[first..];
    if grouped && parts.iter().any(|p| p.fed) {
        parts.iter_mut().for_each(|p| p.fed = true);
    }
}

/// A substitution whose opening mark is at `open`: its commands are judged as
/// parts of the line too, and the line is opaque. Returns the closing mark's index.
fn substitution(chars: &[char], open: usize, mark: char, w: &mut Walker<'_>) -> usize {
    w.line.opaque = true;
    w.word.started = true;
    let mut depth = 0usize;
    let mut end = chars.len();
    // The quote the scan is inside: a bracket there closes nothing.
    let mut quote = None;
    let mut i = open;
    while i < chars.len() {
        let c = chars[i];
        match (mark, quote, c) {
            (_, Some('\''), '\'') | (_, Some('"'), '"') => quote = None,
            (_, Some('\''), _) => {}
            (_, _, '\\') => i += 1,
            (_, Some(_), _) => {}
            ('`', None, '`') if i > open => {
                end = i;
                break;
            }
            ('(', None, '\'' | '"') => quote = Some(c),
            ('(', None, '(') => depth += 1,
            ('(', None, ')') => {
                depth -= 1;
                if depth == 0 {
                    end = i;
                    break;
                }
            }
            _ => {}
        }
        i += 1;
    }
    let inner: String = chars[(open + 1).min(end)..end].iter().collect();
    walk(&inner, w.depth + 1, false, w.line);
    end
}

fn is_blank(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n')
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
            "sudo" | "doas" => (
                &["-u", "-g", "-h", "-p", "-C", "-T", "--user", "--group"],
                0,
            ),
            "env" => (&["-u", "-C", "-S", "-P", "--unset", "--chdir"], 0),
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
            let skip = 1 + usize::from(takes_next(w, valued));
            rest = &rest[skip.min(rest.len())..];
        }
        rest = &rest[plain.min(rest.len())..];
    }
}

/// Whether a wrapper's option `word` takes the word after it: listed as it
/// stands, or a cluster whose first letter with a value is its last.
fn takes_next(word: &str, valued: &[&str]) -> bool {
    if valued.contains(&word) {
        return true;
    }
    let Some(cluster) = word.strip_prefix('-').filter(|c| !c.starts_with('-')) else {
        return false;
    };
    let with_value = |c: char| valued.iter().any(|v| v.len() == 2 && v.ends_with(c));
    cluster
        .find(with_value)
        .is_some_and(|at| at + 1 == cluster.len())
}

/// The script of `bash -c '…'` and `eval …`.
fn inline_script(words: &[String]) -> Option<String> {
    let name = words.first()?.as_str();
    match name {
        "eval" => Some(words[1..].join(" ")),
        "sh" | "bash" | "zsh" | "dash" | "ksh" | "fish" => {
            let at = words
                .iter()
                .position(|w| w.starts_with('-') && !w.starts_with("--") && w.contains('c'))?;
            // More options may follow, and `--`, before the script itself.
            let mut rest = words[at + 1..].iter();
            while let Some(word) = rest.next() {
                if matches!(word.as_str(), "-o" | "+o" | "-O" | "+O") {
                    rest.next();
                } else if !word.starts_with(['-', '+']) {
                    return Some(word.clone());
                }
            }
            None
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests;
