//! Words for the full-text search. SQLite does not know the forms of words, so the index has only their stems.

use std::sync::LazyLock;

use rust_stemmers::{Algorithm, Stemmer};

static RUSSIAN: LazyLock<Stemmer> = LazyLock::new(|| Stemmer::create(Algorithm::Russian));
static ENGLISH: LazyLock<Stemmer> = LazyLock::new(|| Stemmer::create(Algorithm::English));

/// Longer words are data, for example a drawing of Excalidraw.
const LONGEST: usize = 40;

fn stems(text: &str) -> impl Iterator<Item = String> {
    let words = text.split(|c: char| !c.is_alphanumeric()).filter(|word| !word.is_empty());
    words.filter(|word| word.chars().take(LONGEST + 1).count() <= LONGEST).map(|word| {
        let word = word.to_lowercase().replace('ё', "е");
        let is_cyrillic = word.chars().any(|c| matches!(c, 'а'..='я'));
        let stemmer = if is_cyrillic { &RUSSIAN } else { &ENGLISH };
        stemmer.stem(&word).into_owned()
    })
}

/// The text for the index.
pub fn index(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    for stem in stems(text) {
        result.push_str(&stem);
        result.push(' ');
    }
    result
}

/// What a person looks for: `word "exact phrase" -without`.
pub struct Query {
    /// The query for FTS5.
    pub fts: String,
    stems: Vec<String>,
}

impl Query {
    /// Returns None if there is no word.
    pub fn new(text: &str) -> Option<Self> {
        let (mut wanted, mut unwanted, mut all) = (Vec::new(), Vec::new(), Vec::new());
        // Each second part is between quotes.
        for (index, part) in text.split('"').enumerate() {
            if index % 2 == 1 {
                let phrase: Vec<_> = stems(part).collect();
                if !phrase.is_empty() {
                    wanted.push(format!("\"{}\"", phrase.join(" ")));
                    all.extend(phrase);
                }
                continue;
            }
            for word in part.split_whitespace() {
                let is_unwanted = word.starts_with('-');
                for stem in stems(word) {
                    if is_unwanted {
                        unwanted.push(format!("\"{stem}\""));
                    } else {
                        // Short stems would find too much.
                        let more = if stem.chars().count() >= 3 { "*" } else { "" };
                        wanted.push(format!("\"{stem}\"{more}"));
                        all.push(stem);
                    }
                }
            }
        }
        if wanted.is_empty() {
            return None;
        }
        let mut fts = wanted.join(" AND ");
        if !unwanted.is_empty() {
            fts = format!("({fts}) NOT ({})", unwanted.join(" OR "));
        }
        Some(Self { fts, stems: all })
    }

    /// The best lines of a text, with their numbers from 1.
    pub fn lines(&self, text: &str, limit: usize) -> Vec<(usize, String)> {
        let mut found: Vec<(usize, usize, &str)> = Vec::new();
        for (index, line) in text.lines().enumerate() {
            let words: Vec<String> = stems(line).collect();
            let score = self.stems.iter().filter(|stem| words.iter().any(|word| word.starts_with(*stem))).count();
            if score > 0 {
                found.push((score, index, line));
            }
        }
        found.sort_by_key(|&(score, index, _)| (std::cmp::Reverse(score), index));
        found.truncate(limit);
        found.sort_by_key(|&(_, index, _)| index);
        found.into_iter().map(|(_, index, line)| (index + 1, self.shorten(line))).collect()
    }

    /// The part of a long line around the first word that was found.
    fn shorten(&self, line: &str) -> String {
        const WIDTH: usize = 240;
        let line = line.trim();
        if line.chars().count() <= WIDTH {
            return line.to_owned();
        }
        let mut position = 0;
        for word in line.split_inclusive(|c: char| !c.is_alphanumeric()) {
            if stems(word).any(|word| self.stems.iter().any(|stem| word.starts_with(stem))) {
                break;
            }
            position += word.chars().count();
        }
        let start = position.saturating_sub(WIDTH / 3);
        let part: String = line.chars().skip(start).take(WIDTH).collect();
        format!("{}{part}…", if start > 0 { "…" } else { "" })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forms_of_a_word_have_one_stem() {
        assert_eq!(index("Заметки заметкой ЗАМЕТКУ"), "заметк заметк заметк ");
        assert_eq!(index("Ещё notes, noted"), "ещ note note ");
        assert_eq!(index(&"x".repeat(41)), "");
    }

    #[test]
    fn queries_have_phrases_and_exceptions() {
        let fts = |text| Query::new(text).map(|query| query.fts);
        assert_eq!(fts("настройка сервера").unwrap(), "\"настройк\"* AND \"сервер\"*");
        assert_eq!(fts("\"два слова\" a -старый").unwrap(), "(\"два слов\" AND \"a\") NOT (\"стар\")");
        assert_eq!(fts("AND \" OR *").unwrap(), "\"and\"* AND \"or\"");
        assert_eq!(fts("-- \"\" *"), None);
    }

    #[test]
    fn the_best_lines_come_in_order() {
        let query = Query::new("красные яблоки").unwrap();
        let text = "яблоко\nкрасное яблоко\nгруша\nкрасный";
        assert_eq!(query.lines(text, 2), [(1, "яблоко".into()), (2, "красное яблоко".into())]);
        let long = format!("{} яблоко {}", "слово ".repeat(100), "конец ".repeat(100));
        let line = &query.lines(&long, 1)[0].1;
        assert!(line.contains("яблоко") && line.chars().count() < 250);
    }
}
