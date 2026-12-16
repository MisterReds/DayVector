CREATE TABLE local_mods (
    id TEXT NOT NULL PRIMARY KEY,
    version TEXT NOT NULL,
    manifest BLOB NOT NULL CHECK (length(manifest) <= 49152),
    enabled INTEGER NOT NULL CHECK (enabled IN (0, 1))
);
CREATE TABLE local_mod_grants (
    mod_id TEXT NOT NULL REFERENCES local_mods(id) ON DELETE CASCADE,
    permission TEXT NOT NULL CHECK (permission IN ('ui.task_card.contribute','events.own_action','fields.own.write')),
    PRIMARY KEY (mod_id, permission)
) WITHOUT ROWID;
CREATE TABLE local_mod_values (
    task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    mod_id TEXT NOT NULL REFERENCES local_mods(id) ON DELETE RESTRICT,
    field_key TEXT NOT NULL,
    value_json TEXT NOT NULL,
    PRIMARY KEY (task_id, mod_id, field_key)
) WITHOUT ROWID;
PRAGMA user_version = 5;
