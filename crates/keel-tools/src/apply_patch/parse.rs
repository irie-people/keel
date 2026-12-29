//! Reading a unified diff, as `git diff` and `diff -u` write it.

/// One line of a hunk. `text` holds its line break, unless the patch marked it
/// as a last line without one.
#[derive(Clone, Debug)]
pub(super) struct Line {
    pub tag: Tag,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tag {
    Context,
    Remove,
    Add,
}

#[derive(Debug)]
pub(super) struct Hunk {
    /// The line the header says the old side starts at.
    pub old_start: usize,
    pub lines: Vec<Line>,
}

/// The part of a patch about one file.
#[derive(Debug, Default)]
pub(super) struct Section {
    /// `None` for `/dev/null`.
    pub old: Option<String>,
    /// `None` for `/dev/null`.
    pub new: Option<String>,
    pub creates: bool,
    pub deletes: bool,
    /// `diff -N` dates a file that is not there at the Unix epoch.
    pub new_is_epoch: bool,
    pub renames: bool,
    pub hunks: Vec<Hunk>,
}

/// Split a whole patch into its files. The message says what is wrong.
pub(super) fn parse(patch: &str) -> Result<Vec<Section>, String> {
    let mut lines: Vec<&str> = patch.split('\n').collect();
    if lines.last() == Some(&"") {
        lines.pop();
    }
    // A patch whose own line breaks were turned into CRLF: its first file
    // headers show it, since neither git nor diff ends those with a carriage
    // return. Only what comes before the first hunk can be a header for sure.
    if lines
        .iter()
        .take_while(|l| !l.starts_with("@@"))
        .any(|l| (l.starts_with("--- ") || l.starts_with("+++ ")) && l.ends_with('\r'))
    {
        for line in &mut lines {
            *line = line.strip_suffix('\r').unwrap_or(line);
        }
    }

    let mut sections: Vec<Section> = Vec::new();
    // Whether the last section came from a `diff --git` line and still waits
    // for its `---` and `+++` lines.
    let mut open_git = false;
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if let Some(rest) = line.strip_prefix("diff --git ") {
            let name = git_name(rest);
            sections.push(Section {
                old: name.clone(),
                new: name,
                ..Section::default()
            });
            open_git = true;
        } else if let (Some(old), Some(new)) = (
            line.strip_prefix("--- "),
            lines.get(i + 1).and_then(|l| l.strip_prefix("+++ ")),
        ) {
            let (old, _) = header_name(old)?;
            let (new, new_is_epoch) = header_name(new)?;
            let (old, new) = strip_prefixes(old, new);
            // A `diff --git` part may have no lines of its own (an empty
            // file): a pair that names another file starts a new part.
            let same = sections.last().is_some_and(|s| {
                s.old
                    .as_ref()
                    .is_none_or(|name| [&old, &new].into_iter().flatten().any(|n| n == name))
            });
            if !(open_git && same) {
                sections.push(Section::default());
            }
            if let Some(section) = sections.last_mut() {
                section.creates |= old.is_none();
                section.deletes |= new.is_none();
                section.new_is_epoch = new_is_epoch;
                section.old = old;
                section.new = new;
            }
            open_git = false;
            i += 1;
        } else if line.starts_with("@@") {
            let Some(section) = sections.last_mut() else {
                return Err("a hunk comes before any --- and +++ lines".to_string());
            };
            let number = section.hunks.len() + 1;
            let name = section.new.as_ref().or(section.old.as_ref());
            let place = format!("{}: hunk {number}", name.map_or("?", String::as_str));
            let (hunk, next) = hunk(&lines, i, &place)?;
            section.hunks.push(hunk);
            i = next;
            continue;
        } else if line.starts_with("Binary files ") || line.starts_with("GIT binary patch") {
            return Err("binary changes cannot be applied".to_string());
        } else if open_git {
            if let Some(section) = sections.last_mut() {
                section.creates |= line.starts_with("new file mode ");
                section.deletes |= line.starts_with("deleted file mode ");
                section.renames |= line.starts_with("rename ") || line.starts_with("copy ");
            }
        } else if line.starts_with(['+', '-', ' '])
            && line != "-- "
            && sections.last().is_some_and(|s| !s.hunks.is_empty())
        {
            return Err(format!(
                "patch line {} is outside a hunk: check the line counts in the @@ header above it",
                i + 1
            ));
        }
        i += 1;
    }

    if sections.is_empty() {
        return Err("no file found: a patch needs --- and +++ lines, then @@ hunks".to_string());
    }
    // Before the names: a renaming part may have none that could be read.
    if sections.iter().any(|s| s.renames) {
        return Err(
            "renames and copies are not supported; delete the old file and add the new one"
                .to_string(),
        );
    }
    for s in &sections {
        let Some(name) = s.new.as_ref().or(s.old.as_ref()) else {
            return Err("the patch names no file in one of its parts".to_string());
        };
        if s.hunks.is_empty() && !s.creates && !s.deletes {
            return Err(format!("{name}: the patch has no hunks for this file"));
        }
    }
    Ok(sections)
}

