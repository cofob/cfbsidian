-- The index of the bucket. It can be made again at any time.
CREATE TABLE file (
  id INTEGER PRIMARY KEY,
  path TEXT NOT NULL UNIQUE,
  -- The path for comparisons.
  folded TEXT NOT NULL,
  size INTEGER NOT NULL,
  -- The ETag of the object.
  version TEXT NOT NULL,
  modified INTEGER NOT NULL,
  -- Who wrote this version: "obsidian", or "mcp:" and the name of a client.
  actor TEXT NOT NULL,
  -- Null for attachments.
  text TEXT
);
CREATE INDEX file_folded ON file (folded);
CREATE INDEX file_modified ON file (modified);

CREATE TABLE tag (
  file_id INTEGER NOT NULL REFERENCES file ON DELETE CASCADE,
  tag TEXT NOT NULL,
  PRIMARY KEY (tag, file_id)
) WITHOUT ROWID;
CREATE INDEX tag_file ON tag (file_id);

-- Stems of words. The row ID is the ID of the file.
CREATE VIRTUAL TABLE search USING fts5 (
  title, body, content = '', contentless_delete = 1, tokenize = 'unicode61 remove_diacritics 0'
);
CREATE TRIGGER file_delete AFTER DELETE ON file BEGIN
  DELETE FROM search WHERE rowid = old.id;
END;

-- Texts that another version replaced.
CREATE TABLE revision (
  id INTEGER PRIMARY KEY,
  path TEXT NOT NULL,
  folded TEXT NOT NULL,
  text TEXT NOT NULL,
  -- Who wrote this text, and when.
  actor TEXT NOT NULL,
  modified INTEGER NOT NULL,
  replaced_by TEXT NOT NULL,
  replaced_at INTEGER NOT NULL DEFAULT (unixepoch()),
  deleted INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX revision_folded ON revision (folded, id);
CREATE INDEX revision_replaced ON revision (replaced_at);

CREATE TABLE session (
  hash TEXT PRIMARY KEY,
  expires_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE login_flow (
  hash TEXT PRIMARY KEY,
  nonce TEXT NOT NULL,
  verifier TEXT NOT NULL,
  return_to TEXT NOT NULL,
  expires_at INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE oauth_client (
  id TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  redirect_uris TEXT NOT NULL,
  created_at INTEGER NOT NULL DEFAULT (unixepoch())
);
CREATE TABLE oauth_request (
  id TEXT PRIMARY KEY,
  client_id TEXT NOT NULL REFERENCES oauth_client ON DELETE CASCADE,
  redirect_uri TEXT NOT NULL,
  state TEXT,
  scope TEXT NOT NULL,
  challenge TEXT NOT NULL,
  expires_at INTEGER NOT NULL
);
CREATE TABLE oauth_grant (
  id INTEGER PRIMARY KEY,
  client_id TEXT NOT NULL REFERENCES oauth_client ON DELETE CASCADE,
  scope TEXT NOT NULL,
  created_at INTEGER NOT NULL DEFAULT (unixepoch()),
  last_used_at INTEGER
);
CREATE TABLE oauth_code (
  hash TEXT PRIMARY KEY,
  grant_id INTEGER NOT NULL REFERENCES oauth_grant ON DELETE CASCADE,
  redirect_uri TEXT NOT NULL,
  challenge TEXT NOT NULL,
  used INTEGER NOT NULL DEFAULT 0,
  expires_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE oauth_token (
  hash TEXT PRIMARY KEY,
  grant_id INTEGER NOT NULL REFERENCES oauth_grant ON DELETE CASCADE,
  refresh INTEGER NOT NULL,
  used INTEGER NOT NULL DEFAULT 0,
  expires_at INTEGER NOT NULL
) WITHOUT ROWID;

-- Links for one upload, or for downloads of one file.
CREATE TABLE ticket (
  hash TEXT PRIMARY KEY,
  path TEXT NOT NULL,
  upload INTEGER NOT NULL,
  actor TEXT NOT NULL,
  expires_at INTEGER NOT NULL
) WITHOUT ROWID;
