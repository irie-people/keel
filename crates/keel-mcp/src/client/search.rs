//! Which tools a query means.

/// How well a tool answers a query: how many of its words it holds, then how
/// telling the places are. None when it holds none.
pub(crate) fn score(words: &[String], name: &str, description: &str) -> Option<(usize, usize)> {
    let name = name.to_lowercase();
    let description = description.to_lowercase();
    let mut held = 0;
    let mut weight = 0;
    for word in words {
        let best = place(word, &name)
            .map(|whole| if whole { 8 } else { 5 })
            .or_else(|| place(word, &description).map(|whole| if whole { 2 } else { 1 }));
        if let Some(best) = best {
            held += 1;
            weight += best;
        }
    }
    (held > 0).then_some((held, weight))
}

/// Whether `word` is in `text`: as a whole word (`true`), or inside one when
/// it is long enough for that to mean something.
fn place(word: &str, text: &str) -> Option<bool> {
    if text
        .split(|c: char| !c.is_alphanumeric())
        .any(|w| w == word)
    {
        return Some(true);
    }
    (word.chars().count() >= 3 && text.contains(word)).then_some(false)
}

/// The words of a query, lower case.
pub(crate) fn words(query: &str) -> Vec<String> {
    let mut words: Vec<String> = query
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_string)
        .collect();
    words.sort();
    words.dedup();
    words
}