/// Read the hunk whose `@@` line is `lines[at]`; also the index after it.
fn hunk(lines: &[&str], at: usize, place: &str) -> Result<(Hunk, usize), String> {
    let (old_start, mut old, mut new) = ranges(lines[at]).ok_or_else(|| {
        format!("{place}: the header should read @@ -start,count +start,count @@")
    })?;
    let mut body: Vec<Line> = Vec::new();
    let mut i = at + 1;
    loop {
        let raw = lines.get(i).copied();
        if raw.is_some_and(|l| l.starts_with('\\')) {
            if let Some(last) = body.last_mut() {
                last.text.pop();
            }
            i += 1;
            continue;
        }
        if old == 0 && new == 0 {
            break;
        }
        // An empty line is an empty context line whose space was trimmed.
        let tag = match raw.map(|l| l.chars().next()) {
            Some(Some(' ') | None) => Tag::Context,
            Some(Some('-')) => Tag::Remove,
            Some(Some('+')) => Tag::Add,
            _ => return Err(short_hunk(place)),
        };
        if tag != Tag::Add {
            old = old.checked_sub(1).ok_or_else(|| short_hunk(place))?;
        }
        if tag != Tag::Remove {
            new = new.checked_sub(1).ok_or_else(|| short_hunk(place))?;
        }
        let text = raw.and_then(|l| l.get(1..)).unwrap_or_default();
        body.push(Line {
            tag,
            text: format!("{text}\n"),
        });
        i += 1;
    }
    Ok((
        Hunk {
            old_start,
            lines: body,
        },
        i,
    ))
}

fn short_hunk(place: &str) -> String {
    format!("{place}: its lines do not add up to the counts in its @@ header")
}

/// `@@ -l,s +l,s @@`: the old start and both counts.
fn ranges(header: &str) -> Option<(usize, usize, usize)> {
    let rest = header.strip_prefix("@@ -")?;
    let (old, rest) = rest.split_once(" +")?;
    let (new, _) = rest.split_once(" @@")?;
    let range = |r: &str| -> Option<(usize, usize)> {
        match r.split_once(',') {
            Some((start, count)) => Some((start.parse().ok()?, count.parse().ok()?)),
            None => Some((r.parse().ok()?, 1)),
        }
    };
    let (old_start, old_count) = range(old)?;
    let (_, new_count) = range(new)?;
    Some((old_start, old_count, new_count))
}

/// The file a `---` or `+++` line names (`None` for `/dev/null`), and whether
/// its date is the epoch.
fn header_name(rest: &str) -> Result<(Option<String>, bool), String> {
    let (name, stamp) = match rest.split_once('\t') {
        Some((name, stamp)) => (name, stamp),
        None => (rest.trim_end(), ""),
    };
    let name = if name.starts_with('"') {
        unquote(name).ok_or_else(|| format!("cannot read the quoted file name {name}"))?
    } else {
        name.to_string()
    };
    if name.is_empty() {
        return Err("a --- or +++ line names no file".to_string());
    }
    let epoch = stamp.starts_with("1970-01-01") || stamp.starts_with("1969-12-31");
    Ok(((name != "/dev/null").then_some(name), epoch))
}

/// Drop git's `a/` and `b/`, only where both sides carry theirs.
fn strip_prefixes(old: Option<String>, new: Option<String>) -> (Option<String>, Option<String>) {
    let fits = |name: &Option<String>, p: &str| name.as_ref().is_none_or(|n| n.starts_with(p));
    if fits(&old, "a/") && fits(&new, "b/") {
        let cut = |name: Option<String>| name.map(|n| n[2..].to_string());
        (cut(old), cut(new))
    } else {
        (old, new)
    }
}

/// The path of a `diff --git a/P b/P` line, for a part with no `---` line.
fn git_name(rest: &str) -> Option<String> {
    if rest.starts_with('"') {
        let end = rest.find("\" ")?;
        return unquote(&rest[..=end])?
            .strip_prefix("a/")
            .map(str::to_string);
    }
    // The two names are alike, so the space between them is the middle.
    let half = rest.len().checked_sub(5)? / 2;
    let name = rest.get(2..2 + half)?;
    (rest == format!("a/{name} b/{name}")).then(|| name.to_string())
}

/// Undo git's C-style quoting of unusual file names.
fn unquote(quoted: &str) -> Option<String> {
    let inner = quoted.strip_prefix('"')?.strip_suffix('"')?.as_bytes();
    let mut out = Vec::with_capacity(inner.len());
    let mut i = 0;
    while i < inner.len() {
        if inner[i] != b'\\' {
            out.push(inner[i]);
            i += 1;
            continue;
        }
        let next = *inner.get(i + 1)?;
        i += 2;
        out.push(match next {
            b'n' => b'\n',
            b't' => b'\t',
            b'r' => b'\r',
            b'"' | b'\\' => next,
            b'0'..=b'7' => {
                let digits = std::str::from_utf8(inner.get(i - 1..i + 2)?).ok()?;
                i += 2;
                u8::from_str_radix(digits, 8).ok()?
            }
            _ => return None,
        });
    }
    String::from_utf8(out).ok()
}
