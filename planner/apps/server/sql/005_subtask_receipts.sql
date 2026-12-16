-- Only the explicit create/read server mode enables this feature.
CREATE TABLE subtask_create_receipts (
    seq INTEGER PRIMARY KEY REFERENCES hierarchy_changes(seq),
    request_hash BLOB NOT NULL CHECK(length(request_hash)=32)
) STRICT;
PRAGMA user_version = 4;
