//! What Obsidian sees in a note: headings, links, and tags. Code is skipped.

use std::{collections::BTreeSet, ops::Range, sync::LazyLock};

use percent_encoding::percent_decode_str;
use regex::Regex;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Note {
    pub headings: Vec<Heading>,
    pub links: Vec<Link>,
    /// Without `#`, in lower case.
    pub tags: BTreeSet<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Heading {
    pub level: usize,
    pub text: String,
    /// From 0.
    pub line: usize,
}

/// A link to another file of the vault.
#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    /// The path or the name of the file, without the heading.
    pub target: String,
    /// The bytes of the target in the text.
    pub range: Range<usize>,
    pub kind: Kind,
    /// The file is shown in the note: `![[target]]` or `![text](target)`.
    pub embed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    /// `[[target#heading|text]]`
    Wiki,
    /// `[text](target#heading)`
    Markdown,
    /// `[text](<target#heading>)`
    MarkdownInBrackets,
}

static WIKI: LazyLock<Regex> = LazyLock::new(|| regex(r"\[\[([^\[\]|#^]+)[^\[\]]*\]\]"));
static MARKDOWN: LazyLock<Regex> =
    LazyLock::new(|| regex(r"\]\((?:<([^<>#]+)[^<>]*>|((?:[^()\s<>#]|\([^()\s]*\))+)[^()\s]*)[^()]*\)"));
static TAG: LazyLock<Regex> = LazyLock::new(|| regex(r"(?:^|[\s,;]|(?:^|[^\]])\()#([\p{L}\p{N}_/-]+)"));
static HEADING: LazyLock<Regex> = LazyLock::new(|| regex(r"^ {0,3}(#{1,6})\s+(.*?)(?:\s+#+)?\s*$"));
static CODE: LazyLock<Regex> = LazyLock::new(|| regex(r"``[^`].*?``|`[^`]+`"));

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("the pattern is valid")
}

pub fn parse(text: &str) -> Note {
    let mut note = Note::default();
    let properties = properties(text).map_or(0, |properties| properties.lines().count() + 2);
    if properties > 0 {
        note.tags.extend(property_tags(text));
    }
    // The characters of the fence around the code.
    let mut fence: Option<&str> = None;
    let mut start = 0;
    for (index, full) in text.split_inclusive('\n').enumerate() {
        let line = full.trim_end_matches(['\n', '\r']);
        let offset = start;
        start += full.len();
        let trimmed = line.trim_start_matches([' ', '\t', '>']);
        if index >= properties {
            let marks = trimmed.len() - trimmed.trim_start_matches(['`', '~']).len();
            let mark = &trimmed[..marks];
            match fence {
                Some(open) if mark.starts_with(open) && trimmed[marks..].trim().is_empty() => {
                    fence = None;
                    continue;
                }
                Some(_) => continue,
                // "```" at the start and at the end of one line is not a fence.
                None if marks >= 3 && !trimmed[marks..].contains('`') => {
                    fence = Some(mark);
                    continue;
                }
                None => {}
            }
        }
        // Spaces in place of code keep the positions.
        let line = CODE.replace_all(line, |code: &regex::Captures| " ".repeat(code[0].len()));
        let mut link = |found: regex::Match, kind: Kind, embed: bool| {
            // A table needs `\|` in place of `|`.
            let raw = found.as_str().trim_end_matches('\\').trim_end();
            let target = match kind {
                Kind::Markdown => percent_decode_str(raw).decode_utf8_lossy().into_owned(),
                _ => raw.to_owned(),
            };
            let external = kind != Kind::Wiki && target.contains(':');
            if !target.trim().is_empty() && !external {
                let from = offset + found.start();
                note.links.push(Link { target: target.trim().to_owned(), range: from..from + raw.len(), kind, embed });
            }
        };
        for captures in WIKI.captures_iter(&line) {
            let embed = line[..captures.get(0).expect("it always matches").start()].ends_with('!');
            link(captures.get(1).expect("it always matches"), Kind::Wiki, embed);
        }
        if index < properties {
            continue;
        }
        for captures in MARKDOWN.captures_iter(&line) {
            let embed = is_embed(&line[..captures.get(0).expect("it always matches").start()]);
            match (captures.get(1), captures.get(2)) {
                (Some(target), _) => link(target, Kind::MarkdownInBrackets, embed),
                (_, Some(target)) => link(target, Kind::Markdown, embed),
                _ => {}
            }
        }
        for captures in TAG.captures_iter(&line) {
            add_tag(&mut note.tags, &captures[1]);
        }
        if let Some(captures) = HEADING.captures(&line) {
            // The text of the line, because the code is missing in `line`.
            let text = trimmed.trim_start_matches('#').trim().trim_end_matches('#').trim_end();
            note.headings.push(Heading { level: captures[1].len(), text: text.to_owned(), line: index });
        }
    }
    note
}

