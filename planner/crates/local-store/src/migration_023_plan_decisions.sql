-- v19 could already contain replay receipts. Preserve every one, even those
-- created before grouped undo existed. Neither table contains chat text.
CREATE TABLE IF NOT EXISTS assistant_receipts(id TEXT PRIMARY KEY) STRICT;
CREATE TABLE IF NOT EXISTS assistant_decisions (
    id TEXT PRIMARY KEY REFERENCES assistant_receipts(id),
    selected INTEGER NOT NULL CHECK (selected BETWEEN 0 AND 65535),
    reverted INTEGER NOT NULL DEFAULT 0 CHECK(reverted IN (0,1)),
    undo BLOB,
    CHECK (selected > 0 OR (undo IS NULL AND reverted=0))
) STRICT;
PRAGMA user_version=23;
