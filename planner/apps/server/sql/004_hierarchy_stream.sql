-- Staged: only exercised by the isolated storage test. Not in open_database yet.
CREATE TABLE hierarchy_changes (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    op_id TEXT NOT NULL UNIQUE,
    task_json TEXT NOT NULL
) STRICT;