/// Whether `![` starts the text of a Markdown link. The text can have brackets too.
fn is_embed(before: &str) -> bool {
    let mut open = 0;
    for (index, c) in before.char_indices().rev() {
        match c {
            ']' => open += 1,
            '[' if open == 0 => return before[..index].ends_with('!'),
            '[' => open -= 1,
            _ => {}
        }
    }
    false
}

/// The YAML at the start of the note, without the lines around it.
pub fn properties(text: &str) -> Option<&str> {
    let rest = text.strip_prefix("---\n").or_else(|| text.strip_prefix("---\r\n"))?;
    let mut end = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end() == "---" {
            return Some(&rest[..end]);
        }
        end += line.len();
    }
    None
}

/// The value of a property with one line.
pub fn property<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let value = properties(text)?.lines().find_map(|line| line.strip_prefix(key)?.trim_start().strip_prefix(':'))?;
    Some(value.trim().trim_matches(['"', '\'']))
}

/// Sets or removes a property with one line. All other lines stay as they are.
pub fn set_property(text: &str, key: &str, value: Option<&str>) -> String {
    let new = value.map(|value| format!("{key}: {value}\n")).unwrap_or_default();
    let Some(old) = properties(text) else {
        return if new.is_empty() { text.to_owned() } else { format!("---\n{new}---\n{text}") };
    };
    let is_key = |line: &str| line.strip_prefix(key).is_some_and(|rest| rest.trim_start().starts_with(':'));
    let mut lines = String::with_capacity(old.len() + new.len());
    let mut done = false;
    for line in old.split_inclusive('\n') {
        if !is_key(line) {
            lines.push_str(line);
        } else if !done {
            lines.push_str(&new);
            done = true;
        }
    }
    if !done {
        lines.push_str(&new);
    }
    let start = old.as_ptr() as usize - text.as_ptr() as usize;
    let end = start + old.len();
    if lines.trim().is_empty() && !old.trim().is_empty() {
        // Without properties, the lines around them are not necessary.
        return text[end..].split_once('\n').map_or("", |(_, rest)| rest).to_owned();
    }
    format!("{}{lines}{}", &text[..start], &text[end..])
}

/// `tags: a, b`, `tags: [a, b]`, or one tag in each line.
fn property_tags(text: &str) -> BTreeSet<String> {
    let mut tags = BTreeSet::new();
    let mut inside = false;
    for line in properties(text).unwrap_or_default().lines() {
        let values = if let Some(values) = line.strip_prefix("tags:").or_else(|| line.strip_prefix("tag:")) {
            inside = true;
            values
        } else if inside && let Some(value) = line.trim_start().strip_prefix("- ") {
            value
        } else {
            inside = false;
            continue;
        };
        for tag in values.split([',', ' ', '[', ']', '"', '\'']) {
            add_tag(&mut tags, tag.trim_start_matches('#'));
        }
    }
    tags
}

fn add_tag(tags: &mut BTreeSet<String>, tag: &str) {
    let tag = tag.trim_matches('/');
    if tag.chars().any(|c| !c.is_numeric()) {
        tags.insert(tag.to_lowercase());
    }
}

/// The lines of a section with its heading and its subsections. The name can start with `#` to choose the level.
pub fn section(text: &str, name: &str) -> Result<Range<usize>, String> {
    let headings = parse(text).headings;
    let level = name.len() - name.trim_start_matches('#').len();
    let wanted = name.trim_start_matches('#').trim().to_lowercase();
    let fits = |heading: &Heading| heading.text.to_lowercase() == wanted && (level == 0 || heading.level == level);
    let found: Vec<usize> = (0..headings.len()).filter(|&index| fits(&headings[index])).collect();
    match found[..] {
        [index] => {
            let heading = &headings[index];
            let next = headings[index + 1..].iter().find(|next| next.level <= heading.level);
            Ok(heading.line..next.map_or(text.lines().count(), |next| next.line))
        }
        [] if headings.is_empty() => Err("The note has no headings".into()),
        [] => {
            let all = headings.iter().map(|heading| format!("{} {}", "#".repeat(heading.level), heading.text));
            Err(format!("There is no heading {name:?}. The headings are:\n{}", all.collect::<Vec<_>>().join("\n")))
        }
        _ => {
            let lines = found.iter().map(|&index| (headings[index].line + 1).to_string());
            Err(format!("The heading {name:?} is in the lines {}. Use lines.", lines.collect::<Vec<_>>().join(", ")))
        }
    }
}

