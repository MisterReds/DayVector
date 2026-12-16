CREATE TABLE subtask_edits (
    seq INTEGER PRIMARY KEY,
    op_id TEXT NOT NULL UNIQUE,
    task_id TEXT NOT NULL REFERENCES tasks(id),
    scope TEXT NOT NULL,
    expected INTEGER NOT NULL CHECK(expected>0),
    request BLOB NOT NULL CHECK(length(request) BETWEEN 1 AND 32768),
    receipt TEXT UNIQUE,
    conflict INTEGER NOT NULL DEFAULT 0 CHECK(conflict IN (0,1)),
    CHECK(conflict=0 OR receipt IS NULL),
    UNIQUE(task_id,expected)
) STRICT;
CREATE TABLE subtask_update_receive (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    scope TEXT NOT NULL,
    cursor TEXT NOT NULL
) STRICT;
-- An older basic-only projection has no verified full replacement base.
CREATE TABLE subtask_local_edits (
    task_id TEXT PRIMARY KEY REFERENCES tasks(id)
) STRICT;
PRAGMA user_version=15;
