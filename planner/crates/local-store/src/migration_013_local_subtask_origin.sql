-- Only new local card saves record provenance. Do not guess it on upgrade.
CREATE TABLE local_subtask_before_sync (
    task_id TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE
) STRICT;
PRAGMA user_version=13;