/// Replaces the targets of links. None keeps the link.
pub fn replace_links(text: &str, replace: impl Fn(&Link) -> Option<String>) -> Option<String> {
    let mut links = parse(text).links;
    links.sort_by_key(|link| link.range.start);
    let mut result = String::with_capacity(text.len());
    let mut end = 0;
    for link in &links {
        if let Some(target) = replace(link) {
            result.push_str(&text[end..link.range.start]);
            result.push_str(&target);
            end = link.range.end;
        }
    }
    result.push_str(&text[end..]);
    (end > 0).then_some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOTE: &str = "---\ntags: [Work, \"a/b\"]\nup: \"[[Parent]]\"\n---\n# Title `code`\n\
        See [[Folder/Note#Part|text]], ![[image.png]], and [[#Here]].\n\
        | [[Cell\\|x]] | #проект/Дом #123 `#no [[No]]` |\n\
        ```sh\n# not a heading [[No]]\n```\n## Two ##\n\
        [a](My%20Note.md#x) [b](<Other Note.md>) [c](https://example.com/a.md) [d](x_(1).md \"t\") [e](#here)\n\
        ### Three\ntext\n## Four\n";

    #[test]
    fn notes_are_parsed() {
        let note = parse(NOTE);
        let targets: Vec<_> = note.links.iter().map(|link| link.target.as_str()).collect();
        assert_eq!(targets, ["Parent", "Folder/Note", "image.png", "Cell", "My Note.md", "Other Note.md", "x_(1).md"]);
        for link in note.links.iter().filter(|link| link.kind != Kind::Markdown) {
            assert_eq!(NOTE[link.range.clone()], link.target);
        }
        assert_eq!(note.tags.iter().collect::<Vec<_>>(), ["a/b", "work", "проект/дом"]);
        let headings: Vec<_> = note.headings.iter().map(|heading| (heading.level, heading.text.as_str())).collect();
        assert_eq!(headings, [(1, "Title `code`"), (2, "Two"), (3, "Three"), (2, "Four")]);
    }

    #[test]
    fn tags_can_be_a_list_in_lines() {
        let note = parse("---\ntags:\n  - one\n  - '#two'\nother:\n  - three\n---\n");
        assert_eq!(note.tags.into_iter().collect::<Vec<_>>(), ["one", "two"]);
        assert_eq!(properties("---\nnot closed"), None);
        assert_eq!(properties("---\r\na: b\r\n---\r\n"), Some("a: b\r\n"));
    }

    #[test]
    fn embeds_are_different_from_links() {
        let embeds = |text| parse(text).links.iter().map(|link| link.embed).collect::<Vec<_>>();
        assert_eq!(embeds("![[a]] [[b]] ![c](c.png) [d](d.png)"), [true, false, true, false]);
        assert_eq!(embeds("[![small](a.png)](b.png) ![x [y] z](<c d.png>)"), [true, false, true]);
    }

    #[test]
    fn one_property_changes() {
        let set = |text, value| set_property(text, "key", value);
        assert_eq!(set("text", Some("a#b")), "---\nkey: a#b\n---\ntext");
        assert_eq!(set("---\na: 1\n---\ntext", Some("2")), "---\na: 1\nkey: 2\n---\ntext");
        assert_eq!(set("---\nkey: 1\nkeys: 2\n---\n", Some("3")), "---\nkey: 3\nkeys: 2\n---\n");
        assert_eq!(set("---\nkey: 1\na: 2\n---\ntext", None), "---\na: 2\n---\ntext");
        assert_eq!(set("---\nkey: 1\n---\n# Title\n", None), "# Title\n");
        for text in ["text", "---\na: 1\n---\n", "---\n---\ntext", ""] {
            assert_eq!(set(text, None), text);
        }
        assert_eq!(property("---\nkey : \"a: b#c\"\n---\n", "key"), Some("a: b#c"));
        assert_eq!(property("key: 1", "key"), None);
    }

    #[test]
    fn sections_have_their_subsections() {
        let lines: Vec<_> = NOTE.lines().collect();
        assert_eq!(lines[section(NOTE, "two").unwrap()].last(), Some(&"text"));
        assert_eq!(lines[section(NOTE, "## Four").unwrap()], ["## Four"]);
        assert!(section(NOTE, "# Four").unwrap_err().contains("## Four"));
        assert!(section("# a\n# a", "a").unwrap_err().contains("1, 2"));
    }

    #[test]
    fn only_the_target_of_a_link_changes() {
        let text = "[[Old#h|t]] `[[Old]]` [x](Old.md#h) [[Other]]";
        let new = replace_links(text, |link| link.target.starts_with("Old").then(|| "New".into()));
        assert_eq!(new.unwrap(), "[[New#h|t]] `[[Old]]` [x](New#h) [[Other]]");
        assert_eq!(replace_links(text, |_| None), None);
    }
}
