//! Changes of a text that a model describes: replacements, or a patch. A change happens completely or not at all.

use schemars::JsonSchema;
use serde::Deserialize;

#[derive(Deserialize, JsonSchema)]
pub struct Edit {
    /// The exact text to replace. It must be in the note one time, so add lines around it if necessary.
    pub old_text: String,
    pub new_text: String,
    /// Replaces the text in all places.
    #[serde(default)]
    pub replace_all: bool,
}

/// Makes the replacements one after another.
pub fn replace(text: &str, edits: &[Edit]) -> Result<String, String> {
    let mut text = text.to_owned();
    for (index, edit) in edits.iter().enumerate() {
        let number = index + 1;
        if edit.old_text.is_empty() {
            return Err(format!("Edit {number}: old_text is empty"));
        }
        match text.matches(&edit.old_text).count() {
            0 => {
                let lines: Vec<&str> = text.split('\n').collect();
                let wanted: Vec<&str> = edit.old_text.trim_matches('\n').split('\n').collect();
                return Err(format!("Edit {number}: old_text is not in the note.{}", similar(&lines, &wanted)));
            }
            1 => {}
            _ if edit.replace_all => {}
            count => {
                return Err(format!(
                    "Edit {number}: old_text is in the note {count} times. Add lines around it, or set replace_all."
                ));
            }
        }
        text = text.replace(&edit.old_text, &edit.new_text);
    }
    Ok(text)
}

/// A part of a patch.
#[derive(Default)]
struct Hunk<'a> {
    /// The first line in the old text, from 1. Models often count wrong, so it only helps to choose.
    line: Option<usize>,
    /// The kind of each line: a space, `-`, or `+`.
    lines: Vec<(char, &'a str)>,
}

impl<'a> Hunk<'a> {
    fn old(&self) -> Vec<&'a str> {
        self.lines.iter().filter(|(kind, _)| *kind != '+').map(|(_, line)| *line).collect()
    }
}

/// Applies a unified diff. The lines of the text end with `\n`.
pub fn patch(text: &str, patch: &str) -> Result<String, String> {
    let lines: Vec<&str> = text.split('\n').collect();
    let patch = patch.replace("\r\n", "\n");
    let hunks = parse(&patch)?;
    let mut places = Vec::with_capacity(hunks.len());
    let mut end = 0;
    for (index, hunk) in hunks.iter().enumerate() {
        let start = find(&lines, hunk, end).map_err(|error| format!("Hunk {}: {error}", index + 1))?;
        end = start + hunk.old().len();
        places.push(start);
    }

    let mut result: Vec<&str> = Vec::with_capacity(lines.len());
    let mut position = 0;
    for (hunk, start) in hunks.iter().zip(places) {
        result.extend(&lines[position..start]);
        result.extend(hunk.lines.iter().filter(|(kind, _)| *kind != '-').map(|(_, line)| *line));
        position = start + hunk.old().len();
    }
    result.extend(&lines[position..]);
    Ok(result.join("\n"))
}

fn parse(patch: &str) -> Result<Vec<Hunk<'_>>, String> {
    let lines: Vec<&str> = patch.trim_end_matches('\n').split('\n').collect();
    let names = |index: usize| {
        let starts = |index: usize, with: &str| lines.get(index).is_some_and(|line: &&str| line.starts_with(with));
        starts(index, "--- ") && starts(index + 1, "+++ ")
    };
    let mut hunks: Vec<Hunk> = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index];
        index += 1;
        if names(index - 1) && (hunks.is_empty() || lines.get(index + 1).is_some_and(|line| line.starts_with("@@"))) {
            if !hunks.is_empty() {
                return Err("The patch changes more than one file".into());
            }
            index += 1;
        } else if let Some(header) = line.strip_prefix("@@") {
            hunks.push(Hunk { line: old_line(header), ..Default::default() });
        } else if line.starts_with("*** ") || line.starts_with('\\') {
            // The lines around a patch of some agents, and "\ No newline at end of file".
        } else if hunks.is_empty() && (line.is_empty() || line.starts_with("diff ") || line.starts_with("index ")) {
            // The start of a patch from Git.
        } else {
            if hunks.is_empty() {
                hunks.push(Hunk::default());
            }
            let mut rest = line.chars();
            let kind = match rest.next() {
                Some(kind @ (' ' | '-' | '+')) => kind,
                // Some programs remove the space of an empty line.
                None => ' ',
                Some(_) => return Err(format!("Line {index} of the patch must start with a space, - or +: {line:?}")),
            };
            hunks.last_mut().expect("there is one").lines.push((kind, rest.as_str()));
        }
    }
    if hunks.iter().all(|hunk| hunk.lines.iter().all(|(kind, _)| *kind == ' ')) {
        return Err("The patch changes nothing".into());
    }
    Ok(hunks)
}

/// Reads 12 from ` -12,3 +12,4 @@`.
fn old_line(header: &str) -> Option<usize> {
    let digits = header.trim_start().strip_prefix('-')?;
    digits[..digits.find(|c: char| !c.is_ascii_digit()).unwrap_or(digits.len())].parse().ok()
}

