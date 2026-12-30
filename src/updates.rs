//! The news for agents: what changed in the vault since they looked the last time.

use std::{collections::BTreeMap, time::Duration};

use jiff::Timestamp;
use serde::Deserialize;
use similar::TextDiff;

use crate::{
    app::App,
    db::{Statement, sql},
    error::{Error, Result},
};

/// The characters of the diff of one change. Drawings and data can have very long lines.
const MAX_DIFF: usize = 4000;
/// The characters of all diffs in one answer.
const MAX_ANSWER: usize = 40_000;
/// Changes that one call looks at.
const MAX_ROWS: usize = 2000;

#[derive(Clone, Copy)]
pub enum Kind<'a> {
    /// Created or changed.
    Saved,
    Deleted,
    MovedFrom(&'a str),
}

/// Remembers a change. It must run before the file changes in the index, because it asks if the file is new.
pub fn remember(path: &str, kind: Kind, diff: Option<String>, actor: &str, at: i64) -> Statement {
    let (kind, from) = match kind {
        Kind::Saved => (None, None),
        Kind::Deleted => (Some("deleted"), None),
        Kind::MovedFrom(from) => (Some("moved"), Some(from)),
    };
    sql!(
        "INSERT INTO change (path, kind, moved_from, diff, actor, at) VALUES (?1, coalesce(?2,
        CASE WHEN EXISTS (SELECT 1 FROM file WHERE path = ?1) THEN 'changed' ELSE 'created' END), ?3, ?4, ?5, ?6)",
        path,
        kind,
        from,
        diff,
        actor,
        at
    )
}

/// The differences of two texts, with one line around each of them.
pub fn diff(old: &str, new: &str) -> String {
    let diff = TextDiff::configure().timeout(Duration::from_millis(300)).diff_lines(old, new);
    let text = diff.unified_diff().context_radius(1).to_string();
    if text.chars().count() > MAX_DIFF {
        return text.chars().take(MAX_DIFF).chain("\n… the rest is too long".chars()).collect();
    }
    text
}

/// All changes of one file together.
#[derive(Debug, PartialEq)]
pub struct Update {
    pub path: String,
    pub kind: String,
    pub moved_from: Option<String>,
    pub by: Vec<String>,
    /// The time of the last change.
    pub at: i64,
    pub diff: String,
}

#[derive(Default)]
pub struct Updates {
    /// The oldest first.
    pub updates: Vec<Update>,
    pub more: bool,
}

#[derive(Clone, Deserialize)]
struct Row {
    id: i64,
    path: String,
    kind: String,
    moved_from: Option<String>,
    diff: Option<String>,
    actor: String,
    at: i64,
}

impl App {
    /// The changes since the last call of this connection, or since a time. The next call goes on after them.
    pub async fn updates(&self, grant: i64, since: Option<i64>, limit: usize) -> Result<Updates> {
        #[derive(Deserialize)]
        struct Position {
            last_change: Option<i64>,
            created_at: i64,
        }
        let _guard = self.changes.lock().await;
        let query = "SELECT last_change, created_at FROM oauth_grant WHERE id = ?";
        let Position { last_change, created_at } = self.db.one(sql!(query, grant)).await?;
        // A new connection gets what happened after its approval.
        let (after, from) = match (since, last_change) {
            (Some(since), _) => (0, since),
            (None, Some(last)) => (last, 0),
            (None, None) => (0, created_at),
        };
        let query = "SELECT id, path, kind, moved_from, diff, actor, at FROM change WHERE id > ? AND at >= ?
            ORDER BY id LIMIT ?";
        let mut rows: Vec<Row> = self.db.all(sql!(query, after, from, MAX_ROWS + 1)).await?;
        let mut more = rows.len() > MAX_ROWS;
        rows.truncate(MAX_ROWS);
        if let Some(end) = end_of_page(&rows, limit) {
            rows.truncate(end);
            more = true;
        }

        // The position moves only if this connection knows all changes before it now.
        if let Some(last) = rows.last().map(|row| row.id) {
            let update = "UPDATE oauth_grant SET last_change = ?1 WHERE id = ?2 AND coalesce(last_change, 0) < ?1
                AND NOT EXISTS (SELECT 1 FROM change WHERE id > coalesce(last_change, 0) AND id < ?1 AND at < ?3
                AND (last_change IS NOT NULL OR at >= created_at))";
            self.db.run(sql!(update, last, grant, from)).await?;
        } else if last_change.is_none() && since.is_none() {
            let update = "UPDATE oauth_grant SET last_change = (SELECT coalesce(max(id), 0) FROM change) WHERE id = ?";
            self.db.run(sql!(update, grant)).await?;
        }
        rows.retain(|row| !self.rules.is_hidden(&row.path));
        Ok(Updates { updates: combine(rows), more })
    }
}

/// Returns the index of the first row that has one file too many.
fn end_of_page(rows: &[Row], limit: usize) -> Option<usize> {
    let mut paths = std::collections::HashSet::new();
    rows.iter().position(|row| paths.insert(&row.path) && paths.len() > limit)
}

