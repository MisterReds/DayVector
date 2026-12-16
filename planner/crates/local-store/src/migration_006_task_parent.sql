ALTER TABLE tasks ADD COLUMN parent_id TEXT REFERENCES tasks(id) ON DELETE RESTRICT;
CREATE INDEX tasks_parent_id ON tasks(parent_id);
PRAGMA user_version = 8;
