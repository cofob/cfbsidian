//! Finds all files that a published note needs: the same as `plugin/src/collect.ts` in note-publish.

use std::{collections::BTreeMap, sync::LazyLock};

use regex::Regex;

use crate::{
    app::App,
    error::{Result, bad},
    links::Files,
    markdown,
    path::{extension, file_name, is_note, parent, without_md},
    vault::Entry,
};

/// Cloudflare refuses larger uploads.
const MAX_FILE: u64 = 95 * 1024 * 1024;

pub struct Source {
    /// The path in the share.
    pub path: String,
    /// The path in the vault.
    pub vault_path: String,
    pub mime: &'static str,
    pub size: u64,
    /// The content of notes and of SVG files, which can be different from the file.
    pub text: Option<String>,
}

pub struct Collected {
    /// The first one is the note itself.
    pub files: Vec<Source>,
    /// For each note: the target of a link as in the text, and the path in the share.
    pub links: BTreeMap<String, BTreeMap<String, String>>,
    /// Files that cannot be published, with the reason.
    pub skipped: Vec<(String, &'static str)>,
}

fn mime(path: &str) -> &'static str {
    match extension(path).as_str() {
        "md" => "text/markdown",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "svg" => "image/svg+xml",
        "bmp" => "image/bmp",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "mkv" => "video/x-matroska",
        "ogv" => "video/ogg",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "m4a" => "audio/mp4",
        "flac" => "audio/flac",
        "pdf" => "application/pdf",
        "txt" => "text/plain",
        _ => "application/octet-stream",
    }
}

fn has_drawing_name(path: &str) -> bool {
    let path = path.to_lowercase();
    path.ends_with(".excalidraw") || path.ends_with(".excalidraw.md")
}

fn is_drawing(path: &str, text: &str) -> bool {
    has_drawing_name(path) || (is_note(path) && markdown::property(text, "excalidraw-plugin").is_some())
}

/// The picture that the Excalidraw plugin can save next to a drawing.
fn exported(files: &Files, path: &str) -> Option<String> {
    let name = without_md(path);
    let short = name.strip_suffix(".excalidraw").unwrap_or(name);
    [format!("{name}.svg"), format!("{short}.svg")].iter().find_map(|path| files.get(path)).map(str::to_owned)
}

pub async fn collect(app: &App, root: Entry) -> Result<Collected> {
    if is_drawing(&root.path, root.text()?) {
        return bad("Only Obsidian can publish an Excalidraw drawing. A note with the drawing can be published here.");
    }
    if !is_note(&root.path) {
        return bad("Only notes can be published. Put a link to the file in a note.");
    }
    let vault = app.files().await?;
    let folder = match parent(&root.path) {
        "" => String::new(),
        folder => format!("{folder}/"),
    };
    let share_path = |path: &str| path.strip_prefix(&folder).map_or_else(|| format!("_assets/{path}"), str::to_owned);

    let mut result = Collected { files: Vec::new(), links: BTreeMap::new(), skipped: Vec::new() };
    // Paths in the vault, and the paths of their pictures or of themselves in the share.
    let mut known: BTreeMap<String, Option<String>> = BTreeMap::new();
    // Targets of links that become a part of the share only if something else needs them.
    let mut pending: Vec<(String, String, String)> = Vec::new();
    known.insert(root.path.clone(), Some(share_path(&root.path)));
    let mut queue = vec![root];
    let mut is_root = true;
    while let Some(note) = queue.pop() {
        let text = note.text()?;
        let source = share_path(&note.path);
        let start = markdown::properties(text).map_or(0, str::len);
        for link in markdown::parse(text).links.into_iter().filter(|link| link.range.start > start) {
            let Some(target) = vault.resolve(&note.path, &link).map(str::to_owned) else { continue };
            if !known.contains_key(&target) {
                let entry = if is_note(&target) { Some(app.read(&target).await?) } else { None };
                let drawing = entry.as_ref().map_or(Ok(has_drawing_name(&target)), |entry| {
                    entry.text().map(|text| is_drawing(&target, text))
                })?;
                if drawing {
                    let picture = exported(&vault, &target);
                    let path = picture.as_ref().map(|_| format!("{}.svg", without_md(&share_path(&target))));
                    if let (Some(picture), Some(path)) = (picture, &path) {
                        add_file(app, &mut result, &picture, path.clone()).await?;
                    } else {
                        result.skipped.push((target.clone(), "only Obsidian can make a picture of this drawing"));
                    }
                    known.insert(target.clone(), path);
                } else if let Some(entry) = entry {
                    // Notes that are only linked stay private.
                    if link.embed {
                        known.insert(target.clone(), Some(share_path(&target)));
                        queue.push(entry);
                    }
                } else {
                    let path = add_file(app, &mut result, &target, share_path(&target)).await?;
                    known.insert(target.clone(), path);
                }
            }
            pending.push((source.clone(), link.target, target));
        }
        let text = markdown::set_property(text, "share_link", None);
        let file = Source {
            path: source,
            vault_path: note.path.clone(),
            mime: mime(&note.path),
            size: text.len() as u64,
            text: Some(text),
        };
        // The published note is first, also before its own attachments.
        let position = if is_root { 0 } else { result.files.len() };
        result.files.insert(position, file);
        is_root = false;
    }
    for (note, target, path) in pending {
        if let Some(Some(path)) = known.get(&path) {
            result.links.entry(note).or_default().insert(target, path.clone());
        }
    }
    Ok(result)
}

