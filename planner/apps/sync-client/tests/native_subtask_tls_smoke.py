#!/usr/bin/env python3
"""One native Store and one Rust receiving replica; debug HTTPS fixture only."""
import json
import sqlite3
import subprocess
import sys
from pathlib import Path
from tempfile import TemporaryDirectory

from sync_smoke import server
from tls_smoke import ephemeral_pki, https_front


def run(native, client, backend, d):
    ca, bad_ca, cert, key = ephemeral_pki(d)
    left, right, db, ta, tb = (d / x for x in ("native.sqlite", "replica.sqlite", "server.sqlite", "a.token", "b.token"))

    def call(exe, *args, ok=True, body=None):
        p = subprocess.run([str(exe), *map(str, args)], input=json.dumps(body) if body else None,
                           text=True, capture_output=True, timeout=20)
        assert (p.returncode == 0) == ok, (args[0], p.stderr)
        return (json.loads(p.stdout) if p.stdout else None) if ok else p.stderr

    def rows(path, sql):
        with sqlite3.connect(path) as con:
            return con.execute(sql).fetchall()

    def legacy():
        return [rows(left, f"SELECT * FROM {table}") for table in ("replica", "outbox", "observed")]

    seeded = call(native, "seed", left)
    root, child = seeded["root"], seeded["child"]
    [(op,)] = rows(left, "SELECT op_id FROM subtask_create_intents")
    initial_legacy = legacy()

    with server(backend, db, "serve-hierarchy-fixture") as loop:
        for pf, label in ((ta, "a"), (tb, "b")):
            pf.touch(mode=0o600)
            pf.write_text(subprocess.check_output(
                [str(backend), "issue-token", str(db), "replica", label], text=True, timeout=10).strip())
        # Also prepare the root on the server using the existing legacy API.
        separate = d / "root.sqlite"
        call(client, "enqueue", separate, "-", body={"type":"create_inbox_task","task_id":root,"title":"Корень"})
        with https_front(loop, cert, key) as (origin, _):
            call(client, "sync-https", separate, origin, ta, ca)

    with server(backend, db) as loop:
        with https_front(loop, cert, key) as (origin, hits):
            assert "did not negotiate" in call(native, "send", left, origin, ta, ca, op, ok=False)
            assert hits == ["GET"]
            assert rows(left, "SELECT * FROM subtask_create_dispatch") == []

    payloads = []
    def lose_first_ack(path, payload, status):
        if path == "/v1/fixture/hierarchy" and payload is not None:
            assert status == 200
            payloads.append(payload)
            return len(payloads) == 1
        return False

    with server(backend, db, "serve-hierarchy-fixture") as loop:
        with https_front(loop, cert, key, on_reply=lose_first_ack) as (origin, hits):
            assert "verified HTTPS" in call(native, "send", left, origin, ta, bad_ca, op, ok=False)
            assert "verified HTTPS" in call(native, "send", left, origin.replace("localhost","127.0.0.1"), ta, ca, op, ok=False)
            assert hits == [] and not rows(left, "SELECT * FROM subtask_create_dispatch")

            assert "outcome unknown" in call(native, "send", left, origin, ta, ca, op, ok=False)
            assert rows(db, "SELECT count(*) FROM hierarchy_fixture_receipts") == [(1,)]
            assert rows(left, "SELECT request, receipt FROM subtask_create_dispatch") == [(payloads[0], None)]
            call(native, "edit", left, child, root)
            ack = call(native, "send", left, origin, ta, ca, op)["receipt"]
            assert payloads == [payloads[0], payloads[0]]
            assert rows(left, "SELECT receipt FROM subtask_create_dispatch") == [(ack,)]
            assert call(native, "send", left, origin, ta, ca, op) == {"complete":True}
            assert len(payloads) == 2

            call(client, "sync-hierarchy-https-fixture", right, origin, tb, ca)
            [card] = call(client, "show-hierarchy-fixture", right)["cards"]
            assert (card["id"], card["parent_id"], card["title"]) == (child, root, "Первая версия")
            assert rows(left, "SELECT title FROM tasks WHERE parent_id IS NOT NULL") == [("Локальная правка",)]
            assert rows(db, "SELECT count(*) FROM hierarchy_changes") == [(1,)]
            assert rows(db, "SELECT count(*) FROM hierarchy_fixture_receipts") == [(1,)]
            assert legacy() == initial_legacy


if __name__ == "__main__":
    with TemporaryDirectory() as tmp:
        run(*map(lambda p: Path(p).resolve(), sys.argv[1:4]), Path(tmp))
    print("OK: native Store to Rust receiving replica over strict fixture HTTPS; lost ACK, exact retry, unchanged legacy")