/// Returns the index of the first line of a hunk. `after` is the end of the hunk before it.
fn find(lines: &[&str], hunk: &Hunk, after: usize) -> Result<usize, String> {
    let old = hunk.old();
    if old.is_empty() {
        // Only new lines. In this case, the number is the line before them.
        return match hunk.line {
            Some(line) if (after..=lines.len()).contains(&line) => Ok(line),
            _ if lines == [""] => Ok(0),
            _ => Err("it has only new lines, so add some lines of the note around them".into()),
        };
    }
    let places: Vec<usize> = (after..=lines.len().saturating_sub(old.len()))
        .filter(|&start| lines.get(start..start + old.len()) == Some(&old[..]))
        .collect();
    match places[..] {
        [place] => Ok(place),
        [] => Err(format!("its lines are not in the note.{}", similar(lines, &old))),
        _ => match hunk.line.and_then(|line| line.checked_sub(1)).filter(|line| places.contains(line)) {
            Some(place) => Ok(place),
            None => {
                let places: Vec<String> = places.iter().map(|place| (place + 1).to_string()).collect();
                Err(format!("its lines are in the note at the lines {}. Add more lines around.", places.join(", ")))
            }
        },
    }
}

/// Shows the part of the text that looks most like the lines, so that a model can correct itself.
fn similar(lines: &[&str], wanted: &[&str]) -> String {
    let score = |start: usize| {
        let pairs = lines[start..].iter().zip(wanted);
        pairs.map(|(line, wanted)| likeness(line, wanted)).sum::<usize>()
    };
    let best = (0..lines.len()).map(|start| (score(start), start)).max_by_key(|&(score, start)| (score, !start));
    let Some((_, start)) = best.filter(|(score, _)| *score > 0) else { return String::new() };
    let part = lines[start..].iter().take(wanted.len().min(20)).enumerate();
    let part: Vec<String> = part.map(|(index, line)| format!("{}: {line}", start + index + 1)).collect();
    format!(" The most similar lines are:\n{}", part.join("\n"))
}

/// The number of words that two lines share.
fn likeness(line: &str, wanted: &str) -> usize {
    let words: Vec<&str> = line.split_whitespace().collect();
    wanted.split_whitespace().filter(|word| words.contains(word)).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "# Title\n\none\ntwo\nthree\n\none\ntwo\nend\n";

    fn edit(old: &str, new: &str, replace_all: bool) -> Edit {
        Edit { old_text: old.into(), new_text: new.into(), replace_all }
    }

    #[test]
    fn replacements_must_be_clear() {
        assert_eq!(replace("a b c", &[edit("b", "x", false), edit("x c", "y", false)]).unwrap(), "a y");
        assert_eq!(replace("a a", &[edit("a", "b", true)]).unwrap(), "b b");
        assert!(replace("a a", &[edit("a", "b", false)]).unwrap_err().contains("2 times"));
        assert!(replace("a", &[edit("", "b", false)]).is_err());
        let error = replace(TEXT, &[edit("end", "x", false), edit("#  Title", "x", false)]).unwrap_err();
        assert!(error.starts_with("Edit 2") && error.ends_with("1: # Title"), "{error}");
    }

    #[test]
    fn patches_change_several_places() {
        let diff = "--- a/note.md\n+++ b/note.md\n@@ -1,3 +1,3 @@\n-# Title\n+# New\n \n one\n@@ -8,2 +8,3 @@\n two\n+more\n end\n";
        assert_eq!(patch(TEXT, diff).unwrap(), "# New\n\none\ntwo\nthree\n\none\ntwo\nmore\nend\n");
    }

    #[test]
    fn wrong_numbers_and_missing_headers_are_fine() {
        let new = TEXT.replace("three", "3");
        for diff in [
            "@@ -40,9 +1 @@\n two\n-three\n+3",
            "@@\n two\n-three\n+3\n\n one",
            "-three\n+3",
            "*** Begin Patch\n*** Update File: a.md\n@@\n-three\n+3\n*** End Patch",
            "diff --git a/a b/a\nindex 1..2 100644\n--- a/a\n+++ b/a\r\n@@ -5 +5 @@\r\n-three\r\n+3\r\n",
        ] {
            assert_eq!(patch(TEXT, diff).as_ref(), Ok(&new), "{diff}");
        }
    }

    #[test]
    fn unclear_places_need_the_right_number() {
        assert_eq!(patch(TEXT, "@@ -7,2 +7,2 @@\n one\n-two\n+2\n").unwrap(), TEXT.replace("two\nend", "2\nend"));
        let error = patch(TEXT, "@@ -6,2 +6,2 @@\n one\n-two\n+2\n").unwrap_err();
        assert!(error.contains("3, 7"), "{error}");
        // The second hunk can only be after the first one.
        assert_eq!(patch(TEXT, "@@\n-three\n+3\n@@\n-two\n+2").unwrap(), "# Title\n\none\ntwo\n3\n\none\n2\nend\n");
    }

    #[test]
    fn wrong_patches_say_what_is_wrong() {
        for (diff, message) in [
            ("@@\n-four\n+4", "not in the note"),
            ("@@\n-# title Title\n+x", "1: # Title"),
            ("@@\n one", "changes nothing"),
            ("@@\n+new", "only new lines"),
            ("@@\nthree", "must start with"),
            ("--- a\n+++ a\n@@\n-end\n+x\n--- b\n+++ b\n@@\n-one\n+x", "more than one file"),
        ] {
            let error = patch(TEXT, diff).unwrap_err();
            assert!(error.contains(message), "{error}");
        }
    }

    #[test]
    fn the_end_of_the_file_stays() {
        assert_eq!(patch("a\nb", "@@ -2 +2 @@\n-b\n\\ No newline at end of file\n+c").unwrap(), "a\nc");
        assert_eq!(patch("a\nb\n", "@@\n b\n+c").unwrap(), "a\nb\nc\n");
        assert_eq!(patch("", "@@ -0,0 +1 @@\n+a").unwrap(), "a\n");
        assert_eq!(patch("a\n", "@@ -1,0 +2 @@\n+b").unwrap(), "a\nb\n");
        assert_eq!(patch("---\na\n", "@@\n----\n+x\n a").unwrap(), "x\na\n");
    }
}
