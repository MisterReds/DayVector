CREATE TABLE IF NOT EXISTS knowledge (
    id TEXT PRIMARY KEY,
    revision INTEGER NOT NULL CHECK(revision > 0),
    kind TEXT NOT NULL CHECK(kind IN ('note','goal','rule')),
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    allowed INTEGER NOT NULL CHECK(allowed IN (0,1)),
    archived INTEGER NOT NULL CHECK(archived IN (0,1)),
    CHECK(archived=0 OR allowed=0)
) STRICT;
PRAGMA user_version=19;