/// Adds an attachment, and returns its path in the share, or None if it cannot be published.
async fn add_file(app: &App, result: &mut Collected, vault_path: &str, path: String) -> Result<Option<String>> {
    let entry = app.entry(vault_path).await?;
    if entry.size > MAX_FILE {
        result.skipped.push((vault_path.to_owned(), "the file is larger than 95 MB"));
        return Ok(None);
    }
    let mut file =
        Source { path, vault_path: vault_path.to_owned(), mime: mime(vault_path), size: entry.size, text: None };
    // Handwriting of the Ink plugin needs changes.
    if extension(vault_path) == "svg"
        && let Some(object) = app.bucket.get(vault_path).await?
        && let Ok(svg) = String::from_utf8(object.content)
        && let Some(svg) = clean_ink(&svg)
    {
        let name = file.path.len() - file_name(&file.path).len();
        if !file.path[name..].ends_with(".ink.svg") {
            file.path.truncate(file.path.len() - ".svg".len());
            file.path.push_str(".ink.svg");
        }
        file.size = svg.len() as u64;
        file.text = Some(svg);
    }
    let path = file.path.clone();
    result.files.push(file);
    Ok(Some(path))
}

/// Removes the data of the strokes, which can have megabytes, and makes the strokes dark, because Ink saves the colors
/// of the theme. The page changes them for its dark theme. None for all other pictures.
fn clean_ink(svg: &str) -> Option<String> {
    static METADATA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<metadata>.*?</metadata>").unwrap());
    static PATH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<path\b[^>]*>").unwrap());
    static ATTRIBUTE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)\b(fill|stroke)="([^"]*)""#).unwrap());
    static STYLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)\b(fill|stroke)\s*:\s*([^;"]+)"#).unwrap());
    let is_none = |value: &str| matches!(value.trim(), "none" | "transparent");

    let metadata = METADATA.find_iter(svg).find(|found| found.as_str().contains("<ink"))?;
    let svg = format!("{}{}", &svg[..metadata.start()], &svg[metadata.end()..]);
    let svg =
        PATH.replace_all(&svg, |path: &regex::Captures| {
            let path = ATTRIBUTE.replace_all(&path[0], |part: &regex::Captures| {
                if is_none(&part[2]) { part[0].to_owned() } else { format!("{}=\"#1e1e1e\"", &part[1]) }
            });
            STYLE
                .replace_all(&path, |part: &regex::Captures| {
                    if is_none(&part[2]) { part[0].to_owned() } else { format!("{}:#1e1e1e", &part[1]) }
                })
                .into_owned()
        });
    Some(svg.into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handwriting_is_cleaned() {
        let svg = r##"<svg><metadata><ink x="1">big</ink></metadata><path fill="#fff" stroke="none" style="stroke: red"/></svg>"##;
        let clean = r##"<svg><path fill="#1e1e1e" stroke="none" style="stroke:#1e1e1e"/></svg>"##;
        assert_eq!(clean_ink(svg).as_deref(), Some(clean));
        assert_eq!(clean_ink("<svg><metadata>other</metadata></svg>"), None);
    }
}
