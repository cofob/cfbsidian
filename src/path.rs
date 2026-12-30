//! Paths in the vault. All paths from agents go through this file.

use unicode_normalization::UnicodeNormalization;

use crate::error::{Result, bad};

/// Which files agents can see.
#[derive(Clone, Default)]
pub struct Rules {
    hidden: Vec<String>,
}

impl Rules {
    pub fn new(hidden: &[String]) -> Self {
        let hidden = hidden.iter().map(|path| fold(path.trim_matches('/'))).filter(|path| !path.is_empty());
        Self { hidden: hidden.collect() }
    }

    /// Names with a dot at the start are for programs. `.obsidian` even contains the keys of the bucket.
    pub fn is_hidden(&self, path: &str) -> bool {
        let folded = fold(path);
        path.split('/').any(|name| name.starts_with('.') || name.starts_with("_remotely-save-metadata-on-remote"))
            || self.hidden.iter().any(|hidden| is_inside(&folded, hidden))
    }

    /// Checks a path for a new file.
    pub fn new_path(&self, path: &str) -> Result<String> {
        let path: String = path.trim().trim_start_matches('/').nfc().collect();
        let is_bad = |name: &str| {
            name.is_empty()
                || name.len() > 200
                || name.ends_with([' ', '.'])
                || name.starts_with(' ')
                || name.contains(|c: char| c.is_control() || r#"\:*?"<>|"#.contains(c))
        };
        if path.len() > 900 || path.split('/').any(is_bad) {
            return bad(format!(
                "The path {path:?} is not valid. Some of your devices do not allow \\ : * ? \" < > | in names, or a \
                 dot or a space at the end."
            ));
        }
        if self.is_hidden(&path) {
            return bad(format!("The path {path} is hidden, so files cannot be there"));
        }
        Ok(path)
    }
}

/// The form for comparisons: devices have different rules for upper case and for composed characters.
pub fn fold(path: &str) -> String {
    path.nfc().collect::<String>().to_lowercase()
}

/// Whether a file is in a folder or is this path. Both must be folded. The empty folder is the vault.
pub fn is_inside(path: &str, folder: &str) -> bool {
    folder.is_empty() || path.strip_prefix(folder).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

pub fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

pub fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or_default()
}

pub fn is_note(path: &str) -> bool {
    extension(path) == "md"
}

/// In lower case, and empty if there is none.
pub fn extension(path: &str) -> String {
    file_name(path).rsplit_once('.').map(|(_, extension)| extension.to_lowercase()).unwrap_or_default()
}

/// The name of a note as links use it.
pub fn without_md(path: &str) -> &str {
    if is_note(path) { &path[..path.len() - 3] } else { path }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_paths_stay_hidden() {
        let rules = Rules::new(&["/My/Private/".into(), "Diary.md".into()]);
        for path in [
            ".obsidian/plugins/remotely-save/data.json",
            "a/.git/config",
            "My/Private/a.md",
            "my/private",
            "diary.md",
            "_remotely-save-metadata-on-remote.json",
        ] {
            assert!(rules.is_hidden(path), "{path}");
            assert!(rules.new_path(path).is_err(), "{path}");
        }
        for path in ["My/Private notes.md", "a.b/c.md", "_assets/a.png"] {
            assert!(!rules.is_hidden(path), "{path}");
        }
    }

    #[test]
    fn new_paths_work_on_all_devices() {
        let rules = Rules::default();
        assert_eq!(rules.new_path("/Папка/и\u{306}.md").unwrap(), "Папка/й.md");
        for path in ["", "a//b.md", "../a.md", "a/../b.md", "a/./b.md", "a:b.md", "a\\b.md", "a /b.md", "a\n.md", "a/"]
        {
            assert!(rules.new_path(path).is_err(), "{path:?}");
        }
    }

    #[test]
    fn folders_end_at_a_slash() {
        assert!(is_inside("a/b", "a") && is_inside("a", "a") && is_inside("a", ""));
        assert!(!is_inside("ab", "a"));
        assert_eq!((parent("a/b/c.md"), parent("c.md"), file_name("a/c.md")), ("a/b", "", "c.md"));
        assert_eq!((without_md("a/b.md"), extension("a.b/c")), ("a/b", String::new()));
    }
}
