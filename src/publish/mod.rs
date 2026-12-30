//! Publishes notes on a note-publish server. The property `share_link` of a note says where it is published, so the
//! Obsidian plugin, the devices, and agents all change the same share.

mod api;
mod collect;
mod crypt;

use std::{collections::HashSet, sync::LazyLock};

use anyhow::Context;
use regex::Regex;
use serde::Deserialize;
use serde_json::json;

use crate::{
    app::App,
    db::sql,
    error::{Error, Result, bad},
    markdown,
    path::{file_name, is_note, without_md},
    secret,
    vault::Entry,
};
use api::StoredFile;
use collect::{Collected, Source, collect};
use crypt::Secret;

pub use api::{Api, Share};

const PROPERTY: &str = "share_link";
/// Larger shares are read two times, so that the memory does not have all files at once.
const MAX_MEMORY: u64 = 64 * 1024 * 1024;

/// The slug and the key of a link.
type Link<'a> = (&'a str, Option<&'a str>);

/// Reads a link to a share on this server.
fn parse_link<'a>(link: &'a str, url: &str) -> Option<Link<'a>> {
    let rest = link.strip_prefix(url)?.strip_prefix("/s/")?;
    let (slug, key) = rest.split_once('#').map_or((rest, None), |(slug, key)| (slug, Some(key)));
    let slug = slug.trim_end_matches('/');
    let is_slug = !slug.is_empty() && slug.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'));
    is_slug.then_some((slug, key.filter(|key| !key.is_empty())))
}

/// A share, and the note with its link.
pub struct Published {
    pub share: Share,
    /// None if no visible note has the link. For example, the plugin can also publish folders.
    pub path: Option<String>,
    /// With the key, if it is known.
    pub url: String,
}

#[derive(Default)]
pub struct Options {
    pub encrypted: Option<bool>,
    pub history: Option<&'static str>,
    pub slug: Option<String>,
    pub message: Option<String>,
}

pub struct Files {
    /// Paths in the vault, and sizes.
    pub files: Vec<(String, u64)>,
    pub skipped: Vec<(String, &'static str)>,
}

pub struct Outcome {
    pub url: String,
    pub version: i64,
    pub files: Files,
    /// The note does not have the link, because of an error.
    pub link_is_missing: bool,
}

impl Collected {
    fn list(&self) -> Files {
        let files = self.files.iter().map(|file| (file.vault_path.clone(), file.size)).collect();
        Files { files, skipped: self.skipped.clone() }
    }
}

impl App {
    pub fn note_publish(&self) -> Result<&Api> {
        match &self.note_publish {
            Some(api) => Ok(api),
            None => bad("The server has no connection to note-publish"),
        }
    }

