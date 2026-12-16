CREATE TABLE local_mod_previous (
    mod_id TEXT NOT NULL PRIMARY KEY REFERENCES local_mods(id) ON DELETE CASCADE,
    manifest BLOB NOT NULL CHECK (length(manifest) <= 49152)
) WITHOUT ROWID;
PRAGMA user_version = 14;
