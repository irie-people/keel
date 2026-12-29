//! Which subjects a group of hooks is for.

use regex::Regex;

#[derive(Clone, Debug)]
pub(crate) enum Matcher {
    All,
    Names(Vec<String>),
    Pattern(Regex),
}

impl Matcher {
    /// Absent, empty and `*` match all. Text made of name characters only is a
    /// list split on `|` or `,`; anything else is an unanchored expression.
    pub(crate) fn parse(text: Option<&str>) -> Result<Self, regex::Error> {
        let text = match text {
            None | Some("" | "*") => return Ok(Self::All),
            Some(text) => text,
        };
        let plain = |c: char| c.is_ascii_alphanumeric() || "_- ,|".contains(c);
        if text.chars().all(plain) {
            let names = text.split(['|', ',']).map(str::trim);
            return Ok(Self::Names(names.map(String::from).collect()));
        }
        Regex::new(text).map(Self::Pattern)
    }

    pub(crate) fn matches(&self, subject: &str) -> bool {
        match self {
            Self::All => true,
            Self::Names(names) => names.iter().any(|n| n == subject),
            Self::Pattern(pattern) => pattern.is_match(subject),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matches(matcher: Option<&str>, subject: &str) -> bool {
        Matcher::parse(matcher).unwrap().matches(subject)
    }

    #[test]
    fn absent_empty_and_star_match_everything() {
        for matcher in [None, Some(""), Some("*")] {
            assert!(matches(matcher, "Bash"), "{matcher:?}");
            assert!(matches(matcher, ""), "{matcher:?}");
        }
    }

    #[test]
    fn names_are_exact() {
        assert!(matches(Some("Edit"), "Edit"));
        assert!(!matches(Some("Edit"), "MultiEdit"));
        assert!(!matches(Some("Bash"), "bash"));
        assert!(matches(Some("Edit|Write"), "Write"));
        assert!(matches(Some("Edit, Write"), "Write"));
        assert!(!matches(Some("Edit|Write"), "Read"));
        assert!(!matches(Some("mcp__memory"), "mcp__memory__add"));
    }

    #[test]
    fn anything_else_is_an_unanchored_expression() {
        assert!(matches(Some("mcp__memory__.*"), "mcp__memory__add"));
        assert!(matches(Some("Edit.*"), "NotebookEdit"));
        assert!(!matches(Some("^Edit$"), "NotebookEdit"));
        assert!(Matcher::parse(Some("Bash(")).is_err());
    }
}
