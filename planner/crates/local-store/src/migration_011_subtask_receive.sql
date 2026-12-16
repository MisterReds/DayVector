CREATE TABLE subtask_receive (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    scope TEXT NOT NULL CHECK(length(scope) BETWEEN 1 AND 512),
    cursor TEXT NOT NULL
) STRICT;
PRAGMA user_version=11;
