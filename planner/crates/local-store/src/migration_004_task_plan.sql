ALTER TABLE tasks ADD COLUMN deadline_utc INTEGER;
CREATE TABLE checklist_items (
    id TEXT NOT NULL PRIMARY KEY,
    task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    title TEXT NOT NULL CHECK (length(title) > 0),
    done INTEGER NOT NULL CHECK (done IN (0, 1)),
    position INTEGER NOT NULL CHECK (position >= 0),
    UNIQUE (task_id, position)
);
CREATE INDEX tasks_deadline_open ON tasks(deadline_utc) WHERE done = 0 AND deadline_utc IS NOT NULL;
PRAGMA user_version = 4;
