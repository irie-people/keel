//! The project's ignore rules: reading them, and what they say of a path.
//!
//! keel reads them itself, as gitignore(5) describes them, so that git need not
//! look at the project. Each line is first written anew as a glob that says no
//! more than git takes the line to say, and then matched by the `ignore` crate.

use crate::error::Error;
use crate::files::{Rel, SMALL, is_absent, read_small};
use crate::folder::{Folder, Kind};
use crate::project::{git_dirs, top_of};
use ignore::Match;
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::Arc;

/// Rules that are there and cannot be read. Without them nobody can say what
/// the project wants left out.
#[derive(Debug)]
pub(crate) struct Closed;

/// The rules of one file.
#[derive(Debug)]
struct Layer {
    /// How much of a path leads to the folder the file is in.
    above: usize,
    globs: Gitignore,
}

/// All rules that count in one folder, the nearest last.
#[derive(Clone, Debug, Default)]
pub(crate) struct Rules {
    layers: Arc<Vec<Arc<Layer>>>,
    /// Whether names in the project differ by more than case.
    folds: bool,
}

impl Rules {
    /// These, with those of the file `text` in the folder `at`.
    pub fn with(&self, text: &[u8], at: &[u8]) -> Result<Self, Closed> {
        let mut all = GitignoreBuilder::new("");
        let text = text.strip_prefix(b"\xef\xbb\xbf").unwrap_or(text);
        for line in text.split(|b| *b == b'\n') {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            // One that git could not match with anything adds nothing.
            if let Some(rule) = rule(line, self.folds) {
                // Nor does one that the crate refuses.
                let _ = all.allow_unclosed_class(false).add_line(None, &rule);
            }
        }
        let globs = all.build().map_err(|_| Closed)?;
        if globs.is_empty() {
            return Ok(self.clone());
        }
        let mut layers = Vec::clone(&self.layers);
        layers.push(Arc::new(Layer {
            above: at.len(),
            globs,
        }));
        Ok(Self {
            layers: Arc::new(layers),
            folds: self.folds,
        })
    }

    /// Whether `path` is ignored, for one whose folder is not. The nearest file
    /// with a word about it decides, and in that file the last such line.
    pub fn ignore(&self, path: &[u8], is_folder: bool) -> bool {
        for layer in self.layers.iter().rev() {
            let path = path.get(layer.above..).unwrap_or_default();
            let path = Path::new(std::ffi::OsStr::from_bytes(path));
            match layer.globs.matched(path, is_folder) {
                Match::None => {}
                Match::Ignore(_) => return true,
                Match::Whitelist(_) => return false,
            }
        }
        false
    }

    /// A name of the disk's as the rules are asked about it.
    pub fn seen(&self, name: &[u8]) -> Rel {
        let mut name = composed(name);
        if self.folds {
            name.make_ascii_lowercase();
        }
        name
    }
}

/// A name in the form in which macOS's git compares it. Its table knows no
/// character beyond U+FFFF, and leaves a name with one as it is; and it puts
/// characters together but replaces none by another.
#[cfg(target_os = "macos")]
fn composed(name: &[u8]) -> Rel {
    let nfc = icu_normalizer::ComposingNormalizerBorrowed::new_nfc();
    let text = match std::str::from_utf8(name) {
        Ok(text) if !text.is_ascii() && text.chars().all(|c| c <= '\u{ffff}') => text,
        _ => return name.to_vec(),
    };
    let mut out = String::new();
    let mut start = 0;
    for (at, c) in text.char_indices() {
        let one = &text[at..at + c.len_utf8()];
        if nfc.normalize(one) != one {
            out.push_str(&nfc.normalize(&text[start..at]));
            out.push(c);
            start = at + c.len_utf8();
        }
    }
    out.push_str(&nfc.normalize(&text[start..]));
    out.into_bytes()
}

#[cfg(not(target_os = "macos"))]
fn composed(name: &[u8]) -> Rel {
    name.to_vec()
}

/// The text of a folder's own `.gitignore`. git reads none from a link or a
/// folder, and goes on.
pub(crate) fn text_in(at: &Folder) -> io::Result<Vec<u8>> {
    let name = b".gitignore";
    let file = match at.look(name) {
        Ok(l) if l.kind == Kind::File => at.read(name),
        Ok(l) if l.kind == Kind::Other => Err(io::Error::other("rules that are no file")),
        Ok(_) => return Ok(Vec::new()),
        Err(e) => Err(e),
    };
    let file = match file {
        Err(e) if is_absent(e.kind()) => return Ok(Vec::new()),
        other => other?,
    };
    let mut text = Vec::new();
    file.take(SMALL + 1).read_to_end(&mut text)?;
    if text.len() as u64 > SMALL {
        return Err(io::Error::other("a rules file that is too large"));
    }
    Ok(text)
}

