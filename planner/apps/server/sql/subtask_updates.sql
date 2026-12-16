-- Additive, opt-in only. The immutable creation stream stays readable by v1.
CREATE TABLE IF NOT EXISTS subtask_updates (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    op_id TEXT NOT NULL UNIQUE,
    request_hash BLOB NOT NULL CHECK(length(request_hash)=32),
    task_id TEXT NOT NULL REFERENCES tasks(id),
    version INTEGER NOT NULL CHECK(version>1),
    token_id TEXT NOT NULL REFERENCES tokens(id),
    task_json TEXT NOT NULL,
    UNIQUE(task_id,version)
) STRICT;
