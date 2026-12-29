//! The YAML between `---` lines at the top of a file.

use yaml_rust2::parser::{Event, Parser};
use yaml_rust2::{Yaml, YamlLoader};

/// A file split into its keys and the text after them.
pub(super) struct Document<'a> {
    meta: Yaml,
    pub body: &'a str,
    /// Why the front matter gave no keys, when it should have.
    pub problem: Option<String>,
}

/// Front matter counts only when `---` is the very first line. A block that
/// does not parse gives no keys, and the body still follows it.
pub(super) fn parse(text: &str) -> Document<'_> {
    let plain = |problem| Document {
        meta: Yaml::Null,
        body: text,
        problem,
    };
    let mut lines = text.split_inclusive('\n');
    let Some(first) = lines.next().filter(|l| l.trim_end() == "---") else {
        // Keys that are meant and not read must not pass for no keys.
        let late = text.trim_start().lines().next().map(str::trim_end) == Some("---");
        return plain(late.then(|| "`---` is not on the first line".to_string()));
    };
    let mut end = first.len();
    for line in lines {
        if line.trim_end() == "---" {
            let block = &text[first.len()..end];
            let (meta, problem) = load(block);
            return Document {
                meta,
                body: &text[end + line.len()..],
                problem,
            };
        }
        end += line.len();
    }
    plain(Some("front matter is never closed".to_string()))
}

/// Whether the block names a value to use again. A few lines of that can grow
/// without bound when loaded, so it is looked for before loading.
fn repeats(block: &str) -> bool {
    let mut parser = Parser::new_from_str(block);
    loop {
        match parser.next_token() {
            Ok((Event::StreamEnd, _)) | Err(_) => return false,
            Ok((Event::Alias(_), _)) => return true,
            Ok((
                Event::Scalar(_, _, anchor, _)
                | Event::SequenceStart(anchor, _)
                | Event::MappingStart(anchor, _),
                _,
            )) if anchor > 0 => return true,
            Ok(_) => {}
        }
    }
}

fn load(block: &str) -> (Yaml, Option<String>) {
    if repeats(block) {
        let problem = "front matter uses anchors or aliases".to_string();
        return (Yaml::Null, Some(problem));
    }
    match YamlLoader::load_from_str(block) {
        Ok(docs) => match docs.into_iter().next() {
            None | Some(Yaml::Null) => (Yaml::Null, None),
            Some(map @ Yaml::Hash(_)) => (map, None),
            Some(_) => (
                Yaml::Null,
                Some("front matter is not a list of keys".to_string()),
            ),
        },
        Err(e) => (
            Yaml::Null,
            Some(format!("front matter does not parse: {e}")),
        ),
    }
}

impl Document<'_> {
    /// Whether the file writes `key`, with a value or without.
    pub fn has(&self, key: &str) -> bool {
        !matches!(self.meta[key], Yaml::BadValue)
    }

    /// The value of `key`, when the file has it and it is not empty.
    pub fn get(&self, key: &str) -> Option<&Yaml> {
        match &self.meta[key] {
            Yaml::BadValue | Yaml::Null => None,
            value => Some(value),
        }
    }

    /// `key` as text: a scalar, or a list shown in brackets, since a hint such
    /// as `[issue]` reads as a list to YAML.
    pub fn text(&self, key: &str) -> Option<String> {
        let value = self.get(key)?;
        let text = match value {
            Yaml::Array(items) => {
                let items: Vec<String> = items.iter().filter_map(scalar).collect();
                format!("[{}]", items.join(", "))
            }
            other => scalar(other)?,
        };
        let text = text.trim();
        (!text.is_empty()).then(|| text.to_string())
    }

    /// A yes-or-no key, in any of the spellings skill files use. `Err` when
    /// the key is there and says neither.
    pub fn flag(&self, key: &str) -> Result<Option<bool>, ()> {
        if !self.has(key) {
            return Ok(None);
        }
        let value = self.get(key).ok_or(())?;
        match scalar(value).ok_or(())?.to_ascii_lowercase().as_str() {
            "true" | "yes" | "on" | "1" => Ok(Some(true)),
            "false" | "no" | "off" | "0" => Ok(Some(false)),
            _ => Err(()),
        }
    }
}

pub(super) fn scalar(value: &Yaml) -> Option<String> {
    match value {
        Yaml::String(s) | Yaml::Real(s) => Some(s.clone()),
        Yaml::Integer(i) => Some(i.to_string()),
        Yaml::Boolean(b) => Some(b.to_string()),
        _ => None,
    }
}
