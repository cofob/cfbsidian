//! Reads and changes files of the vault. The bucket always has the truth, and each change checks that it is the same
//! as before.

use serde::Deserialize;

use crate::{
    app::App,
    bucket::{Conflict, Expect, File, Newer},
    db::sql,
    error::{Error, Result, bad},
    index::{MAX_TEXT, OBSIDIAN, is_text},
    links::Files,
    markdown,
    path::{extension, file_name, fold},
};

/// A file in the index.
#[derive(Clone, Debug, Deserialize)]
pub struct Entry {
    pub path: String,
    pub size: u64,
    pub version: String,
    pub modified: i64,
    pub text: Option<String>,
}

impl Entry {
    pub fn text(&self) -> Result<&str> {
        match &self.text {
            Some(text) => Ok(text),
            None => bad(format!("{} is not a text file. Use read_attachment.", self.path)),
        }
    }
}

#[derive(Deserialize)]
struct PathRow {
    path: String,
}

/// What `rename` did.
pub struct Moved {
    pub path: String,
    /// Notes with new links.
    pub updated: Vec<String>,
    /// Notes whose links are still old.
    pub failed: Vec<String>,
}

impl App {
    /// All visible files.
    pub async fn files(&self) -> Result<Files> {
        let rows: Vec<PathRow> = self.db.all(sql!("SELECT path FROM file")).await?;
        Ok(Files::new(rows.into_iter().map(|row| row.path)))
    }

    /// Finds a file by its path, or by its name as in a link. A file that is new in the bucket is also found.
    pub async fn find(&self, path: &str) -> Result<String> {
        if let Some(path) = self.look_up(path).await? {
            return Ok(path);
        }
        self.sync().await?;
        if let Some(path) = self.look_up(path).await? {
            return Ok(path);
        }
        let name = fold(file_name(path.trim_matches('/')));
        let name = name.strip_suffix(".md").unwrap_or(&name);
        let query = "SELECT path FROM file WHERE instr(folded, ?) ORDER BY length(path) LIMIT 5";
        let similar: Vec<PathRow> = if name.is_empty() { Vec::new() } else { self.db.all(sql!(query, name)).await? };
        let similar: Vec<String> = similar.into_iter().map(|row| format!("\n{}", row.path)).collect();
        let hint = if similar.is_empty() { "" } else { " Similar files:" };
        bad(format!("There is no file {path}.{hint}{}", similar.concat()))
    }

    async fn look_up(&self, path: &str) -> Result<Option<String>> {
        let path = path.trim().trim_start_matches("[[").trim_end_matches("]]").trim_start_matches('/');
        // The exact path is first, because names can differ only in upper case.
        let query = "SELECT path FROM file WHERE path = ?1 OR folded = ?2 OR folded = ?2 || '.md'
            ORDER BY path = ?1 DESC, folded = ?2 DESC LIMIT 1";
        if let Some(row) = self.db.optional::<PathRow>(sql!(query, path, fold(path))).await? {
            return Ok(Some(row.path));
        }
        if path.is_empty() || path.contains('/') {
            return Ok(None);
        }
        let folded = fold(path);
        let query = "SELECT path FROM file WHERE substr(folded, -length(?1)) = ?1 OR substr(folded, -length(?2)) = ?2";
        let found: Vec<PathRow> = self.db.all(sql!(query, format!("/{folded}"), format!("/{folded}.md"))).await?;
        match &found[..] {
            [] => Ok(None),
            [row] => Ok(Some(row.path.clone())),
            rows => {
                let paths: Vec<_> = rows.iter().map(|row| row.path.as_str()).collect();
                bad(format!("There are several files {path}. Use one of these paths:\n{}", paths.join("\n")))
            }
        }
    }

    pub async fn entry(&self, path: &str) -> Result<Entry> {
        let query = "SELECT path, size, version, modified, text FROM file WHERE path = ?";
        self.db.one(sql!(query, path)).await
    }

    /// Reads the present version of a file.
    pub async fn read(&self, path: &str) -> Result<Entry> {
        let path = self.find(path).await?;
        let entry = self.entry(&path).await?;
        if entry.text.is_none() {
            return Ok(entry);
        }
        match self.bucket.get_newer(&path, &entry.version).await? {
            Newer::Same => Ok(entry),
            Newer::File(_) | Newer::Gone => {
                let _guard = self.changes.lock().await;
                // The file from above can be old after the wait for the lock.
                self.refresh(&path).await?;
                self.entry(&path).await
            }
        }
    }

    /// Loads a file into the index. The caller holds the lock.
    async fn refresh(&self, path: &str) -> Result<File> {
        let Some(file) = self.bucket.get(path).await? else {
            self.remove(path, OBSIDIAN).await?;
            return bad(format!("The file {path} does not exist anymore"));
        };
        if self.entry(path).await.ok().is_none_or(|entry| entry.version != file.object.version) {
            self.save_file(&file, OBSIDIAN).await?;
        }
        Ok(file)
    }