/// The project's private rules, `info/exclude` of the repository it shares.
fn private(top: &Path) -> Result<Vec<u8>, Closed> {
    let mut dirs = git_dirs(top).map_err(|_| Closed)?;
    let Some(git) = dirs.pop() else {
        return Ok(Vec::new());
    };
    let file = git.join("info/exclude");
    match read_small(&file) {
        Ok(Some(text)) => Ok(text),
        // A pipe there may hold rules that nobody could read.
        Ok(None) if file.metadata().is_ok_and(|m| !m.is_dir()) => Err(Closed),
        Ok(None) => Ok(Vec::new()),
        Err(_) => Err(Closed),
    }
}

/// The rules from above `root`, and the way from the project's top to it, as
/// the rules are asked about it. The root's own `.gitignore` is not among them.
///
/// A folder that its own project ignores (a scratch folder, or a home folder
/// whose repository ignores all but a few files) is on its own: by those rules
/// every file in it would be left out.
pub(crate) fn above(root: &Path, folds: bool) -> Result<(Rules, Rel), Closed> {
    let none = Rules {
        folds,
        ..Rules::default()
    };
    let Some(top) = top_of(root) else {
        return Ok((none, Rel::new()));
    };
    let mut rules = none.with(&private(top)?, b"")?;
    let (mut dir, mut way) = (top.to_path_buf(), Rel::new());
    for part in root.strip_prefix(top).unwrap_or(Path::new("")) {
        let at = Folder::open(&dir).map_err(|_| Closed)?;
        rules = rules.with(&text_in(&at).map_err(|_| Closed)?, &way)?;
        way.extend(rules.seen(part.as_bytes()));
        if rules.ignore(&way, true) {
            return Ok((none, Rel::new()));
        }
        way.push(b'/');
        dir.push(part);
    }
    Ok((rules, way))
}

impl From<Closed> for Error {
    fn from(_: Closed) -> Self {
        Error::Io(
            "the project's ignore rules (.gitignore or .git/info/exclude) cannot be read".into(),
        )
    }
}

/// A line written as the crate understands it, with `!`, a leading slash that
/// binds it to its folder, and a trailing one for folders only; `None` when git
/// would match nothing with it, as with an empty part between two slashes: no
/// path has one. With `folds`, for paths in small letters.
fn rule(line: &[u8], folds: bool) -> Option<String> {
    let line = std::str::from_utf8(line).ok()?;
    // git takes a line for a C string.
    let line = without_spaces(line.split('\0').next()?);
    if line.starts_with('#') {
        return None;
    }
    let (not, line) = line.strip_prefix('!').map_or(("", line), |l| ("!", l));
    let (inner, end) = line.strip_suffix('/').map_or((line, ""), |l| (l, "/"));
    if inner.is_empty() {
        return None;
    }
    // Any slash but the last one binds a pattern, wherever it stands.
    let is_bound = inner.contains('/');
    let pattern = inner.strip_prefix('/').unwrap_or(inner);
    let deep = if is_bound { "" } else { "**/" };
    let glob = glob(pattern, is_bound, folds)?;
    (!glob.is_empty() && !glob.ends_with('/')).then(|| format!("{not}/{deep}{glob}{end}"))
}

/// Without the spaces at the end that no backslash keeps.
fn without_spaces(line: &str) -> &str {
    let mut end = 0;
    let mut is_escaped = false;
    for (at, c) in line.char_indices() {
        if c != ' ' || is_escaped {
            end = at + c.len_utf8();
        }
        is_escaped = c == '\\' && !is_escaped;
    }
    &line[..end]
}

fn glob(pattern: &str, is_bound: bool, folds: bool) -> Option<String> {
    let mut out = String::new();
    let mut rest = pattern;
    while let Some(c) = rest.chars().next() {
        let before = pattern[..pattern.len() - rest.len()].chars().next_back();
        rest = &rest[c.len_utf8()..];
        // One behind a backslash is a slash as well.
        let is_slash = c == '/' || c == '\\' && rest.starts_with('/');
        if is_slash && before.is_none_or(|b| b == '/') {
            return None;
        }
        match c {
            '*' => {
                let after = rest.trim_start_matches('*');
                // Only as a whole part of a path do more stars than one go
                // deeper than one star does.
                let is_many =
                    is_bound && after.len() < rest.len() && before.is_none_or(|b| b == '/');
                out.push_str(match after.as_bytes() {
                    [] | [b'/', ..] if is_many => "**",
                    // With its slash escaped, that is one folder at least.
                    [b'\\', b'/', ..] if is_many => "**/*",
                    _ => "*",
                });
                rest = after;
            }
            '?' => out.push('?'),
            '[' => rest = class(rest, folds, &mut out)?,
            '\\' => {
                // The letter as it stands: git does not make it small, though
                // it does the path's.
                let next = rest.chars().next()?;
                literal(next, &mut out);
                rest = &rest[next.len_utf8()..];
            }
            _ if folds => literal(c.to_ascii_lowercase(), &mut out),
            _ => literal(c, &mut out),
        }
    }
    Some(out)
}

