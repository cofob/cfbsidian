//! Finds the file that a link means, with the rules of Obsidian.

use std::collections::HashMap;

use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};

use crate::{
    markdown::{Kind, Link},
    path::{file_name, fold, is_note, parent, without_md},
};

const URL: &AsciiSet =
    &CONTROLS.add(b' ').add(b'"').add(b'#').add(b'%').add(b'(').add(b')').add(b'<').add(b'>').add(b'?');

/// All files of the vault.
#[derive(Default)]
pub struct Files {
    by_path: HashMap<String, String>,
    by_name: HashMap<String, Vec<String>>,
}

impl Files {
    pub fn new(paths: impl IntoIterator<Item = String>) -> Self {
        let mut files = Self::default();
        for path in paths {
            files.by_name.entry(fold(file_name(&path))).or_default().push(path.clone());
            files.by_path.insert(fold(&path), path);
        }
        files
    }

    /// Returns the path of the file. `note` is the note with the link.
    pub fn resolve(&self, note: &str, link: &Link) -> Option<&str> {
        self.find(note, &link.target, link.kind)
    }

    fn find(&self, note: &str, target: &str, kind: Kind) -> Option<&str> {
        let folded = fold(target);
        let near = || join(&fold(parent(note)), &folded).and_then(|path| self.at(&path));
        let is_relative = folded.starts_with("./") || folded.starts_with("../");
        if is_relative || kind != Kind::Wiki {
            let found = near();
            if found.is_some() || is_relative {
                return found;
            }
        }
        let folded = folded.trim_matches('/');
        self.at(folded).or_else(|| self.with_end(note, folded))
    }

    /// Returns the path as it is written in the vault.
    pub fn get(&self, path: &str) -> Option<&str> {
        self.by_path.get(&fold(path)).map(String::as_str)
    }

    fn at(&self, folded: &str) -> Option<&str> {
        let path = self.by_path.get(folded).or_else(|| self.by_path.get(&format!("{folded}.md")));
        path.map(String::as_str)
    }

    /// Finds `a/b/c.md` with `b/c`. The folder of the note is first, and then the shortest path.
    fn with_end(&self, note: &str, folded: &str) -> Option<&str> {
        let name = file_name(folded);
        let files = self.by_name.get(name).into_iter().chain(self.by_name.get(&format!("{name}.md"))).flatten();
        let end = format!("/{folded}");
        let fits = |path: &&String| {
            let path = format!("/{}", fold(path));
            path.ends_with(&end) || path.strip_suffix(".md").is_some_and(|path| path.ends_with(&end))
        };
        let order = |path: &&String| (parent(path) != parent(note), path.matches('/').count(), (*path).clone());
        files.filter(fits).min_by_key(order).map(String::as_str)
    }

    /// The new target for a link to `path`, as short as the old one if possible.
    pub fn target(&self, note: &str, link: &Link, path: &str) -> String {
        let has_extension = link.target.to_lowercase().ends_with(".md");
        let shown = |path: &str| {
            let path = if is_note(path) && !has_extension { without_md(path) } else { path };
            path.to_owned()
        };
        let mut options = Vec::new();
        if !link.target.contains('/') {
            options.push(shown(file_name(path)));
        }
        if link.kind != Kind::Wiki {
            options.push(shown(&relative(parent(note), path)));
        }
        options.push(shown(path));
        let fits = |target: &&String| self.find(note, target, link.kind) == Some(path);
        let target = options.iter().find(fits).or(options.last()).cloned().unwrap_or_default();
        match link.kind {
            Kind::Markdown => utf8_percent_encode(&target, URL).to_string(),
            _ => target,
        }
    }
}

/// None if the path leaves the vault.
fn join(folder: &str, path: &str) -> Option<String> {
    let mut names: Vec<&str> = folder.split('/').filter(|name| !name.is_empty()).collect();
    for name in path.split('/') {
        match name {
            "" | "." => {}
            ".." => drop(names.pop()?),
            name => names.push(name),
        }
    }
    Some(names.join("/"))
}

/// The path from a folder to a file.
fn relative(folder: &str, path: &str) -> String {
    let from: Vec<&str> = folder.split('/').filter(|name| !name.is_empty()).collect();
    let to: Vec<&str> = path.split('/').collect();
    let same = from.iter().zip(&to[..to.len() - 1]).take_while(|(from, to)| from == to).count();
    let mut names = vec![".."; from.len() - same];
    names.extend(&to[same..]);
    names.join("/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markdown::parse;

    fn files(paths: &[&str]) -> Files {
        Files::new(paths.iter().map(|&path| path.to_owned()))
    }

    fn link(text: &str) -> Link {
        parse(text).links.remove(0)
    }

    #[test]
    fn links_find_their_files() {
        let files = files(&["A.md", "x/A.md", "x/y/B.md", "z/B.md", "x/pic.PNG", "Кафе\u{301}.md"]);
        let find = |note, text| files.resolve(note, &link(text));
        assert_eq!(find("x/n.md", "[[A]]"), Some("A.md"));
        assert_eq!(find("x/n.md", "[[a.md]]"), Some("A.md"));
        assert_eq!(find("x/n.md", "[a](A.md)"), Some("x/A.md"));
        assert_eq!(find("n.md", "[[B]]"), Some("z/B.md"));
        assert_eq!(find("x/y/n.md", "[[B#h]]"), Some("x/y/B.md"));
        assert_eq!(find("n.md", "[[y/B]]"), Some("x/y/B.md"));
        assert_eq!(find("z/n.md", "![[pic.png]]"), Some("x/pic.PNG"));
        assert_eq!(find("z/n.md", "[p](../x/pic.PNG)"), Some("x/pic.PNG"));
        assert_eq!(find("n.md", "[p](../../x/pic.PNG)"), None);
        assert_eq!(find("n.md", "[[кафе\u{301}]]"), Some("Кафе\u{301}.md"));
        assert_eq!(find("n.md", "[[C]]"), None);
    }

    #[test]
    fn new_targets_are_short() {
        let files = files(&["x/New name.md", "x/Two.md", "y/Two.md", "y/n.md"]);
        let target = |text, path| files.target("y/n.md", &link(text), path);
        assert_eq!(target("[[Old]]", "x/New name.md"), "New name");
        assert_eq!(target("[[Old.md]]", "x/New name.md"), "New name.md");
        assert_eq!(target("[[a/Old]]", "x/New name.md"), "x/New name");
        assert_eq!(target("[[Old]]", "x/Two.md"), "x/Two");
        assert_eq!(target("[a](Old.md)", "x/New name.md"), "New%20name.md");
        assert_eq!(target("[a](../a/Old.md)", "x/New name.md"), "../x/New%20name.md");
        assert_eq!(target("[a](<Old.md>)", "x/Two.md"), "../x/Two.md");
    }
}
