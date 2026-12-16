CREATE TABLE IF NOT EXISTS server_meta (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    generation TEXT NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS tokens (
    id TEXT PRIMARY KEY,
    label TEXT NOT NULL,
    scope TEXT NOT NULL CHECK (scope IN ('replica', 'read', 'limited-write')),
    secret_hash BLOB NOT NULL CHECK (length(secret_hash) = 32),
    issued_at INTEGER NOT NULL DEFAULT (unixepoch()),
    revoked_at INTEGER
) STRICT;

CREATE TABLE IF NOT EXISTS tasks (
    id TEXT PRIMARY KEY,
    version INTEGER NOT NULL CHECK (version > 0),
    title TEXT NOT NULL,
    body_md TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('open', 'in_progress', 'done', 'cancelled')),
    search_text TEXT NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS changes (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    op_id TEXT UNIQUE NOT NULL,
    task_json TEXT NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS receipts (
    op_id TEXT PRIMARY KEY,
    request_hash BLOB NOT NULL CHECK (length(request_hash) = 32),
    seq INTEGER NOT NULL REFERENCES changes(seq),
    task_json TEXT NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS audit (
    op_id TEXT PRIMARY KEY REFERENCES receipts(op_id),
    token_id TEXT NOT NULL REFERENCES tokens(id),
    device_id TEXT NOT NULL,
    task_id TEXT NOT NULL REFERENCES tasks(id),
    kind TEXT NOT NULL CHECK (kind IN ('create_inbox_task', 'patch_task')),
    accepted_at INTEGER NOT NULL DEFAULT (unixepoch())
) STRICT;