fn literal(c: char, out: &mut String) {
    // A brace, for one, means more to the crate than to git, and it would take
    // away a space at the end.
    if c == ' ' || c.is_ascii_punctuation() && c != '/' {
        out.push('\\');
    }
    out.push(c);
}

/// The characters a `[...]` stands for.
struct Class {
    ascii: [bool; 128],
    /// Others, which git and the crate both take byte by byte.
    beyond: String,
}

impl Class {
    fn add(&mut self, from: char, to: char, folds: bool) {
        if !from.is_ascii() {
            self.beyond.push(from);
            if from < to {
                self.beyond.extend(['-', to]);
            }
            return;
        }
        if !to.is_ascii() {
            self.beyond.extend(['\x7f', '-', to]);
            return self.add(from, '\x7f', folds);
        }
        // Of a range the wrong way around only its start is left.
        self.ascii[from as usize] = true;
        for c in from..=to {
            self.ascii[c as usize] = true;
            // git asks a range about both, but one letter only as it stands.
            if folds && from != to {
                self.ascii[c.to_ascii_lowercase() as usize] = true;
            }
        }
    }

    fn write(&self, is_not: bool, out: &mut String) {
        let has = |c: char| self.ascii[c as usize];
        out.push_str(if is_not { "[^" } else { "[" });
        // `]` can only stand first; and a slash, which is never matched, keeps
        // a `^` from being that.
        out.push(if has(']') { ']' } else { '/' });
        for c in ('\0'..='\x7f').filter(|c| has(*c) && !matches!(c, ']' | '[' | '-')) {
            out.push(c);
        }
        out.push_str(&self.beyond);
        out.extend(['[', '-'].iter().filter(|c| has(**c)));
        out.push(']');
    }
}

/// Write the class that `rest` goes on with after its `[`; what is left then.
/// `None` for one that does not end, with which git matches nothing.
fn class<'a>(mut rest: &'a str, folds: bool, out: &mut String) -> Option<&'a str> {
    let mut all = Class {
        ascii: [false; 128],
        beyond: String::new(),
    };
    let is_not = rest.starts_with(['!', '^']);
    if is_not {
        rest = &rest[1..];
    }
    let mut is_first = true;
    loop {
        if rest.starts_with(']') && !is_first {
            all.write(is_not, out);
            return Some(&rest[1..]);
        }
        is_first = false;
        if let Some(inner) = rest.strip_prefix("[:") {
            let (name, after) = inner.split_once(']')?;
            if let Some(name) = name.strip_suffix(':') {
                let is = named(name, folds)?;
                for n in 0..128u8 {
                    all.ascii[usize::from(n)] |= is(&n);
                }
                rest = after;
                continue;
            }
        }
        let from = next(&mut rest)?;
        let mut to = from;
        if let Some(mut after) = rest.strip_prefix('-')
            && !after.starts_with(']')
        {
            to = next(&mut after)?;
            rest = after;
        }
        all.add(from, to, folds);
    }
}

/// The next character of a class, which a backslash may stand before.
fn next(rest: &mut &str) -> Option<char> {
    let inner = rest.strip_prefix('\\').unwrap_or(rest);
    let c = inner.chars().next()?;
    *rest = &inner[c.len_utf8()..];
    Some(c)
}

fn named(name: &str, folds: bool) -> Option<fn(&u8) -> bool> {
    Some(match name {
        "alnum" => u8::is_ascii_alphanumeric,
        "alpha" => u8::is_ascii_alphabetic,
        "blank" => |b| matches!(b, b' ' | b'\t'),
        "cntrl" => u8::is_ascii_control,
        "digit" => u8::is_ascii_digit,
        "graph" => u8::is_ascii_graphic,
        "lower" => u8::is_ascii_lowercase,
        "print" => |b| matches!(b, b' '..=b'~'),
        "punct" => u8::is_ascii_punctuation,
        "space" => |b| matches!(b, b' ' | b'\t'..=b'\r'),
        "upper" if folds => u8::is_ascii_alphabetic,
        "upper" => u8::is_ascii_uppercase,
        "xdigit" => u8::is_ascii_hexdigit,
        _ => return None,
    })
}
