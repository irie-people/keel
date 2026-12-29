//! Putting what was typed after a command's name into its text.

/// Replace `$ARGUMENTS` with `args`, and `$0` or `$ARGUMENTS[0]` with its
/// first word, `$1` with the second, and so on. A body that took none of what
/// was typed gets `args` on a last line of its own. `\$1` stays as `$1`.
/// Nothing is run and no file is pulled in.
pub(super) fn fill(body: &str, args: &str) -> String {
    let words = words(args);
    let mut out = String::with_capacity(body.len() + args.len());
    let mut filled = false;
    let mut rest = body;
    while let Some(at) = rest.find('$') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        let Some((len, index)) = placeholder(after) else {
            out.push('$');
            rest = after;
            continue;
        };
        let written = &rest[at..at + 1 + len];
        // Only the body's own backslashes escape, never ones that were typed.
        let before = &body[..body.len() - rest.len() + at];
        if before.len() - before.trim_end_matches('\\').len() == 1 {
            out.pop();
            out.push_str(written);
        } else {
            let value = match index {
                None => Some(args),
                Some(i) => words.get(i).copied(),
            };
            filled |= value.is_some();
            // A word that was not typed leaves its placeholder to be seen.
            out.push_str(value.unwrap_or(written));
        }
        rest = &after[len..];
    }
    out.push_str(rest);
    if !filled && !args.trim().is_empty() {
        out.truncate(out.trim_end().len());
        out.push_str("\n\n");
        out.push_str(args.trim());
    }
    out
}

/// The placeholder that starts `after` a `$`: its length, and which word it
/// asks for, counting from 0 (`None` for all of them).
fn placeholder(after: &str) -> Option<(usize, Option<usize>)> {
    const ALL: &str = "ARGUMENTS";
    if let Some(rest) = after.strip_prefix(ALL) {
        let Some(inside) = rest.strip_prefix('[') else {
            return Some((ALL.len(), None));
        };
        let (number, _) = inside.split_once(']')?;
        if !number.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let index = number.parse().ok()?;
        return Some((ALL.len() + number.len() + 2, Some(index)));
    }
    let mut chars = after.chars();
    let digit = chars.next()?.to_digit(10)?;
    // `$10` is no placeholder here.
    if chars.next().is_some_and(|c| c.is_ascii_digit()) {
        return None;
    }
    Some((1, Some(digit as usize)))
}

/// Words split on blanks, quotes keeping one together. A quote counts only at
/// the start of a word, so an apostrophe is only a letter.
fn words(args: &str) -> Vec<&str> {
    let mut words = Vec::new();
    let mut rest = args.trim_start();
    while let Some(first) = rest.chars().next() {
        let quoted = matches!(first, '"' | '\'')
            .then(|| rest[1..].find(first))
            .flatten();
        let next = match quoted {
            Some(end) => {
                words.push(&rest[1..=end]);
                &rest[end + 2..]
            }
            None => {
                let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
                words.push(&rest[..end]);
                &rest[end..]
            }
        };
        rest = next.trim_start();
    }
    words
}
