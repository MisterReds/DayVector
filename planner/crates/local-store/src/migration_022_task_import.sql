-- Device-local receipts. Never store source files, raw rows, account details
-- or arbitrary paths. Only newly created tasks may be moved as a group.
CREATE TABLE IF NOT EXISTS task_import_runs (
    id INTEGER PRIMARY KEY,
    created INTEGER NOT NULL,
    source TEXT NOT NULL,
    fingerprint BLOB NOT NULL CHECK(length(fingerprint)=32),
    added INTEGER NOT NULL CHECK(added>0),
    existing INTEGER NOT NULL CHECK(existing>=0),
    skipped INTEGER NOT NULL CHECK(skipped>=0),
    in_trash INTEGER NOT NULL DEFAULT 0 CHECK(in_trash IN (0,1))
) STRICT;
CREATE INDEX IF NOT EXISTS task_import_repeat ON task_import_runs(fingerprint);
CREATE TABLE IF NOT EXISTS task_import_members (
    task_id TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE,
    run INTEGER NOT NULL REFERENCES task_import_runs(id) ON DELETE CASCADE,
    initial BLOB NOT NULL CHECK(length(initial)=32),
    root INTEGER NOT NULL CHECK(root IN (0,1))
) STRICT;
CREATE INDEX IF NOT EXISTS task_import_by_run ON task_import_members(run);
CREATE INDEX IF NOT EXISTS tasks_by_parent ON tasks(parent_id);
CREATE INDEX IF NOT EXISTS checks_by_task ON checklist_items(task_id);
PRAGMA user_version=22;
