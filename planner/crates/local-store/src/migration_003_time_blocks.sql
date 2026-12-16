CREATE TABLE time_blocks (
    id TEXT NOT NULL PRIMARY KEY,
    task_id TEXT NOT NULL REFERENCES tasks(id),
    start_utc INTEGER NOT NULL,
    end_utc INTEGER NOT NULL CHECK (end_utc > start_utc)
);
CREATE INDEX time_blocks_start ON time_blocks(start_utc, id);
PRAGMA user_version = 3;