    /// The share link in a note. Copies of a note have the same link, and then the owner must decide.
    async fn share_link<'a>(&self, note: &'a Entry) -> Result<Option<Link<'a>>> {
        let url = &self.note_publish()?.url;
        let link = note.text.as_deref().and_then(|text| markdown::property(text, PROPERTY));
        let Some(link) = link.and_then(|link| parse_link(link, url)) else { return Ok(None) };
        let copies = self.notes_with_links().await?;
        match copies.iter().find(|(path, slug, _)| slug == link.0 && *path != note.path) {
            Some((copy, ..)) => bad(format!(
                "{} and {copy} have the same share_link. Remove it from the copy, and then try again.",
                note.path
            )),
            None => Ok(Some(link)),
        }
    }

    /// The path, the slug, and the link of all notes that are published.
    async fn notes_with_links(&self) -> Result<Vec<(String, String, String)>> {
        #[derive(Deserialize)]
        struct Row {
            path: String,
            text: String,
        }
        let url = &self.note_publish()?.url;
        let query = "SELECT path, text FROM file WHERE text IS NOT NULL AND instr(text, ?) ORDER BY path";
        let rows: Vec<Row> = self.db.all(sql!(query, format!("{url}/s/"))).await?;
        let published = rows.into_iter().filter(|row| is_note(&row.path)).filter_map(|row| {
            let link = markdown::property(&row.text, PROPERTY)?;
            let (slug, _) = parse_link(link, url)?;
            Some((row.path, slug.to_owned(), link.to_owned()))
        });
        Ok(published.collect())
    }

    /// All shares of the account, the newest first.
    pub async fn shares(&self) -> Result<Vec<Published>> {
        let api = self.note_publish()?;
        let notes = self.notes_with_links().await?;
        let published = |share: Share| {
            let note = notes.iter().find(|(_, slug, _)| *slug == share.slug);
            Published {
                path: note.map(|(path, ..)| path.clone()),
                url: note.map_or_else(|| format!("{}/s/{}", api.url, share.slug), |(.., link)| link.clone()),
                share,
            }
        };
        Ok(api.shares().await?.into_iter().map(published).collect())
    }

    /// Finds the share of a note, and its key.
    async fn share_of(&self, note: &Entry) -> Result<Option<(Share, Option<Secret>)>> {
        let Some((slug, key)) = self.share_link(note).await? else { return Ok(None) };
        let shares = self.note_publish()?.shares().await?;
        let Some(share) = shares.into_iter().find(|share| share.slug == slug) else { return Ok(None) };
        if share.encrypted == 0 {
            return Ok(Some((share, None)));
        }
        match key.map(Secret::new) {
            Some(Ok(key)) => Ok(Some((share, Some(key)))),
            _ => bad(format!("The share_link in {} has no valid key, so the share cannot change", note.path)),
        }
    }

    async fn published(&self, path: &str) -> Result<(Entry, Share, Option<Secret>)> {
        let note = self.read(path).await?;
        match self.share_of(&note).await? {
            Some((share, key)) => Ok((note, share, key)),
            None => bad(format!("{} is not published", note.path)),
        }
    }

    /// The files that `publish` would send.
    pub async fn preview(&self, path: &str) -> Result<Files> {
        self.note_publish()?;
        Ok(collect(self, self.read(path).await?).await?.list())
    }

    /// Publishes a note, or a new version of it.
    pub async fn publish(&self, path: &str, options: Options, actor: &str) -> Result<Outcome> {
        let api = self.note_publish()?;
        let note = self.read(path).await?;
        let path = note.path.clone();
        let old = self.share_of(&note).await?;
        if let Some((share, _)) = &old {
            if options.encrypted.is_some_and(|encrypted| encrypted != (share.encrypted != 0)) {
                return bad(
                    "The encryption of a share cannot change. Unpublish the note first. It will get a new link.",
                );
            }
            if options.slug.is_some() || options.history.is_some() {
                return bad("The note is published already. Change its slug and history with update_share.");
            }
        }
        let collected = collect(self, note).await?;
        let is_new = old.is_none();
        let (share, key) = match old {
            Some(old) => old,
            None => {
                let encrypted = options.encrypted.unwrap_or(true);
                let history = options.history.unwrap_or("none");
                let share = api.create(encrypted, history, options.slug.as_deref()).await?;
                (share, encrypted.then(Secret::random))
            }
        };
        let result = self.send(api, &share, key.as_ref(), &path, &collected, options.message.as_deref()).await;
        let version = match result {
            Ok(version) => version,
            Err(error) => {
                if is_new && let Err(error) = api.delete(share.id).await {
                    tracing::warn!("an empty share stays on the server: {error:?}");
                }
                return Err(error);
            }
        };
        let url = link(&api.url, &share.slug, key.as_ref());
        // Without the link nobody could open or change the share, so the agent gets it in any case.
        let saved = if is_new { self.write_link(&path, Some(&url), actor).await } else { Ok(()) };
        if let Err(error) = &saved {
            tracing::warn!("cannot write a share link: {error:?}");
        }
        Ok(Outcome { url, version, files: collected.list(), link_is_missing: saved.is_err() })
    }

    async fn write_link(&self, path: &str, link: Option<&str>, actor: &str) -> Result<()> {
        self.change(path, actor, None, |text| Ok(markdown::set_property(text, PROPERTY, link))).await.map(drop)
    }

    /// Uploads the files, and makes a version of them.
    async fn send(
        &self,
        api: &Api,
        share: &Share,
        key: Option<&Secret>,
        path: &str,
        collected: &Collected,
        message: Option<&str>,
    ) -> Result<i64> {
        let title = without_md(file_name(path));
        let id = |path: &str| key.map_or_else(|| path.to_owned(), |key| key.id(path));
        let encrypt = |content: Vec<u8>| key.map_or(Ok(content.clone()), |key| key.encrypt(&content));
        let entries = collected
            .files
            .iter()
            .map(|file| json!({ "path": file.path, "id": id(&file.path), "mime": file.mime, "size": file.size }));
        let index = collected.files.first().context("a share needs a file")?;
        let manifest = json!({
            "title": title,
            "index": index.path,
            "files": entries.collect::<Vec<_>>(),
            "links": collected.links,
        });

        let keep = collected.files.iter().map(|file| file.size).sum::<u64>() <= MAX_MEMORY;
        let mut stored = Vec::with_capacity(collected.files.len() + 1);
        let mut contents = Vec::with_capacity(collected.files.len() + 1);
        for file in &collected.files {
            let content = encrypt(self.content(file).await?)?;
            stored.push(StoredFile {
                path: id(&file.path),
                sha256: secret::hash(&content),
                size: content.len() as u64,
                mime: file.mime.to_owned(),
                role: if is_note(&file.path) { "md" } else { "asset" },
            });
            contents.push(keep.then_some(content));
        }
        let manifest = encrypt(manifest.to_string().into_bytes())?;
        stored.push(StoredFile {
            path: ".np/manifest.json".into(),
            sha256: secret::hash(&manifest),
            size: manifest.len() as u64,
            mime: "application/json".into(),
            role: "manifest",
        });
        contents.push(Some(manifest));

        let mut missing: HashSet<String> = api.missing(share.id, &stored).await?;
        for (index, content) in contents.into_iter().enumerate() {
            let hash = &stored[index].sha256;
            if missing.remove(hash) {
                let content = match content {
                    Some(content) => content,
                    None => encrypt(self.content(&collected.files[index]).await?)?,
                };
                api.upload(hash, content).await?;
            }
        }
        let mut version = json!({ "files": stored, "message": message });
        if key.is_none() {
            version["title"] = title.into();
            version["description"] = excerpt(index.text.as_deref().unwrap_or_default()).into();
        }
        api.commit(share.id, &version).await
    }

    async fn content(&self, file: &Source) -> Result<Vec<u8>> {
        if let Some(text) = &file.text {
            return Ok(text.clone().into_bytes());
        }
        match self.bucket.get(&file.vault_path).await? {
            Some(file) => Ok(file.content),
            None => bad(format!("The file {} does not exist anymore", file.vault_path)),
        }
    }

    /// Changes the address of a share, or what its readers see of the old versions. Returns the new link.
    pub async fn update_share(
        &self,
        path: &str,
        slug: Option<&str>,
        history: Option<&'static str>,
        actor: &str,
    ) -> Result<(String, bool)> {
        let (note, share, key) = self.published(path).await?;
        let api = self.note_publish()?;
        let new = api.update(share.id, slug, history).await?;
        let url = link(&api.url, &new.slug, key.as_ref());
        let saved = if new.slug == share.slug { Ok(()) } else { self.write_link(&note.path, Some(&url), actor).await };
        Ok((url, saved.is_err()))
    }

    /// Deletes a share, and removes its link from the note.
    pub async fn unpublish(&self, path: &str, actor: &str) -> Result<String> {
        let note = self.read(path).await?;
        let Some((slug, _)) = self.share_link(&note).await? else {
            return bad(format!("{} is not published", note.path));
        };
        let api = self.note_publish()?;
        // The owner could delete the share on the site. Then only the link is left.
        if let Some(share) = api.shares().await?.into_iter().find(|share| share.slug == slug) {
            api.delete(share.id).await?;
        }
        self.write_link(&note.path, None, actor).await?;
        Ok(note.path)
    }

    /// The link of a note that is published, without a question to the server.
    pub fn link_in<'a>(&self, text: &'a str) -> Option<&'a str> {
        let api = self.note_publish.as_ref()?;
        markdown::property(text, PROPERTY).filter(|link| parse_link(link, &api.url).is_some())
    }
}

