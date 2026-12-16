CREATE TABLE subtask_plan_receive (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    scope TEXT NOT NULL CHECK(length(scope) BETWEEN 1 AND 512),
    cursor TEXT NOT NULL
) STRICT;
CREATE TABLE subtask_plan_checkpoint (
    task_id TEXT PRIMARY KEY,
    parent_id TEXT NOT NULL,
    op_id TEXT NOT NULL,
    cursor TEXT NOT NULL,
    snapshot_json TEXT NOT NULL CHECK(json_valid(snapshot_json))
) STRICT;
PRAGMA user_version=12;
