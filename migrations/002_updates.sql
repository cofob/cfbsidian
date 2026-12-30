-- What happened to the files, for read_updates.
CREATE TABLE change (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  path TEXT NOT NULL,
  -- "created", "changed", "deleted", or "moved".
  kind TEXT NOT NULL,
  -- The old path of a moved file.
  moved_from TEXT,
  -- What is different in a text, as a unified diff.
  diff TEXT,
  actor TEXT NOT NULL,
  -- The time of the change, and not of the sync that found it.
  at INTEGER NOT NULL
);
CREATE INDEX change_at ON change (at);

-- The last change that this connection got. Null before the first time.
ALTER TABLE oauth_grant ADD COLUMN last_change INTEGER;
