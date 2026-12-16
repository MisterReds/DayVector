-- The authenticated checkpoint can advance while the editable card stays local.
CREATE TABLE subtask_reviews(
 task_id TEXT PRIMARY KEY REFERENCES tasks(id),
 local_plan TEXT NOT NULL CHECK(json_valid(local_plan))
) STRICT;
-- Preserve superseded, unacknowledged intents outside the active version slot.
CREATE TABLE subtask_decisions(
 decision INTEGER PRIMARY KEY,
 task_id TEXT NOT NULL,
 keep_local INTEGER NOT NULL,
 preview TEXT NOT NULL CHECK(json_valid(preview))
) STRICT;
CREATE TABLE subtask_superseded(
 op_id TEXT PRIMARY KEY, decision INTEGER NOT NULL REFERENCES subtask_decisions(decision),
 scope TEXT NOT NULL, request BLOB NOT NULL
) STRICT;
PRAGMA user_version=16;
