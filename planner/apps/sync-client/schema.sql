CREATE TABLE replica (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    device_id TEXT NOT NULL,
    generation TEXT,
    cursor TEXT
) STRICT;

CREATE TABLE cards (
    task_id TEXT PRIMARY KEY,
    version INTEGER NOT NULL CHECK (version > 0),
    snapshot_json TEXT NOT NULL
) STRICT;

CREATE TABLE observed (
    op_id TEXT PRIMARY KEY,
    cursor TEXT UNIQUE NOT NULL
) STRICT;

CREATE TABLE outbox (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    sort_slot INTEGER NOT NULL,
    op_id TEXT UNIQUE NOT NULL,
    task_id TEXT NOT NULL,
    request_json TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('pending','acked','applied','conflict','rejected','superseded')),
    receipt_cursor TEXT,
    failure_json TEXT
) STRICT;
CREATE INDEX outbox_state ON outbox(state,sort_slot,seq);
CREATE INDEX outbox_task ON outbox(task_id,sort_slot,seq);
