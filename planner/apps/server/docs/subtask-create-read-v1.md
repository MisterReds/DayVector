# Scoped create/read for new subtasks

The regular server starts without this capability. Enable it on an authorized
test deployment with the opt-in argument on the usual loopback server:

    dayvector-server serve DB 127.0.0.1:PORT --enable-subtask-create-read

That command applies additive SQLite schema v4 before listening. Run only one
server per DB during migration, and make a verified backup first. Restart
without the flag to disable the route and its advertisement without erasing
subtasks, history or receipts. Old binaries cannot open schema v4: disable with
the same binary, not by installing an older binary.

- A replica token sees subtask-create-read-v1 in authenticated /v1/meta.
  Do not send or freeze a request until authenticated HTTPS negotiation succeeds.
- /v1/subtasks requires a replica token and the exact subtask-create-read-v1
  token in DayVector-Capabilities. POST accepts op_id, task_id, parent_id,
  title and optional body_md. IDs are nonzero UUIDs. The parent must already
  exist as a root. Only a new task ID is accepted.
- GET returns items, next_cursor and has_more. Save this opaque cursor
  independently of /v1/changes. Repeating an accepted POST returns its original
  snapshot and cursor.
- This does not offer nested creation, mutation, move, detach, deletion or full
  card sync. Legacy task reads, writes and change history stay root-only.
  The debug fixture route is never enabled by the normal command.

## Full creation snapshot

An independently enabled mode uses serve with --enable-subtask-plan instead.
It offers both subtask-create-read-v1 and subtask-plan-v1 to replica tokens.
The latter uses the same endpoint with both exact capability tokens in the
header. POST may include an initial object containing done, deadline (the
existing Date or DateTime shape), time_blocks, and checklist. Block IDs and
checklist IDs are client-generated UUIDs and retain identity. List order sets
checklist positions. The ordinary body_md holds notes and links. All pieces
and the create receipt commit together.

Schema v5 prevents older server code from accidentally exposing full stored
snapshots without the legacy projection. Disabling the flag in the v5-capable
binary preserves data; older binaries must not open the migrated database.
The old subtask reader sees the same sequence, IDs, titles and note with the
basic open/empty-plan shape. It does not see status, deadline, blocks or
checklist. A client upgrading from that projection needs a fresh rich
projection and must reconcile its existing records without wiping local
changes; do not blindly reuse the old local checkpoint. This capability does
not include editing, moving, deleting or nesting existing subtasks.
