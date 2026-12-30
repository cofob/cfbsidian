//! The index of the bucket in the database.

use std::{collections::HashMap, time::Instant};

use anyhow::ensure;
use futures_util::{StreamExt, stream};
use serde::Deserialize;

use crate::{
    app::App,
    bucket::{File, Object},
    db::{Statement, sql},
    error::Result,
    markdown,
    path::{extension, fold, is_note, without_md},
    search,
    updates::{self, Kind},
};

/// The actor of all changes that come from the devices.
pub const OBSIDIAN: &str = "obsidian";
/// Larger files are attachments.
pub const MAX_TEXT: u64 = 2 * 1024 * 1024;
const DOWNLOADS: usize = 16;

/// Files that have text for agents.
pub fn is_text(path: &str) -> bool {
    const EXTENSIONS: &[&str] = &[
        "base", "bat", "c", "canvas", "cfg", "conf", "cpp", "css", "csv", "diff", "go", "h", "html", "ini", "java",
        "js", "json", "log", "lua", "md", "nix", "patch", "proto", "ps1", "py", "rs", "service", "sh", "sql", "srt",
        "tex", "toml", "ts", "tsv", "txt", "xml", "yaml", "yml",
    ];
    EXTENSIONS.contains(&extension(path).as_str())
}

/// What was different in the bucket.
pub struct Synced {
    pub changed: usize,
    pub removed: usize,
    /// Changed files that could not be loaded. The next sync tries them again.
    pub failed: usize,
}

#[derive(Deserialize)]
struct Known {
    path: String,
    version: String,
}

impl App {
    /// Compares the bucket with the index, and loads what is different.
    pub async fn sync(&self) -> Result<Synced> {
        self.sync_locked(&mut *self.changes.lock().await).await
    }

    /// Does the same, but only if the last time was too long ago. Of several calls at once, only the first one works.
    pub async fn sync_if_old(&self) -> Result<()> {
        let mut last = self.changes.lock().await;
        if last.is_some_and(|last| last.elapsed().as_secs() < self.config.sync_after) {
            return Ok(());
        }
        self.sync_locked(&mut last).await.map(drop)
    }

    async fn sync_locked(&self, last: &mut Option<Instant>) -> Result<Synced> {
        let start = Instant::now();
        let mut objects = self.bucket.list().await?;
        let known: Vec<Known> = self.db.all(sql!("SELECT path, version FROM file")).await?;
        ensure_files(&objects, known.len())?;
        let is_first = known.is_empty();
        objects.retain(|object| !self.rules.is_hidden(&object.path));

        let mut known: HashMap<String, String> = known.into_iter().map(|file| (file.path, file.version)).collect();
        objects.retain(|object| known.remove(&object.path).as_ref() != Some(&object.version));
        let mut result = Synced { changed: objects.len(), removed: known.len(), failed: 0 };
        for path in known.keys() {
            if self.rules.is_hidden(path) {
                // The configuration is new. This is no reason to keep the text.
                self.db.run(sql!("DELETE FROM file WHERE path = ?", path)).await?;
            } else {
                self.remove(path, OBSIDIAN).await?;
            }
        }

        let (texts, others): (Vec<_>, Vec<_>) =
            objects.into_iter().partition(|object| is_text(&object.path) && object.size <= MAX_TEXT);
        for object in &others {
            self.save(object, None, OBSIDIAN).await?;
        }
        let mut files = stream::iter(texts)
            .map(|object| async move { (self.bucket.get(&object.path).await, object) })
            .buffer_unordered(DOWNLOADS);
        while let Some((file, object)) = files.next().await {
            match file {
                Ok(Some(file)) => self.save_file(&file, OBSIDIAN).await?,
                // It disappeared after the list.
                Ok(None) => {}
                // The next run tries it again.
                Err(error) => {
                    result.failed += 1;
                    tracing::warn!("cannot load a file with {} bytes: {error:#}", object.size);
                }
            }
        }
        let Synced { changed, removed, .. } = result;
        if changed + removed > 0 {
            tracing::info!("{changed} files changed and {removed} disappeared in {:?}", start.elapsed());
        }
        if is_first {
            // The files were there before, so they are no news.
            self.db.run(sql!("DELETE FROM change")).await?;
        }
        *last = Some(start);
        Ok(result)
    }

    /// Stores the present version of a file. The caller holds the lock.
    pub async fn save_file(&self, file: &File, actor: &str) -> Result<()> {
        let text = std::str::from_utf8(&file.content)
            .ok()
            .filter(|text| is_text(&file.object.path) && file.object.size <= MAX_TEXT && !text.contains('\0'));
        self.save(&file.object, text, actor).await
    }