/// Makes one update for each file.
fn combine(rows: Vec<Row>) -> Vec<Update> {
    let mut updates: BTreeMap<String, (i64, Update)> = BTreeMap::new();
    for row in rows {
        // The update follows a moved file.
        let old = updates.remove(row.moved_from.as_ref().unwrap_or(&row.path));
        let new = Update {
            path: row.path.clone(),
            kind: row.kind,
            moved_from: row.moved_from,
            by: vec![row.actor],
            at: row.at,
            diff: row.diff.unwrap_or_default(),
        };
        let update = match old {
            None => new,
            // Nobody saw this file.
            Some((_, old)) if old.kind == "created" && new.kind == "deleted" => continue,
            Some((_, old)) => {
                let kind = match (old.kind.as_str(), new.kind.as_str()) {
                    (_, "deleted") => "deleted",
                    ("deleted", _) => "changed",
                    ("created", _) => "created",
                    ("moved", _) | (_, "moved") => "moved",
                    _ => "changed",
                };
                let moved_from = if kind == "created" { None } else { old.moved_from.or(new.moved_from) };
                let mut by = old.by;
                by.extend(new.by);
                by.dedup();
                Update { kind: kind.into(), moved_from, by, diff: old.diff + &new.diff, ..new }
            }
        };
        updates.insert(row.path, (row.id, update));
    }
    let mut updates: Vec<_> = updates.into_values().collect();
    updates.sort_by_key(|(id, _)| *id);
    let mut length = 0;
    let shorten = |(_, mut update): (i64, Update)| {
        // The text of a new or deleted file is not a difference.
        if matches!(update.kind.as_str(), "created" | "deleted") {
            update.diff.clear();
        }
        length += update.diff.len();
        if length > MAX_ANSWER {
            update.diff = String::new();
        }
        update
    };
    updates.into_iter().map(shorten).collect()
}

/// Reads `2026-12-31`, which starts at midnight in UTC, or a time with a time zone.
pub fn parse_time(text: &str) -> Result<i64> {
    let text = text.trim();
    let is_date = text.len() == "2026-12-31".len();
    let time = if is_date { format!("{text}T00:00:00Z").parse() } else { text.parse::<Timestamp>() };
    time.map(Timestamp::as_second).map_err(|_| {
        Error::BadRequest(format!("{text:?} is not a time. Use 2026-12-31, or 2026-12-31T09:00:00+01:00."))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: i64, path: &str, kind: &str, moved_from: Option<&str>, diff: &str) -> Row {
        let (path, kind, actor) = (path.to_owned(), kind.to_owned(), "obsidian".to_owned());
        Row { id, path, kind, moved_from: moved_from.map(str::to_owned), diff: Some(diff.into()), actor, at: id }
    }

    #[test]
    fn changes_of_a_file_are_one_update() {
        let updates = combine(vec![
            row(1, "a", "changed", None, "1"),
            row(2, "b", "created", None, ""),
            row(3, "a", "changed", None, "2"),
            row(4, "b", "changed", None, "x"),
            row(5, "gone", "created", None, ""),
            row(6, "gone", "deleted", None, ""),
            row(7, "c", "moved", Some("a"), ""),
            row(8, "c", "changed", None, "3"),
            row(9, "again", "deleted", None, ""),
            row(10, "again", "created", None, ""),
            row(11, "new", "moved", Some("b"), ""),
        ]);
        let short: Vec<_> = updates
            .iter()
            .map(|update| (&*update.path, &*update.kind, update.moved_from.as_deref(), &*update.diff, update.at))
            .collect();
        assert_eq!(
            short,
            [("c", "moved", Some("a"), "123", 8), ("again", "changed", None, "", 10), ("new", "created", None, "", 11)]
        );
        assert_eq!(updates[0].by, ["obsidian"]);
    }

    #[test]
    fn pages_end_between_files() {
        let rows =
            [row(1, "a", "changed", None, ""), row(2, "b", "changed", None, ""), row(3, "a", "changed", None, "")];
        assert_eq!(end_of_page(&rows, 1), Some(1));
        assert_eq!(end_of_page(&rows, 2), None);
    }

    #[test]
    fn times_have_two_forms() {
        assert_eq!(parse_time("1970-01-02").unwrap(), 86_400);
        assert_eq!(parse_time(" 1970-01-01T01:00:10+01:00 ").unwrap(), 10);
        for text in ["yesterday", "2026-13-01", "2026-12-31T09:00:00", ""] {
            assert!(parse_time(text).is_err(), "{text}");
        }
    }

    #[test]
    fn long_differences_are_cut() {
        assert_eq!(diff("a\nb\nc\nd\n", "a\nb\nx\nd\n"), "@@ -2,3 +2,3 @@\n b\n-c\n+x\n d\n");
        assert!(diff("", &"long\n".repeat(5000)).ends_with("too long"));
    }
}
