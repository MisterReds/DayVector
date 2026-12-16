#!/usr/bin/env python3
"""Real loopback server: rich child sync alongside a legacy replica."""
import json
import sqlite3
import subprocess
import sys
from urllib.parse import urlsplit
from pathlib import Path
from tempfile import TemporaryDirectory

from full_subtask_receive_tls_smoke import ephemeral_pki, fresh, https_front, server, token


def run(driver, legacy, backend, tmp):
    remote, a, b, old = (tmp / name for name in ("server", "a", "b", "legacy"))
    ca, _, cert, key = ephemeral_pki(tmp)
    tokens = [tmp / name for name in ("a.token", "b.token", "legacy.token")]
    for path in tokens:
        path.touch(mode=0o600)
        path.write_text(token(backend, remote, "replica"))

    def cli(exe, *args, body=None, ok=True):
        child = subprocess.run([str(exe), *map(str, args)],
                               input=json.dumps(body) if body is not None else None,
                               text=True, capture_output=True, timeout=20)
        assert (child.returncode == 0) == ok, (args[0], child.stderr)
        return json.loads(child.stdout) if child.stdout else None

    def rows(db, sql):
        with sqlite3.connect(db) as conn:
            return conn.execute(sql).fetchall()

    ids = cli(driver, "seed-rich", a)
    cli(driver, "init", b)
    old_root = fresh()
    cli(legacy, "enqueue", old, "-", body={
        "type": "create_inbox_task", "task_id": old_root, "title": "Legacy root",
    })
    with server(backend, remote, flags=("--enable-subtask-create-read",)) as live:
        with https_front(live, cert, key) as (url, _):
            port = urlsplit(url).port  # restarting the backend must not change the sync origin
            assert cli(driver, "cycle", a, url, tokens[0], ca)["pending"] == 1
            assert cli(legacy, "sync-https", old, url, tokens[2], ca)["acknowledged"] == 1

    before = cli(legacy, "show", old)
    assert {card["id"] for card in before["cards"]} == {old_root, ids["root"]}
    assert len(before["outbox"]) == 1 and before["outbox"][0]["receipt_cursor"]
    queued = cli(legacy, "enqueue", old, "-", body={"type": "patch_task", "task_id": old_root,
                 "title": "Legacy offline edit", "expected_version": 1})["op_id"]
    offline = cli(legacy, "show", old)
    payloads = []

    def lose_first(path, body, status):
        if path == "/v1/subtasks" and body is not None:
            assert status == 200
            payloads.append(body)
            return len(payloads) == 1
        return False

    with server(backend, remote, flags=("--enable-subtask-plan",)) as live:
        with https_front(live, cert, key, on_reply=lose_first, bind_port=port) as (url, _):
            cli(driver, "cycle", a, url, tokens[0], ca, ok=False)
            assert len(payloads) == 1
            sent = json.loads(payloads[0])
            assert sent["task_id"] == ids["child"] and sent["parent_id"] == ids["root"]
            assert cli(driver, "cycle", b, url, tokens[1], ca)["received"] == 1
            assert cli(legacy, "show", old) == offline
            print("PASS: second new replica receives the child before the sender has its ACK")
            print("PASS: legacy roots, existing receipt and offline edit survive the new journal event")
    with server(backend, remote, flags=("--enable-subtask-plan",)) as live:
        with https_front(live, cert, key, on_reply=lose_first, bind_port=port) as (url, _):
            assert cli(driver, "cycle", a, url, tokens[0], ca)["sent"] == 1
            assert payloads == [payloads[0], payloads[0]]
            assert cli(driver, "cycle", b, url, tokens[1], ca)["received"] == 0
            [(snapshot,)] = rows(b, "SELECT snapshot_json FROM subtask_plan_checkpoint")
            snapshot = json.loads(snapshot)
            initial = sent["initial"]
            assert snapshot["deadline"] == initial["deadline"]
            for field in ("time_blocks", "checklist"):
                observed = {item["id"]: item for item in snapshot[field]}
                assert len(observed) == len(initial[field]) == 2
                for item in initial[field]:
                    assert {k: observed[item["id"]][k] for k in item} == item
            assert rows(b, "SELECT id,parent_id FROM tasks WHERE parent_id IS NOT NULL") == [
                (ids["child"], ids["root"])]
            assert rows(b, "SELECT deadline_utc FROM tasks WHERE parent_id IS NOT NULL") == [(1797559800,)]
            for table in ("time_blocks", "checklist_items"):
                assert rows(a, f"SELECT * FROM {table} ORDER BY id") == rows(b, f"SELECT * FROM {table} ORDER BY id")
            assert rows(remote, "SELECT count(*) FROM hierarchy_changes") == [(1,)]
            assert rows(remote, "SELECT count(*) FROM subtask_create_receipts") == [(1,)]
            print("PASS: after server restart, byte-identical retry; one event and receipt; no duplicate")
            assert cli(legacy, "sync-https", old, url, tokens[2], ca)["acknowledged"] == 1
            final = cli(legacy, "show", old)
            assert final["outbox"][0] == offline["outbox"][0]
            assert final["outbox"][1]["op_id"] == queued
            assert final["outbox"][1]["receipt_cursor"]
            assert {c["id"] for c in final["cards"]} == {old_root, ids["root"]}
            assert next(c for c in final["cards"] if c["id"] == old_root)["title"] == "Legacy offline edit"
            assert cli(legacy, "sync-https", old, url, tokens[2], ca)["acknowledged"] == 0
            assert cli(legacy, "show", old) == final
            print("PASS: legacy replica sends its saved edit once, preserves the old receipt, never sees the child")


if __name__ == "__main__":
    with TemporaryDirectory() as directory:
        run(*(Path(arg).resolve() for arg in sys.argv[1:]), Path(directory))
