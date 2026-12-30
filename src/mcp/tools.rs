use base64::{Engine, prelude::BASE64_STANDARD};
use futures_util::{FutureExt, future::BoxFuture};
use regex::RegexBuilder;
use schemars::{JsonSchema, generate::SchemaSettings};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};

use crate::{
    app::App,
    db::{flag, sql},
    edit::{self, Edit},
    error::{Error, Result, bad},
    files,
    index::{Synced, is_text},
    markdown,
    oauth::Rights,
    path::{fold, is_note, parent},
    publish::{self, Files, Options},
    search::Query,
    updates::{self, Update},
    vault::{Entry, short},
};

/// Models can see images up to about this size.
const MAX_IMAGE: u64 = 4 * 1024 * 1024;
/// The characters of a note in one answer. A model reads the rest with `lines`.
const MAX_ANSWER: usize = 60_000;

/// Who calls a tool.
pub struct Call {
    pub app: App,
    /// The connection.
    pub grant: i64,
    pub actor: String,
}

pub struct Tool {
    pub name: &'static str,
    access: &'static str,
    title: &'static str,
    description: &'static str,
    hints: &'static [&'static str],
    input: fn() -> Value,
    output: fn() -> Option<Value>,
    run: fn(Call, Value) -> BoxFuture<'static, Result<Value>>,
}

impl Tool {
    /// The entry in `tools/list`.
    pub fn describe(&self) -> Value {
        let hint = |name| self.hints.contains(&name);
        let mut tool = json!({
            "name": self.name,
            "title": self.title,
            "description": self.description.trim(),
            "inputSchema": (self.input)(),
            "annotations": {
                "title": self.title,
                "readOnlyHint": self.is_read_only(),
                "destructiveHint": hint("destructive"),
                "idempotentHint": self.is_read_only() || hint("idempotent"),
                "openWorldHint": hint("open_world"),
            },
        });
        if let Some(output) = (self.output)() {
            tool["outputSchema"] = output;
        }
        tool
    }

    fn is_read_only(&self) -> bool {
        self.access == "read"
    }

    pub fn is_allowed(&self, rights: Rights) -> bool {
        match self.access {
            "read" => true,
            "write" => rights.write,
            _ => rights.publish,
        }
    }

    /// Some tools need the connection to note-publish.
    pub fn exists(&self, app: &App) -> bool {
        app.note_publish.is_some() || !self.hints.contains(&"open_world")
    }

    /// Tools for one file ask the bucket for this file, and `vault_sync` always gets a new list. All others need a new list of files first.
    pub fn needs_all_files(&self) -> bool {
        !self.hints.contains(&"one_file")
    }

    /// Runs the tool and returns the result of `tools/call`.
    pub async fn call(&self, call: Call, arguments: Value) -> Result<Value> {
        (self.run)(call, arguments).await
    }
}

fn schema<T: JsonSchema>(settings: SchemaSettings) -> Value {
    let mut schema = settings.into_generator().into_root_schema_for::<T>().to_value();
    if let Some(schema) = schema.as_object_mut() {
        schema.remove("title");
        schema.remove("description");
        // A type without fields has no list of them.
        schema.entry("properties").or_insert_with(|| json!({}));
    }
    schema
}

/// The result of a tool: a value with a schema, or a list of content blocks.
trait Output {
    fn schema() -> Option<Value>;
    fn into_result(self) -> Result<Value>;
}

impl<T: Serialize + JsonSchema> Output for T {
    fn schema() -> Option<Value> {
        Some(schema::<T>(SchemaSettings::draft2020_12().for_serialize()))
    }

    fn into_result(self) -> Result<Value> {
        let value = serde_json::to_value(self)?;
        Ok(json!({ "content": [text_block(&value.to_string())], "structuredContent": value, "isError": false }))
    }
}

struct Content(Vec<Value>);

impl Output for Content {
    fn schema() -> Option<Value> {
        None
    }

    fn into_result(self) -> Result<Value> {
        Ok(json!({ "content": self.0, "isError": false }))
    }
}

pub fn text_block(text: &str) -> Value {
    json!({ "type": "text", "text": text })
}

