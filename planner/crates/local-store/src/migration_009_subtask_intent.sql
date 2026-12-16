-- Staged intents are never sent by the legacy outbox or pulled by legacy sync.
-- The card remains authoritative until a negotiated dispatcher freezes a request.
CREATE TABLE subtask_create_intents (
    op_id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL UNIQUE REFERENCES tasks(id) ON DELETE RESTRICT
) STRICT;
PRAGMA user_version=9;
