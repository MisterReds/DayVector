ALTER TABLE tasks ADD COLUMN deadline_json TEXT;

CREATE TABLE blocks (
    id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL REFERENCES tasks(id),
    version INTEGER NOT NULL CHECK (version > 0),
    start_utc INTEGER NOT NULL,
    end_utc INTEGER NOT NULL CHECK (end_utc > start_utc),
    display_tzid TEXT NOT NULL,
    deleted INTEGER NOT NULL CHECK (deleted IN (0, 1)) DEFAULT 0
) STRICT;
CREATE INDEX blocks_by_task ON blocks(task_id, deleted, start_utc, id);
CREATE INDEX blocks_by_day ON blocks(deleted, start_utc, end_utc, id);

CREATE TABLE checklist (
    id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL REFERENCES tasks(id),
    version INTEGER NOT NULL CHECK (version > 0),
    title TEXT NOT NULL,
    done INTEGER NOT NULL CHECK (done IN (0, 1)),
    position INTEGER NOT NULL CHECK (position BETWEEN 0 AND 65535),
    deleted INTEGER NOT NULL CHECK (deleted IN (0, 1)) DEFAULT 0
) STRICT;
CREATE INDEX checklist_by_task ON checklist(task_id, deleted, position, id);

ALTER TABLE audit RENAME TO audit_previous;
CREATE TABLE audit (
    op_id TEXT PRIMARY KEY REFERENCES receipts(op_id),
    token_id TEXT NOT NULL REFERENCES tokens(id),
    device_id TEXT NOT NULL,
    task_id TEXT NOT NULL REFERENCES tasks(id),
    kind TEXT NOT NULL CHECK (kind IN (
        'create_inbox_task', 'patch_task', 'set_task_deadline',
        'put_time_block', 'delete_time_block', 'put_checklist_item', 'delete_checklist_item'
    )),
    accepted_at INTEGER NOT NULL DEFAULT (unixepoch())
) STRICT;
INSERT INTO audit SELECT * FROM audit_previous;
DROP TABLE audit_previous;