    /// Changes a text file. If a device is faster, `change` runs again with the new text.
    pub async fn change(
        &self,
        path: &str,
        actor: &str,
        version: Option<&str>,
        change: impl Fn(&str) -> Result<String>,
    ) -> Result<Entry> {
        let path = self.find(path).await?;
        let _guard = self.changes.lock().await;
        self.change_locked(&path, actor, version, change).await
    }

    async fn change_locked(
        &self,
        path: &str,
        actor: &str,
        version: Option<&str>,
        change: impl Fn(&str) -> Result<String>,
    ) -> Result<Entry> {
        let mut written: Option<String> = None;
        for _ in 0..5 {
            let file = self.refresh(path).await?;
            let old = self.entry(path).await?;
            let text = old.text()?;
            if written.as_deref() == Some(text) {
                // The answer to our own write was lost, and the second try found our text.
                return Ok(old);
            }
            if version.is_some_and(|version| version != short(&old.version)) {
                return bad(format!("{path} changed after you read it. Read it again."));
            }
            let new = with_same_line_ends(text, &change)?;
            if new == text {
                return Ok(old);
            }
            check_size(&new)?;
            match self.bucket.put(path, new.as_bytes(), Expect::Version(&old.version), Some(&file)).await {
                Ok(object) => {
                    self.save(&object, Some(&new), actor).await?;
                    return self.entry(path).await;
                }
                Err(error) if error.is::<Conflict>() => written = Some(new),
                Err(error) => return Err(error.into()),
            }
        }
        Err(Error::Conflict)
    }

    /// Creates a file with this content.
    pub async fn create(&self, path: &str, actor: &str, content: &[u8]) -> Result<Entry> {
        let path = self.rules.new_path(path)?;
        let _guard = self.changes.lock().await;
        self.check_free(&path).await?;
        match self.bucket.put(&path, content, Expect::Nothing, None).await {
            Ok(object) => {
                let text = std::str::from_utf8(content).ok().filter(|_| is_text(&path) && object.size <= MAX_TEXT);
                self.save(&object, text, actor).await?;
                self.entry(&path).await
            }
            Err(error) if error.is::<Conflict>() => bad(format!("The file {path} exists already")),
            Err(error) => Err(error.into()),
        }
    }

    /// Creates a text file. Without an extension, it becomes a note.
    pub async fn create_text(&self, path: &str, actor: &str, text: &str) -> Result<Entry> {
        let path = if is_text(path) { path.to_owned() } else { format!("{}.md", path.trim()) };
        check_size(text)?;
        self.create(&path, actor, text.as_bytes()).await
    }

    /// Many devices cannot have two files whose names differ only in upper case.
    async fn check_free(&self, path: &str) -> Result<()> {
        match self.db.optional::<PathRow>(sql!("SELECT path FROM file WHERE folded = ?", fold(path))).await? {
            Some(row) => bad(format!("The file {} exists already", row.path)),
            None => Ok(()),
        }
    }

    /// Deletes a text file, and returns its last version.
    pub async fn delete(&self, path: &str, actor: &str) -> Result<Entry> {
        let path = self.find(path).await?;
        let _guard = self.changes.lock().await;
        self.refresh(&path).await?;
        let entry = self.entry(&path).await?;
        if entry.text.is_none() {
            return bad(format!("{path} is not a text file, so it cannot be restored. Only the owner can delete it."));
        }
        self.bucket.delete(&path).await?;
        self.remove(&path, actor).await?;
        Ok(entry)
    }

    /// Moves a file, and changes all links that would break.
    pub async fn rename(&self, from: &str, to: &str, actor: &str) -> Result<Moved> {
        let from = self.find(from).await?;
        let mut to = to.trim().to_owned();
        if to.ends_with('/') {
            to.push_str(file_name(&from));
        } else if extension(&to) != extension(&from) {
            to = format!("{to}.{}", extension(&from));
        }
        let to = self.rules.new_path(to.trim_end_matches('.'))?;
        if fold(&from) == fold(&to) {
            return bad("The new path differs only in upper case. Some devices would delete the file.");
        }
        let _guard = self.changes.lock().await;
        self.check_free(&to).await?;
        self.refresh_any(&from).await?;
        let text = self.entry(&from).await?.text;

        let old_files = self.files().await?;
        match self.bucket.copy(&from, &to).await {
            Err(error) if error.is::<Conflict>() => return bad(format!("The file {to} exists already")),
            result => result?,
        }
        let Some(mut object) = self.bucket.head(&to).await? else { return Err(Error::Conflict) };
        object.path.clone_from(&to);
        self.save_moved(&object, text.as_deref(), actor, &from).await?;
        self.bucket.delete(&from).await?;
        self.remove_moved(&from, actor).await?;
        let new_files = self.files().await?;

        let (mut updated, mut failed) = (Vec::new(), Vec::new());
        let notes: Vec<Entry> = self
            .db
            .all(sql!(
                "SELECT path, size, version, modified, text FROM file WHERE text IS NOT NULL AND folded LIKE '%.md'"
            ))
            .await?;
        for note in notes {
            let old_path = if note.path == to { &from } else { &note.path };
            let relink = |text: &str| {
                markdown::replace_links(text, |link| {
                    let target = old_files.resolve(old_path, link)?;
                    let target = if target == from { to.as_str() } else { target };
                    (new_files.resolve(&note.path, link) != Some(target))
                        .then(|| new_files.target(&note.path, link, target))
                })
            };
            if note.text.as_deref().and_then(relink).is_none() {
                continue;
            }
            let change = |text: &str| Ok(relink(text).unwrap_or_else(|| text.to_owned()));
            match self.change_locked(&note.path, actor, None, change).await {
                Ok(_) => updated.push(note.path.clone()),
                Err(error) => {
                    tracing::warn!("cannot change the links of a note: {error:?}");
                    failed.push(note.path.clone());
                }
            }
        }
        Ok(Moved { path: to, updated, failed })
    }