    pub async fn save(&self, object: &Object, text: Option<&str>, actor: &str) -> Result<()> {
        #[derive(Deserialize)]
        struct Old {
            version: String,
            text: Option<String>,
        }
        let query = "SELECT version, text FROM file WHERE path = ?";
        let old = self.db.optional::<Old>(sql!(query, object.path)).await?;
        let (is_same, diff) = match (old, text) {
            (Some(Old { text: Some(old), .. }), Some(new)) => (old == new, Some(updates::diff(&old, new))),
            (Some(old), _) => (old.version == object.version, None),
            (None, _) => (false, None),
        };
        let change = updates::remember(&object.path, Kind::Saved, diff, actor, object.modified);
        self.write(object, text, actor, (!is_same).then_some(change)).await
    }

    /// Stores a file that has a new path.
    pub async fn save_moved(&self, object: &Object, text: Option<&str>, actor: &str, from: &str) -> Result<()> {
        let now = jiff::Timestamp::now().as_second();
        let change = updates::remember(&object.path, Kind::MovedFrom(from), None, actor, now);
        self.write(object, text, actor, Some(change)).await
    }

    async fn write(&self, object: &Object, text: Option<&str>, actor: &str, change: Option<Statement>) -> Result<()> {
        let path = &object.path;
        let mut statements: Vec<Statement> = change.into_iter().collect();
        statements.extend([
            keep(path, text, actor, false),
            sql!(
                "INSERT INTO file (path, folded, size, version, modified, actor, text) VALUES (?, ?, ?, ?, ?, ?, ?)
                ON CONFLICT (path) DO UPDATE SET size = excluded.size, version = excluded.version,
                modified = excluded.modified, actor = excluded.actor, text = excluded.text",
                path,
                fold(path),
                object.size,
                object.version,
                object.modified,
                actor,
                text
            ),
            sql!("DELETE FROM tag WHERE file_id = (SELECT id FROM file WHERE path = ?)", path),
            sql!("DELETE FROM search WHERE rowid = (SELECT id FROM file WHERE path = ?)", path),
            sql!(
                "INSERT INTO search (rowid, title, body) SELECT id, ?, ? FROM file WHERE path = ?",
                search::index(without_md(path)),
                search::index(text.unwrap_or_default()),
                path
            ),
        ]);
        if let Some(text) = text.filter(|_| is_note(path)) {
            let tags = markdown::parse(text).tags.into_iter();
            statements.extend(
                tags.map(|tag| sql!("INSERT INTO tag (file_id, tag) SELECT id, ? FROM file WHERE path = ?", tag, path)),
            );
        }
        self.db.batch(statements).await.map(drop)
    }

    /// Removes a file from the index, and keeps its text in the history.
    pub async fn remove(&self, path: &str, actor: &str) -> Result<()> {
        let now = jiff::Timestamp::now().as_second();
        self.db.run(updates::remember(path, Kind::Deleted, None, actor, now)).await?;
        self.remove_moved(path, actor).await
    }

    /// Does the same for a file that is at another path now.
    pub async fn remove_moved(&self, path: &str, actor: &str) -> Result<()> {
        let delete = sql!("DELETE FROM file WHERE path = ?", path);
        self.db.batch(vec![keep(path, None, actor, true), delete]).await.map(drop)
    }
}

/// Copies the present text to the history if `text` is different. Obsidian stores a note again and again while a
/// person writes, so there is only one copy in each hour. But all texts of agents stay, and all texts before them.
fn keep(path: &str, text: Option<&str>, actor: &str, deleted: bool) -> Statement {
    sql!(
        "INSERT INTO revision (path, folded, text, actor, modified, replaced_by, deleted)
        SELECT path, folded, text, actor, modified, ?1, ?2 FROM file WHERE path = ?3 AND text IS NOT NULL
        AND (?2 OR (text IS NOT ?4 AND (?1 != ?5 OR actor != ?5 OR NOT EXISTS
        (SELECT 1 FROM revision r WHERE r.folded = file.folded AND r.replaced_at > unixepoch() - 3600))))",
        actor,
        deleted,
        path,
        text,
        OBSIDIAN
    )
}

/// An empty list is more often a mistake in the configuration than an empty vault.
fn ensure_files(objects: &[Object], known: usize) -> anyhow::Result<()> {
    ensure!(!objects.is_empty() || known == 0, "the bucket is empty, so the index stays as it is");
    Ok(())
}
