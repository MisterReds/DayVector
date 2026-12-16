#!/usr/bin/env python3
"""Loopback-only regression: an older replica cannot see a hidden former root."""
import json
import sqlite3
import subprocess
import sys
from pathlib import Path
from tempfile import TemporaryDirectory
from sync_smoke import call, fresh, server, token
from subtask_contract_smoke import contract
from full_subtask_receive_tls_smoke import PLAN


def run(client, backend, d):
    db, local = d / "server.sqlite", d / "old.sqlite"
    old_token, new_token = (token(backend, db, "replica") for _ in range(2))
    key = d / "old.token"
    key.touch(mode=0o600)
    key.write_text(old_token)
    roots = fresh(), fresh()

    def cli(*args, body=None):
        result = subprocess.run([str(client), *map(str, args)],
                                input=json.dumps(body) if body else None,
                                capture_output=True, text=True, timeout=15)
        assert result.returncode == 0, result.stderr
        return json.loads(result.stdout)

    def view():
        return cli("show", local)

    def server_state():
        with sqlite3.connect(db) as c:
            return [c.execute(query).fetchall() for query in (
                "SELECT id, parent_id, version, title FROM tasks ORDER BY id",
                "SELECT * FROM changes ORDER BY seq",
                "SELECT * FROM receipts ORDER BY op_id",
                "SELECT * FROM hierarchy_changes ORDER BY seq",
                "SELECT * FROM subtask_create_receipts ORDER BY seq")]

    with server(backend, db, flags=("--enable-subtask-plan",)) as url:
        addr = url.removeprefix("http://").removesuffix("/v1")
        for key_id in roots:
            cli("enqueue", local, "-", body={"type":"create_inbox_task",
                "task_id":key_id, "title":"Existing root"})
        assert cli("sync-fixture", local, addr, key)["acknowledged"] == 2
        queued = cli("enqueue", local, "-", body={"type":"patch_task",
            "task_id":roots[0], "title":"Offline edit", "expected_version":1})["op_id"]
        before = view()
        observer = d / "old-observer.sqlite"
        assert cli("sync-fixture", observer, addr, key)["pulled"] == 2
        observed = cli("show", observer)
        assert {x["id"] for x in before["cards"]} == set(roots)
        assert [x["state"] for x in before["outbox"]] == ["applied", "applied", "pending"]
        assert all(o["receipt_cursor"] for o in before["outbox"] if o["state"] == "applied")
        original = server_state()
        assert [len(group) for group in original] == [2, 2, 2, 0, 0]
        cmd={"op_id":fresh(), "task_id":roots[0], "parent_id":roots[1], "title":"Converted"}
        # Real opt-in create endpoint rejects reusing an existing root ID, before any write.
        contract(url, "/subtasks", new_token, cmd, expect=409, cap=PLAN)
        assert server_state() == original and view() == before
        contract(url, "/subtasks", new_token, cmd, expect=409, cap=PLAN)
        assert server_state() == original and view() == before
        print("PASS current guard: HTTP 409 twice, unchanged server journal/receipts and legacy pending edit")
        # Discard-only stand: simulate an unsafe future write which hides the root
        # and omits a legacy-visible removal. The ordinary API never executes this SQL.
        with sqlite3.connect(db) as c:
            c.execute("UPDATE tasks SET parent_id=?,version=version+1 WHERE id=?", (roots[1], roots[0]))
        assert {x["id"] for x in call(url, "/tasks", old_token)["items"]} == {roots[1]}
        legacy_page = call(url, "/changes?cursor="+before["cursor"], old_token)
        assert legacy_page["items"] == [] and legacy_page["next_cursor"] == before["cursor"]
        assert any(o["op_id"]==queued and o["state"]=="pending" for o in view()["outbox"])
        assert {x["id"] for x in view()["cards"]} == set(roots)
        assert view() == before
        assert cli("sync-fixture", observer, addr, key)["pulled"] == 0
        assert cli("show", observer) == observed
        print("PASS counterexample: server hides former root; old cursor has no removal; cached root remains")


if __name__ == "__main__":
    with TemporaryDirectory() as tmp:
        run(Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve(), Path(tmp))