fn link(url: &str, slug: &str, key: Option<&Secret>) -> String {
    let key = key.map(|key| format!("#{}", key.as_str())).unwrap_or_default();
    format!("{url}/s/{slug}{key}")
}

/// The beginning of a note for previews in chats.
fn excerpt(text: &str) -> String {
    static EMBED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"!\[\[[^\]]*\]\]|!\[[^\]]*\]\([^)]*\)").unwrap());
    // The text of a link is after `|`, or it is the name of the note.
    static LINK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\[\[(?:[^\]|]*\|)?([^\]]*)\]\]|\[([^\]]*)\]\([^)]*\)").unwrap());

    let start = markdown::properties(text).map_or(0, |properties| properties.lines().count() + 2);
    let lines = text.lines().skip(start).map(str::trim).filter(|line| !line.starts_with(['#', '`', '|']));
    let text = lines.take(50).collect::<Vec<_>>().join(" ");
    let text = LINK.replace_all(&EMBED.replace_all(&text, ""), "$1$2").replace(['*', '_', '=', '`', '>'], "");
    let words = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if words.chars().count() > 200 { words.chars().take(200).chain(['…']).collect() } else { words }
}

/// Checks the name of a history mode.
pub fn history(name: Option<&str>) -> Result<Option<&'static str>> {
    match name {
        None => Ok(None),
        Some("none") => Ok(Some("none")),
        Some("list") => Ok(Some("list")),
        Some("diff") => Ok(Some("diff")),
        Some(other) => Err(Error::BadRequest(format!("history must be none, list, or diff, and not {other}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_links_to_the_server_count() {
        let parse = |link| parse_link(link, "https://note.example.com");
        assert_eq!(parse("https://note.example.com/s/a-_1#key"), Some(("a-_1", Some("key"))));
        assert_eq!(parse("https://note.example.com/s/abc"), Some(("abc", None)));
        for link in
            ["https://note.example.com.evil.com/s/abc", "https://note.example.com/s/a/b#k", "https://x.y/s/abc", ""]
        {
            assert_eq!(parse(link), None, "{link}");
        }
    }

    #[test]
    fn excerpts_have_only_text() {
        assert_eq!(
            excerpt("---\na: b\n---\n# Title\n![[x.png]]\n**Bold** [[a/B|Link]] [x](y.md)\n\nmore"),
            "Bold Link x more"
        );
        assert_eq!(excerpt(&"я".repeat(300)).chars().count(), 201);
    }
}
