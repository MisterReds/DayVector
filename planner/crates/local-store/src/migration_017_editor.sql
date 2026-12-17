-- Device-local editing state. Never enqueue a partial task for synchronization.
CREATE TABLE IF NOT EXISTS editor_drafts (
    slot TEXT PRIMARY KEY,
    payload TEXT NOT NULL CHECK(json_valid(payload))
) STRICT;
CREATE TABLE IF NOT EXISTS local_trash (
    task_id TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE
) STRICT;
CREATE VIEW IF NOT EXISTS hidden_tasks AS
WITH RECURSIVE hidden(id) AS (
    SELECT task_id FROM local_trash
    UNION
    SELECT t.id FROM tasks t JOIN hidden h ON t.parent_id=h.id
) SELECT id FROM hidden;
PRAGMA user_version=17;
