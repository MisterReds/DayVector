-- Keep receipts out of the legacy stream. A receipt closes only this staged create.
CREATE TABLE subtask_create_dispatch (
    op_id TEXT PRIMARY KEY REFERENCES subtask_create_intents(op_id) ON DELETE RESTRICT,
    scope TEXT NOT NULL CHECK(length(scope) BETWEEN 1 AND 512),
    request BLOB NOT NULL CHECK(length(request) BETWEEN 1 AND 262144),
    receipt TEXT CHECK(receipt IS NULL OR length(receipt) BETWEEN 1 AND 512)
) STRICT;
PRAGMA user_version=10;