    /// Checks that a file still exists, and loads it if it has text.
    async fn refresh_any(&self, path: &str) -> Result<()> {
        if is_text(path) {
            return self.refresh(path).await.map(drop);
        }
        if self.bucket.head(path).await?.is_none() {
            self.remove(path, OBSIDIAN).await?;
            return bad(format!("The file {path} does not exist anymore"));
        }
        Ok(())
    }

    /// Brings back a text from the history.
    pub async fn restore(&self, revision: i64, actor: &str) -> Result<Entry> {
        let revision = self.revision(revision).await?;
        let query = sql!("SELECT path FROM file WHERE folded = ?", fold(&revision.path));
        match self.db.optional::<PathRow>(query).await? {
            Some(row) => self.change(&row.path, actor, None, |_| Ok(revision.text.clone())).await,
            None => self.create(&revision.path, actor, revision.text.as_bytes()).await,
        }
    }

    pub async fn revision(&self, id: i64) -> Result<Revision> {
        let revision = self.db.optional::<Revision>(sql!("SELECT path, text FROM revision WHERE id = ?", id)).await?;
        match revision.filter(|revision| !self.rules.is_hidden(&revision.path)) {
            Some(revision) => Ok(revision),
            None => bad(format!("There is no revision {id}")),
        }
    }

    /// Links of a note. Those without a file are broken.
    pub async fn links_from(&self, note: &Entry) -> Result<Vec<(Option<String>, markdown::Link)>> {
        let files = self.files().await?;
        let find = |link: &markdown::Link| files.resolve(&note.path, link).map(str::to_owned);
        Ok(markdown::parse(note.text()?).links.into_iter().map(|link| (find(&link), link)).collect())
    }

    /// Notes with a link to this file, and the lines with the links.
    pub async fn links_to(&self, path: &str) -> Result<Vec<(String, Vec<(usize, String)>)>> {
        let files = self.files().await?;
        let query = "SELECT path, size, version, modified, text FROM file WHERE text IS NOT NULL ORDER BY path";
        let notes: Vec<Entry> = self.db.all(sql!(query)).await?;
        let mut result = Vec::new();
        for note in notes.iter().filter(|note| extension(&note.path) == "md") {
            let text = note.text()?;
            let links = markdown::parse(text).links;
            let mut lines: Vec<(usize, String)> = links
                .iter()
                .filter(|link| files.resolve(&note.path, link) == Some(path))
                .map(|link| {
                    let index = text[..link.range.start].matches('\n').count();
                    (index + 1, text.lines().nth(index).unwrap_or_default().trim().chars().take(300).collect())
                })
                .collect();
            lines.sort();
            lines.dedup();
            if !lines.is_empty() {
                result.push((note.path.clone(), lines));
            }
        }
        Ok(result)
    }
}

/// The version for agents: an ETag without its quotes.
pub fn short(version: &str) -> &str {
    version.trim_matches('"')
}

#[derive(Deserialize)]
pub struct Revision {
    pub path: String,
    pub text: String,
}

fn check_size(text: &str) -> Result<()> {
    if text.len() as u64 > MAX_TEXT { Err(Error::TooLarge) } else { Ok(()) }
}

/// Models write `\n`, but some notes have `\r\n` at the end of all lines.
fn with_same_line_ends(text: &str, change: impl Fn(&str) -> Result<String>) -> Result<String> {
    let ends = text.matches("\r\n").count();
    if ends == 0 || ends != text.matches('\n').count() {
        return change(text);
    }
    Ok(change(&text.replace("\r\n", "\n"))?.replace("\r\n", "\n").replace('\n', "\r\n"))
}
