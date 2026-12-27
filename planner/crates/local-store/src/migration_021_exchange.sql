-- Each installation owns its identity. A restore never reuses another device's ID.
CREATE TABLE IF NOT EXISTS vault_identity (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    device TEXT NOT NULL
) STRICT;
CREATE TABLE IF NOT EXISTS vault_versions (
    record TEXT PRIMARY KEY,
    digest BLOB NOT NULL CHECK(length(digest)=32),
    clock TEXT NOT NULL CHECK(json_valid(clock))
) STRICT;
PRAGMA user_version=21;
