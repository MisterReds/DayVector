#!/usr/bin/env python3
"""Two independent synthetic replica tokens over loopback HTTP; no production data."""
import json
import sqlite3
import subprocess
import sys
import tempfile
import urllib.error
import urllib.parse
from pathlib import Path

from http_smoke import HTTP, call, fresh, planned, server

ROUTE = "/fixture/hierarchy"
FIXTURE = "serve-hierarchy-fixture"

def run(exe, d):
    db = d / "fixture.sqlite"
    with server(exe, db, FIXTURE) as url:
        def token(scope, label):
            return subprocess.check_output(
                [str(exe), "issue-token", str(db), scope, label], text=True,
            ).strip().splitlines()[-1]
        a = token("replica", "fixture-first")
        b = token("replica", "fixture-second")
        viewer = token("read", "fixture-read")
        assert a != b
        root, child, block, item = (fresh() for _ in range(4))
        cmd = dict(op_id=fresh(), task_id=child, parent_id=root, title="Вложенная задача")
        assert call(url, ROUTE, expect=401, hierarchy=True)["code"] == "invalid_token"
        assert call(url, ROUTE, viewer, cmd, expect=403, hierarchy=True)["code"] == "forbidden"
        assert call(url, ROUTE, a, cmd, expect=404)["code"] == "not_found"
        assert call(url, ROUTE, a, cmd, expect=404, hierarchy=True)["code"] == "not_found"
        root_commit = call(url, "/commands", a, planned("create_inbox_task", task_id=root, title="Корень"))
        legacy_before = call(url, "/changes", b)
        with sqlite3.connect(db) as con:
            con.execute("CREATE TRIGGER fixture_abort BEFORE INSERT ON hierarchy_fixture_receipts BEGIN SELECT RAISE(ABORT,'fixture abort'); END")
        assert call(url, ROUTE, a, cmd, expect=503, hierarchy=True)["code"] == "storage_unavailable"
        assert call(url, ROUTE, b, hierarchy=True)["items"] == []
        assert call(url, "/tasks/" + child, b, expect=404, hierarchy=True)["code"] == "not_found"
        with sqlite3.connect(db) as con:
            con.execute("DROP TRIGGER fixture_abort")
        result = call(url, ROUTE, a, cmd, hierarchy=True)
        assert result["task"]["parent_id"] == root
        assert call(url, ROUTE, b, hierarchy=True)["items"] == [result]
        assert call(url, ROUTE, b, {**cmd, "title": "Подмена"}, expect=409, hierarchy=True)["code"] == "idempotency_mismatch"
        assert call(url, ROUTE, b, {**cmd, "op_id":fresh(),"task_id":root,"parent_id":child}, expect=404, hierarchy=True)["code"] == "not_found"
        assert call(url, "/changes", b) == legacy_before
        assert call(url, "/changes?cursor=" + urllib.parse.quote(result["cursor"]), b, expect=400)["code"] == "invalid_request"
        assert call(url, ROUTE + "?cursor=" + urllib.parse.quote(root_commit["cursor"]), b, expect=400, hierarchy=True)["code"] == "invalid_request"

    # Seed a legacy-visible-calendar attack surface in disposable SQL data.
    with sqlite3.connect(db) as con:
        con.execute("UPDATE tasks SET deadline_json=? WHERE id=?",
                    (json.dumps({"kind":"date","date":"2026-12-11"}), child))
        con.execute("INSERT INTO blocks(id,task_id,version,start_utc,end_utc,display_tzid) VALUES (?,?,1,?,?,?)",
                    (block, child, 1796990400, 1796994000, "UTC"))
    with server(exe, db, FIXTURE) as url:
        assert call(url, ROUTE, a, cmd, hierarchy=True) == result
        assert call(url, ROUTE, b, hierarchy=True)["items"] == [result]
        assert call(url, "/changes", b) == legacy_before
        assert [x["id"] for x in call(url, "/tasks", b)["items"]] == [root]
        assert call(url, "/tasks/" + child, b, expect=404)["code"] == "not_found"
        assert call(url, "/tasks/" + child, b, hierarchy=True)["parent_id"] == root
        day = call(url, "/days/2026-12-11?tz=UTC", b)
        assert day["deadlines"] == [] and day["time_blocks"] == []
        mutations = [
            planned("create_inbox_task", task_id=child, title="Новый корень"),
            planned("patch_task", task_id=child, expected_version=99, title="Конфликт"),
            planned("set_task_deadline", task_id=child, expected_version=1, deadline=None),
            planned("put_time_block", task_id=child, block_id=block, expected_version=1,
                    start_utc="2026-12-11T12:00:00Z",end_utc="2026-12-11T13:00:00Z",display_tzid="UTC"),
            planned("delete_time_block", task_id=child, block_id=block, expected_version=1),
            planned("put_checklist_item", task_id=child, item_id=item, expected_version=None,
                    title="Пункт",done=False,position=0),
            planned("delete_checklist_item", task_id=child, item_id=item, expected_version=1),
        ]
        for mutation in mutations:
            problem = call(url, "/commands", b, mutation, expect=404)
            assert problem["code"] == "not_found" and "details" not in problem
        assert call(url, "/tasks/" + child, b, hierarchy=True)["version"] == 1
    with sqlite3.connect(db) as con:
        for table, count in {"tasks":2,"changes":1,"hierarchy_changes":1,"hierarchy_fixture_receipts":1}.items():
            assert con.execute(f"SELECT COUNT(*) FROM {table}").fetchone() == (count,)
    ordinary = d / "ordinary.sqlite"
    with server(exe, ordinary) as url:
        try:
            HTTP.open(url + ROUTE, timeout=10)
        except urllib.error.HTTPError as err:
            assert err.code == 404
        else:
            raise AssertionError("fixture routes available by default")
    attempt = subprocess.run([str(exe),FIXTURE,str(ordinary),"127.0.0.1:0"],capture_output=True,timeout=10)
    assert attempt.returncode != 0 and b"non-fixture database" in attempt.stderr

if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        run(Path(sys.argv[1]).resolve(), Path(tmp))
    print("HTTP fixture: two replicas, restart/idempotence, atomic rollback, old API")
