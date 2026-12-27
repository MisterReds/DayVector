-- Rules belong to a task. Delivery and snoozes belong to this device.
CREATE TABLE IF NOT EXISTS task_reminders (
    task_id TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE,
    minutes INTEGER NOT NULL CHECK(minutes BETWEEN 0 AND 10080)
) STRICT;
-- No cascading FK here: keep the tag for cancelling an outstanding system notification.
CREATE TABLE IF NOT EXISTS reminder_queue (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    task_id TEXT NOT NULL,
    anchor INTEGER NOT NULL,
    minutes INTEGER NOT NULL,
    due INTEGER NOT NULL,
    sent INTEGER,
    UNIQUE(task_id, anchor, minutes)
) STRICT;
CREATE INDEX IF NOT EXISTS reminder_due ON reminder_queue(due) WHERE sent IS NULL;
CREATE INDEX IF NOT EXISTS blocks_by_task ON time_blocks(task_id);
PRAGMA user_version=20;