/// Defines the arguments of a tool. Unknown arguments are errors, so that a model sees its mistake.
macro_rules! object {
    ($(#[$meta:meta])* $name:ident { $($(#[$field_meta:meta])* $field:ident: $type:ty),* $(,)? }) => {
        $(#[$meta])*
        #[derive(Deserialize, JsonSchema)]
        #[serde(deny_unknown_fields)]
        struct $name { $($(#[$field_meta])* $field: $type),* }
    };
}

object!(Nothing {});
object!(FilePath {
    /// Path of the file, or its name if no other file has it.
    path: String,
});
object!(Listing {
    /// Leave it out for the whole vault.
    folder: Option<String>,
    /// How many levels of folders to open. 1 shows only what is directly in the folder. Leave it out for all.
    depth: Option<usize>,
    /// Newest first, without folders. Good to find what changed lately.
    #[serde(default)]
    by_date: bool,
    /// 200 if you leave it out, and 1000 at most.
    limit: Option<usize>,
});
object!(Search {
    /// All words must be in the note, in any form. `"exact phrase"` and `-without` also work. Leave it out to list all
    /// notes with the tag.
    query: Option<String>,
    /// Only files in this folder.
    folder: Option<String>,
    /// Only notes with this tag or its subtags.
    tag: Option<String>,
    /// 10 if you leave it out, and 50 at most.
    limit: Option<usize>,
});
object!(Grep {
    /// A regular expression for one line.
    pattern: String,
    #[serde(default)]
    ignore_case: bool,
    /// Only files in this folder.
    folder: Option<String>,
    /// Lines to show before and after each match, 5 at most.
    #[serde(default)]
    context: usize,
    /// Matches in the answer: 50 if you leave it out, and 200 at most.
    limit: Option<usize>,
});
object!(NoteRead {
    /// Path of the note, or its name if no other note has it.
    path: String,
    /// Only the section with this heading and its subsections.
    section: Option<String>,
    /// Only these lines: `[first, last]`, from 1.
    lines: Option<[usize; 2]>,
});
object!(HistoryRead {
    /// Path of the note. It can be a deleted note.
    path: Option<String>,
    /// Gives the text of this revision.
    revision_id: Option<i64>,
});
object!(NewNote {
    /// For example `Folder/Note.md`. Folders appear by themselves.
    path: String,
    text: String,
});
object!(NoteEdit {
    path: String,
    /// Replacements, one after another. Give this or `patch`.
    #[serde(default)]
    edits: Vec<Edit>,
    /// A unified diff for this note. The lines with a space or `-` must be exactly as in the note. Line numbers can be
    /// wrong or missing if the place is clear. Give this or `edits`.
    patch: Option<String>,
});
object!(NoteAppend {
    path: String,
    /// Starts on a new line.
    text: String,
    /// Adds the text at the end of the section with this heading, and not at the end of the note.
    section: Option<String>,
});
object!(NoteWrite {
    path: String,
    /// The complete new text.
    text: String,
    /// The version from read_note. If the note has another version now, nothing changes.
    version: String,
});
object!(FileMove {
    path: String,
    /// The new path. With a slash at the end, it is a folder, and the file keeps its name.
    new_path: String,
});
object!(News {
    /// Leave it out to get what is new since your last call. Otherwise a day, `2026-12-31` in UTC, or a time with a time
    /// zone, `2026-12-31T09:00:00+01:00`.
    since: Option<String>,
    /// Files in the answer: 50 if you leave it out, and 200 at most.
    limit: Option<usize>,
});
object!(Publish {
    /// Path of the note, or its name if no other note has it.
    path: String,
    /// Publishes nothing, and only lists the files that would be public.
    #[serde(default)]
    preview: bool,
    /// Only for the first version. The server cannot read an encrypted note, and the key is in the link. True if you
    /// leave it out.
    encrypted: Option<bool>,
    /// Only for the first version. What readers see of old versions: `none`, `list`, or `diff`. `none` if you leave it out.
    history: Option<String>,
    /// Only for the first version. The last part of the address, 3 to 64 characters: letters, digits, `-`, and `_`.
    /// Random if you leave it out.
    slug: Option<String>,
    /// A message for the list of versions.
    message: Option<String>,
});
object!(ShareChange {
    /// Path of the published note.
    path: String,
    /// The new last part of the address. The old link stops to work.
    slug: Option<String>,
    /// What readers see of old versions: `none`, `list`, or `diff`.
    history: Option<String>,
});
object!(Restore {
    /// From note_history.
    revision_id: i64,
});

#[derive(Serialize, JsonSchema)]
struct FileInfo {
    path: String,
    /// In bytes.
    size: u64,
    modified: String,
}

#[derive(Serialize, JsonSchema)]
struct FileList {
    /// Folders that `depth` did not open.
    folders: Vec<FolderInfo>,
    files: Vec<FileInfo>,
    /// Files that are not in the answer because of `limit`.
    more: usize,
}

#[derive(Serialize, JsonSchema)]
struct FolderInfo {
    path: String,
    /// Files in it and in its folders.
    files: usize,
}

#[derive(Serialize, JsonSchema)]
struct Hits {
    notes: Vec<Hit>,
}

#[derive(Serialize, JsonSchema)]
struct Hit {
    path: String,
    modified: String,
    /// The best lines.
    lines: Vec<Line>,
}

#[derive(Serialize, JsonSchema)]
struct Line {
    line: usize,
    text: String,
}

#[derive(Serialize, JsonSchema)]
struct Matches {
    files: Vec<FileMatches>,
    /// There are more matches than `limit`.
    more: bool,
}

#[derive(Serialize, JsonSchema)]
struct FileMatches {
    path: String,
    /// The matches and the lines around them.
    lines: Vec<Line>,
}

#[derive(Serialize, JsonSchema)]
struct NoteInfo {
    path: String,
    version: String,
    modified: String,
    /// Lines in the whole note.
    lines: usize,
    /// The lines in this answer.
    first_line: usize,
    last_line: usize,
    tags: Vec<String>,
    /// With their lines.
    headings: Vec<Line>,
}

#[derive(Serialize, JsonSchema)]
struct Links {
    /// Files that this note links to.
    outgoing: Vec<String>,
    /// Links without a file.
    broken: Vec<String>,
    /// Notes that link to this file.
    incoming: Vec<FileMatches>,
}

#[derive(Serialize, JsonSchema)]
struct Sync {
    /// New and changed files.
    changed: usize,
    /// Files that do not exist anymore.
    removed: usize,
    /// Changed files that could not be loaded. The next sync tries them again.
    failed: usize,
}

#[derive(Serialize, JsonSchema)]
struct Tags {
    tags: Vec<Tag>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct Tag {
    tag: String,
    notes: usize,
}

#[derive(Serialize, JsonSchema)]
struct History {
    /// The newest first. Each one is a text that another version replaced.
    revisions: Vec<RevisionInfo>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct RevisionInfo {
    revision_id: i64,
    path: String,
    /// Characters in the text.
    length: usize,
    /// Who wrote the text: `obsidian` is a device of the owner, and `mcp:…` is an agent.
    written_by: String,
    #[serde(deserialize_with = "date")]
    written_at: String,
    replaced_by: String,
    #[serde(deserialize_with = "date")]
    replaced_at: String,
    /// The file was deleted or moved.
    #[serde(deserialize_with = "flag")]
    deleted: bool,
}

/// A file after a change.
#[derive(Serialize, JsonSchema)]
struct Changed {
    path: String,
    version: String,
    size: u64,
}

impl From<Entry> for Changed {
    fn from(Entry { path, version, size, .. }: Entry) -> Self {
        Self { path, version: short(&version).to_owned(), size }
    }
}

#[derive(Serialize, JsonSchema)]
struct MovedFile {
    path: String,
    /// Notes whose links are different now.
    updated_notes: Vec<String>,
    /// Notes whose links still have the old path, because of an error.
    failed_notes: Vec<String>,
}

#[derive(Serialize, JsonSchema)]
struct Deleted {
    path: String,
    /// The note is still published here, with its last version. Without the note, only the owner can remove the share.
    #[serde(skip_serializing_if = "Option::is_none")]
    still_published: Option<String>,
}

#[derive(Serialize, JsonSchema)]
struct NewsList {
    /// One for each file, the oldest first.
    updates: Vec<NewsItem>,
    /// There are more updates. Call the tool again without `since`.
    more: bool,
}

#[derive(Serialize, JsonSchema)]
struct NewsItem {
    path: String,
    /// `created`, `changed`, `moved`, or `deleted`.
    kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    moved_from: Option<String>,
    /// `obsidian` is a device of the owner, and `mcp:…` is an agent, also you.
    by: Vec<String>,
    /// The time of the last change.
    at: String,
    /// The differences of each change, one after another. It is missing for new files, for attachments, and if the answer
    /// is too long. Then read the note.
    #[serde(skip_serializing_if = "String::is_empty")]
    diff: String,
}

#[derive(Serialize, JsonSchema)]
struct Shares {
    shares: Vec<ShareInfo>,
}

#[derive(Serialize, JsonSchema)]
struct ShareInfo {
    /// The note with this share. Null if no note has the link, for example for a folder.
    path: Option<String>,
    /// Everybody with this link can read the note. The part after `#` is the key of an encrypted share.
    url: String,
    /// Null for encrypted shares and before the first version.
    title: Option<String>,
    encrypted: bool,
    /// What readers see of old versions: `none`, `list`, or `diff`.
    history: String,
    latest_version: Option<i64>,
    updated: String,
}

#[derive(Serialize, JsonSchema)]
struct Publication {
    /// False if this was only a preview.
    published: bool,
    /// Everybody with this link can read the note.
    url: Option<String>,
    version: Option<i64>,
    /// All files that readers get, with their paths in the vault.
    files: Vec<PublishedFile>,
    /// Files that the note shows, but that cannot be published.
    skipped: Vec<Skipped>,
    /// Something that the owner must know.
    warning: Option<&'static str>,
}

#[derive(Serialize, JsonSchema)]
struct PublishedFile {
    path: String,
    size: u64,
}

#[derive(Serialize, JsonSchema)]
struct Skipped {
    path: String,
    reason: &'static str,
}

#[derive(Serialize, JsonSchema)]
struct ShareLink {
    url: String,
    warning: Option<&'static str>,
}

#[derive(Serialize, JsonSchema)]
struct Upload {
    /// Send the file to this address with an HTTP PUT request. It works one time, for 10 minutes.
    url: String,
    /// The same as a shell command.
    command: String,
}

/// Makes the list of tools. The comment of a tool is its description for the model.
macro_rules! tools {
    ($(
        $(#[doc = $doc:literal])+
        $access:ident $name:ident($title:literal $(, $hint:ident)*) =
            |$call:ident, $input:ident: $type:ty| -> $output:ty $body:block
    )*) => {
        pub static TOOLS: &[Tool] = &[$(Tool {
            name: stringify!($name),
            access: stringify!($access),
            title: $title,
            description: concat!($($doc),+),
            hints: &[$(stringify!($hint)),*],
            input: || schema::<$type>(SchemaSettings::draft2020_12()),
            output: <$output as Output>::schema,
            run: |$call, arguments| {
                async move {
                    let $input: $type = match serde_json::from_value(arguments) {
                        Ok(input) => input,
                        Err(error) => return bad(format!("The arguments are not valid: {error}")),
                    };
                    let output: Result<$output> = async { $body }.await;
                    output?.into_result()
                }
                .boxed()
            },
        }),*];
    };
}

tools! {
    /// Lists files and folders.
    read list_files("List files") = |call, input: Listing| -> FileList {
        list(&call.app, input).await
    }

    /// Finds notes by words, tag, or folder, the best first. It knows the forms of Russian and English words. Changes
    /// from the last 30 seconds can be missing.
    read search_notes("Search notes") = |call, input: Search| -> Hits {
        search(&call.app, input).await
    }

    /// Finds lines in all text files with a regular expression. Changes from the last 30 seconds can be missing.
    read grep_notes("Grep notes") = |call, input: Grep| -> Matches {
        grep(&call.app, input).await
    }

    /// Reads a note or another text file. A long note comes in parts: read the next lines with `lines`.
    read read_note("Read note", one_file) = |call, input: NoteRead| -> Content {
        read(&call.app, input).await
    }

    /// Lists the links from a note and to it. For an attachment, it lists the notes that use it.
    read note_links("Note links") = |call, input: FilePath| -> Links {
        links(&call.app, &input.path).await
    }

    /// Lists all tags with the number of their notes.
    read list_tags("List tags") = |call, _input: Nothing| -> Tags {
        let query = "SELECT tag, count(*) AS notes FROM tag GROUP BY tag ORDER BY notes DESC, tag";
        Ok(Tags { tags: call.app.db.all(sql!(query)).await? })
    }

    /// Lists the old texts of a note, or gives one of them. Without arguments, it lists the last changes of all notes,
    /// also of deleted ones. Texts of agents are always there. Texts from the devices can be missing if they changed again soon.
    read note_history("Note history") = |call, input: HistoryRead| -> Content {
        history(&call.app, input).await
    }

    /// Tells what is new in the vault since the last call of this tool, or since a date: new, changed, moved, and deleted
    /// files, with the differences in notes. The server remembers the last call for each connection. The first call
    /// starts at the approval of the connection. Old updates stay for 90 days.
    read read_updates("Read updates") = |call, input: News| -> NewsList {
        let since = input.since.as_deref().map(updates::parse_time).transpose()?;
        let news = call.app.updates(call.grant, since, input.limit.unwrap_or(50).clamp(1, 200)).await?;
        let update = |Update { path, kind, moved_from, by, at, diff }| {
            NewsItem { path, kind, moved_from, by, at: time(at), diff }
        };
        Ok(NewsList { updates: news.updates.into_iter().map(update).collect(), more: news.more })
    }

    /// Gets an attachment. Images come directly. All files also come as a link that works for 10 minutes without a
    /// sign-in.
    read read_attachment("Read attachment", one_file) = |call, input: FilePath| -> Content {
        attachment(&call, &input.path).await
    }

    /// Loads all changes from the storage now. The other tools do this by themselves if the last time was more than 30
    /// seconds ago, so call it only if the owner changed something a moment ago. Changes on a device come to the storage
    /// about one minute later, and this tool cannot make that faster.
    read vault_sync("Sync vault", one_file) = |call, _input: Nothing| -> Sync {
        match call.app.sync().await {
            Ok(Synced { changed, removed, failed }) => Ok(Sync { changed, removed, failed }),
            Err(error) => {
                tracing::warn!("cannot read the bucket: {error:?}");
                bad("The storage did not answer, or its list of files is empty. Try again later.")
            }
        }
    }

    /// Creates a note or another text file. It is an error if the file exists.
    write create_note("Create note") = |call, input: NewNote| -> Changed {
        Ok(call.app.create_text(&input.path, &call.actor, &input.text).await?.into())
    }

    /// Changes parts of a note, with replacements or with a patch. If one part does not fit, nothing changes.
    write edit_note("Edit note", destructive, one_file) = |call, input: NoteEdit| -> Changed {
        let change = |text: &str| match (&input.edits[..], &input.patch) {
            ([], Some(patch)) => edit::patch(text, patch),
            ([_, ..], None) => edit::replace(text, &input.edits),
            _ => Err("Give either edits or patch".into()),
        };
        let change = |text: &str| change(text).map_err(Error::BadRequest);
        Ok(call.app.change(&input.path, &call.actor, None, change).await?.into())
    }

    /// Adds text at the end of a note or of a section.
    write append_note("Append to note", one_file) = |call, input: NoteAppend| -> Changed {
        let change = |text: &str| append(text, &input.text, input.section.as_deref());
        Ok(call.app.change(&input.path, &call.actor, None, change).await?.into())
    }

    /// Replaces the complete text of a note. For small changes, edit_note is better.
    write write_note("Write note", destructive, idempotent, one_file) = |call, input: NoteWrite| -> Changed {
        let change = |_: &str| Ok(input.text.clone());
        Ok(call.app.change(&input.path, &call.actor, Some(&input.version), change).await?.into())
    }

    /// Moves or renames a note or an attachment, and corrects the links in all notes.
    write move_file("Move file") = |call, input: FileMove| -> MovedFile {
        let moved = call.app.rename(&input.path, &input.new_path, &call.actor).await?;
        Ok(MovedFile { path: moved.path, updated_notes: moved.updated, failed_notes: moved.failed })
    }

    /// Deletes a note. Its text stays in note_history for 90 days. Links to it are not changed.
    write delete_note("Delete note", destructive, one_file) = |call, input: FilePath| -> Deleted {
        let note = call.app.delete(&input.path, &call.actor).await?;
        let still_published = note.text.as_deref().and_then(|text| call.app.link_in(text)).map(str::to_owned);
        Ok(Deleted { path: note.path, still_published })
    }

    /// Brings back an old text of a note, or a deleted note. The present text goes to the history.
    write restore_note("Restore note", destructive) = |call, input: Restore| -> Changed {
        Ok(call.app.restore(input.revision_id, &call.actor).await?.into())
    }

    /// Makes a link that uploads one new attachment, up to 50 MB. Then link to it in a note: `![[name.png]]`.
    write create_upload_url("Create upload URL") = |call, input: FilePath| -> Upload {
        let path = call.app.rules.new_path(&input.path)?;
        let url = files::link(&call.app, &path, true, &call.actor).await?;
        Ok(Upload { command: format!("curl -T FILE '{url}'"), url })
    }

    /// Lists the notes that are published on the web, with their links. Changes from the last 30 seconds can be missing.
    read list_shares("List shares", open_world) = |call, _input: Nothing| -> Shares {
        let shares = call.app.shares().await?.into_iter().map(|published| ShareInfo {
            path: published.path,
            url: published.url,
            title: published.share.title,
            encrypted: published.share.encrypted != 0,
            history: published.share.history_mode,
            latest_version: published.share.latest,
            updated: time(published.share.updated_at),
        });
        Ok(Shares { shares: shares.collect() })
    }

    /// Publishes a note on the web, or a new version of a published note, which keeps its link. Readers also get all
    /// pictures, files, and embedded notes that the note shows. Publish only what the owner asked for, and tell the
    /// owner the files. If the note can contain something private, call it with `preview` first.
    publish publish_note("Publish note", open_world) = |call, input: Publish| -> Publication {
        if input.preview {
            return Ok(publication(call.app.preview(&input.path).await?, None, false));
        }
        let options = Options {
            encrypted: input.encrypted,
            history: publish::history(input.history.as_deref())?,
            slug: input.slug,
            message: input.message,
        };
        let outcome = call.app.publish(&input.path, options, &call.actor).await?;
        Ok(publication(outcome.files, Some((outcome.url, outcome.version)), outcome.link_is_missing))
    }

    /// Changes the address of a published note, or what readers see of its old versions.
    publish update_share("Update share", destructive, idempotent, open_world) = |call, input: ShareChange| -> ShareLink {
        let history = publish::history(input.history.as_deref())?;
        if input.slug.is_none() && history.is_none() {
            return bad("Give a slug or a history");
        }
        let (url, is_missing) = call.app.update_share(&input.path, input.slug.as_deref(), history, &call.actor).await?;
        Ok(ShareLink { url, warning: is_missing.then_some(LINK_IS_MISSING) })
    }

    /// Removes a published note from the web, with all its versions. The note stays in the vault. The link never works
    /// again, also if the note is published one more time.
    publish unpublish_note("Unpublish note", destructive, open_world) = |call, input: FilePath| -> Deleted {
        Ok(Deleted { path: call.app.unpublish(&input.path, &call.actor).await?, still_published: None })
    }
}

const LINK_IS_MISSING: &str = "The link could not be written to the note. Set the property share_link of the note to this url, or the share is lost.";

fn publication(files: Files, outcome: Option<(String, i64)>, link_is_missing: bool) -> Publication {
    let (url, version) = outcome.unzip();
    Publication {
        published: url.is_some(),
        url,
        version,
        files: files.files.into_iter().map(|(path, size)| PublishedFile { path, size }).collect(),
        skipped: files.skipped.into_iter().map(|(path, reason)| Skipped { path, reason }).collect(),
        warning: link_is_missing.then_some(LINK_IS_MISSING),
    }
}

fn time(seconds: i64) -> String {
    jiff::Timestamp::from_second(seconds).unwrap_or_default().to_string()
}

fn date<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    i64::deserialize(deserializer).map(time)
}

/// The folder for comparisons, with a slash at the end, or an empty text for the whole vault.
fn prefix(folder: Option<&str>) -> String {
    match fold(folder.unwrap_or_default().trim().trim_matches('/')).as_str() {
        "" | "." => String::new(),
        folder => format!("{folder}/"),
    }
}

async fn list(app: &App, input: Listing) -> Result<FileList> {
    #[derive(Deserialize)]
    struct Row {
        path: String,
        size: u64,
        modified: i64,
    }
    let folder = prefix(input.folder.as_deref());
    let order = if input.by_date { "modified DESC, path" } else { "path" };
    let query =
        format!("SELECT path, size, modified FROM file WHERE substr(folded, 1, length(?1)) = ?1 ORDER BY {order}");
    let rows: Vec<Row> = app.db.all(sql!(query, folder)).await?;
    if rows.is_empty() && !folder.is_empty() {
        return bad(format!("There is no folder {}", input.folder.unwrap_or_default()));
    }
    // The lower case of a name can have another length, so only the number of names is safe.
    let level = folder.matches('/').count();
    let depth = input.depth.filter(|_| !input.by_date).unwrap_or(usize::MAX).max(1);
    let (mut files, mut folders) = (Vec::new(), Vec::<FolderInfo>::new());
    for row in rows {
        let folders_inside = parent(&row.path).split('/').filter(|name| !name.is_empty()).count() - level;
        if folders_inside < depth {
            files.push(FileInfo { path: row.path, size: row.size, modified: time(row.modified) });
            continue;
        }
        let path = row.path.split('/').take(level + depth).collect::<Vec<_>>().join("/");
        match folders.last_mut().filter(|folder| folder.path == path) {
            Some(folder) => folder.files += 1,
            None => folders.push(FolderInfo { path, files: 1 }),
        }
    }
    let more = files.len().saturating_sub(input.limit.unwrap_or(200).clamp(1, 1000));
    files.truncate(files.len() - more);
    Ok(FileList { folders, files, more })
}

async fn search(app: &App, input: Search) -> Result<Hits> {
    #[derive(Deserialize)]
    struct Row {
        path: String,
        modified: i64,
        text: Option<String>,
    }
    let query = input.query.as_deref().map(str::trim).filter(|query| !query.is_empty());
    let query = match query {
        Some(text) => match Query::new(text) {
            Some(query) => Some(query),
            None => return bad("The query has no words. Use grep_notes for other characters."),
        },
        None => None,
    };
    let tag = input.tag.as_deref().map(|tag| tag.trim().trim_matches(['#', '/']).to_lowercase());
    if query.is_none() && tag.is_none() {
        return bad("Give a query or a tag");
    }
    let (table, order) = match query {
        Some(_) => ("search JOIN file f ON f.id = search.rowid AND search MATCH ?1", "bm25(search, 5.0, 1.0)"),
        None => ("file f", "f.modified DESC"),
    };
    let sql = format!(
        "SELECT f.path, f.modified, f.text FROM {table} WHERE coalesce(?1, '') IS NOT NULL
        AND substr(f.folded, 1, length(?2)) = ?2 AND (?3 IS NULL OR EXISTS (SELECT 1 FROM tag
        WHERE file_id = f.id AND (tag = ?3 OR substr(tag, 1, length(?3) + 1) = ?3 || '/')))
        ORDER BY {order} LIMIT ?4"
    );
    let limit = input.limit.unwrap_or(10).clamp(1, 50);
    let fts = query.as_ref().map(|query| &query.fts);
    let rows: Vec<Row> = app.db.all(sql!(sql, fts, prefix(input.folder.as_deref()), tag, limit)).await?;
    let lines = |row: &Row| match (&query, &row.text) {
        (Some(query), Some(text)) => query.lines(text, 3),
        _ => Vec::new(),
    };
    let hit = |row: Row| Hit {
        lines: lines(&row).into_iter().map(|(line, text)| Line { line, text }).collect(),
        path: row.path,
        modified: time(row.modified),
    };
    Ok(Hits { notes: rows.into_iter().map(hit).collect() })
}

async fn grep(app: &App, input: Grep) -> Result<Matches> {
    #[derive(Deserialize)]
    struct Row {
        path: String,
        text: String,
    }
    let regex = RegexBuilder::new(&input.pattern).case_insensitive(input.ignore_case).build();
    let regex = regex.map_err(|error| Error::BadRequest(format!("The pattern is not valid: {error}")))?;
    let query =
        "SELECT path, text FROM file WHERE text IS NOT NULL AND substr(folded, 1, length(?1)) = ?1 ORDER BY path";
    let rows: Vec<Row> = app.db.all(sql!(query, prefix(input.folder.as_deref()))).await?;
    let (limit, context) = (input.limit.unwrap_or(50).clamp(1, 200), input.context.min(5));
    let search = move || {
        let (mut files, mut count) = (Vec::new(), 0);
        for row in rows {
            let lines: Vec<&str> = row.text.lines().collect();
            let mut shown: Vec<usize> = Vec::new();
            for (index, _) in lines.iter().enumerate().filter(|(_, line)| regex.is_match(line)) {
                if count == limit {
                    break;
                }
                count += 1;
                let start = index.saturating_sub(context).max(shown.last().map_or(0, |last| last + 1));
                shown.extend(start..=(index + context).min(lines.len() - 1));
            }
            if !shown.is_empty() {
                let line = |index: usize| Line { line: index + 1, text: lines[index].chars().take(400).collect() };
                files.push(FileMatches { path: row.path, lines: shown.into_iter().map(line).collect() });
            }
            if count == limit {
                return Matches { files, more: true };
            }
        }
        Matches { files, more: false }
    };
    Ok(tokio::task::spawn_blocking(search).await?)
}

async fn read(app: &App, input: NoteRead) -> Result<Content> {
    let entry = app.read(&input.path).await?;
    let text = entry.text()?;
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let range = match (&input.section, input.lines) {
        (Some(section), None) => markdown::section(text, section).map_err(Error::BadRequest)?,
        (None, Some([first, last])) => {
            if first == 0 || first > last || first > lines.len().max(1) {
                return bad(format!("The note has the lines 1 to {}", lines.len()));
            }
            first - 1..last.min(lines.len())
        }
        (None, None) => 0..lines.len(),
        (Some(_), Some(_)) => return bad("Give either section or lines"),
    };
    let mut end = range.start;
    let mut length = 0;
    for line in &lines[range.clone()] {
        length += line.chars().count();
        // One line always comes, also if it is too long.
        if length > MAX_ANSWER && end > range.start {
            break;
        }
        end += 1;
    }
    let part: String = lines[range.start..end].concat();
    let note = if is_note(&entry.path) { markdown::parse(text) } else { markdown::Note::default() };
    let heading = |heading: markdown::Heading| Line {
        line: heading.line + 1,
        text: format!("{} {}", "#".repeat(heading.level), heading.text),
    };
    let info = NoteInfo {
        version: short(&entry.version).to_owned(),
        modified: time(entry.modified),
        lines: lines.len(),
        first_line: range.start + 1,
        last_line: end,
        tags: note.tags.into_iter().collect(),
        headings: note.headings.into_iter().map(heading).collect(),
        path: entry.path,
    };
    let mut blocks = vec![text_block(&serde_json::to_string(&info)?), text_block(&part)];
    if end < range.end {
        blocks.push(text_block(&format!("There is more text. Read on with lines [{}, {}].", end + 1, range.end)));
    }
    Ok(Content(blocks))
}

async fn links(app: &App, path: &str) -> Result<Links> {
    let entry = app.read(path).await?;
    let (mut outgoing, mut broken) = (Vec::new(), Vec::new());
    if is_note(&entry.path) {
        for (file, link) in app.links_from(&entry).await? {
            let (list, item) = match file {
                Some(file) => (&mut outgoing, file),
                None => (&mut broken, link.target),
            };
            if !list.contains(&item) {
                list.push(item);
            }
        }
    }
    let incoming = app.links_to(&entry.path).await?.into_iter().map(|(path, lines)| FileMatches {
        path,
        lines: lines.into_iter().map(|(line, text)| Line { line, text }).collect(),
    });
    Ok(Links { outgoing, broken, incoming: incoming.collect() })
}

async fn history(app: &App, input: HistoryRead) -> Result<Content> {
    if let Some(id) = input.revision_id {
        let revision = app.revision(id).await?;
        return Ok(Content(vec![
            text_block(&json!({ "path": revision.path }).to_string()),
            text_block(&revision.text),
        ]));
    }
    let query = "SELECT id AS revision_id, path, length(text) AS length, actor AS written_by, modified AS written_at,
        replaced_by, replaced_at, deleted FROM revision WHERE ?1 IS NULL OR folded = ?1 OR folded = ?1 || '.md'
        ORDER BY id DESC LIMIT 50";
    // A deleted note has no file, so the path from the model is good enough.
    let path = match &input.path {
        Some(path) => Some(fold(&app.find(path).await.unwrap_or_else(|_| path.trim_matches('/').to_owned()))),
        None => None,
    };
    let mut revisions: Vec<RevisionInfo> = app.db.all(sql!(query, path)).await?;
    revisions.retain(|revision| !app.rules.is_hidden(&revision.path));
    Ok(Content(vec![text_block(&serde_json::to_string(&History { revisions })?)]))
}

fn append(text: &str, new: &str, section: Option<&str>) -> Result<String> {
    let new = new.trim_end_matches('\n');
    let join = |before: &str, after: &str| {
        let line_end = if before.is_empty() || before.ends_with('\n') { "" } else { "\n" };
        format!("{before}{line_end}{new}\n{after}")
    };
    let Some(section) = section else { return Ok(join(text, "")) };
    let range = markdown::section(text, section).map_err(Error::BadRequest)?;
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    // Empty lines before the next heading stay there.
    let mut end = range.end;
    while end > range.start + 1 && lines[end - 1].trim().is_empty() {
        end -= 1;
    }
    Ok(join(&lines[..end].concat(), &lines[end..].concat()))
}

async fn attachment(call: &Call, path: &str) -> Result<Content> {
    let path = call.app.find(path).await?;
    let entry = call.app.entry(&path).await?;
    let mime = files::mime(&path);
    let uri = files::link(&call.app, &path, false, &call.actor).await?;
    let name = crate::path::file_name(&path);
    let mut blocks =
        vec![json!({ "type": "resource_link", "uri": uri, "name": name, "mimeType": mime, "size": entry.size })];
    if matches!(mime.as_str(), "image/png" | "image/jpeg" | "image/gif" | "image/webp") {
        if entry.size <= MAX_IMAGE {
            let file = call.app.bucket.get(&path).await?.ok_or(Error::NotFound)?;
            blocks.push(json!({ "type": "image", "data": BASE64_STANDARD.encode(file.content), "mimeType": mime }));
        } else {
            blocks.push(text_block("The image is too large to show it here. Download it from the link."));
        }
    } else if is_text(&path) {
        blocks.push(text_block("This is a text file. Read it with read_note."));
    }
    Ok(Content(blocks))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_goes_to_the_end_of_a_section() {
        let text = "# A\none\n\n## B\ntwo\n\n# C\nthree";
        let append = |section| append(text, "new\n", section).unwrap();
        assert_eq!(append(None), format!("{text}\nnew\n"));
        assert_eq!(append(Some("B")), "# A\none\n\n## B\ntwo\nnew\n\n# C\nthree");
        assert_eq!(append(Some("A")), "# A\none\n\n## B\ntwo\nnew\n\n# C\nthree");
        assert_eq!(append(Some("C")), format!("{text}\nnew\n"));
    }

    #[test]
    fn descriptions_and_schemas_are_complete() {
        for tool in TOOLS {
            let tool = tool.describe();
            assert_eq!(tool["inputSchema"]["type"], "object", "{tool}");
            assert!(tool["description"].as_str().is_some_and(|text| text.len() > 20), "{tool}");
        }
        let count = |access| TOOLS.iter().filter(|tool| tool.access == access).count();
        assert_eq!([count("read"), count("write"), count("publish")], [11, 8, 3]);
    }
}
