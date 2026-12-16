ALTER TABLE tasks ADD COLUMN body_md TEXT NOT NULL DEFAULT '';
PRAGMA user_version = 2;
