#!/usr/bin/env python3
"""Test the explicitly-enabled normal server command, not the debug fixture route."""
import json
import sqlite3
import subprocess
import sys
import urllib.error
import urllib.request
from pathlib import Path
from tempfile import TemporaryDirectory

from calendar_smoke import token
from http_smoke import HTTP, call, fresh, planned, server

CAP = "subtask-create-read-v1"
FLAG = ("--enable-subtask-create-read",)


def contract(base, path, auth, body=None, expect=200, cap=CAP):
    data = json.dumps(body).encode() if body is not None else None
    headers = {"Authorization": f"Bearer {auth}", "Content-Type": "application/json"}
    if cap is not None:
        headers["DayVector-Capabilities"] = cap
    req = urllib.request.Request(base + path, data=data, headers=headers)
    try:
        response = HTTP.open(req, timeout=6)
    except urllib.error.HTTPError as err:
        response = err
    with response:
        assert response.status == expect, (path, response.status, expect)
        content = response.read()
        if response.status == 200:
            assert response.headers["Cache-Control"] == "no-store"
            return json.loads(content)


def run(binary, tmp):
    db = tmp / "existing.sqlite"
    replica = token(binary, db, "replica")
    receiver = token(binary, db, "replica")
    read = token(binary, db, "read")
    root, child = fresh(), fresh()
    command = {"op_id": fresh(), "task_id": child, "parent_id": root, "title": "Подзадача"}
    with server(binary, db) as legacy:
        call(legacy, "/commands", replica, planned("create_inbox_task", task_id=root, title="Корень"))
        old_page = call(legacy, "/changes", replica)
        assert "capabilities" not in call(legacy, "/meta", replica)
        contract(legacy, "/subtasks", replica, command, expect=404)
    with sqlite3.connect(db) as con:
        assert con.execute("PRAGMA user_version").fetchone() == (3,)

    with server(binary, db, flags=FLAG) as live:
        assert call(live, "/meta", replica)["capabilities"] == [CAP]
        assert "capabilities" not in call(live, "/meta", read)
        contract(live, "/fixture/hierarchy", replica, command, expect=404)
        for bad_cap in (None, CAP+"0", "hierarchy-v1"):
            contract(live, "/subtasks", replica, command, expect=404, cap=bad_cap)
        contract(live, "/subtasks", read, command, expect=403)
        contract(live, "/subtasks", read, expect=403)
        assert contract(live, "/subtasks", receiver)["items"] == []
        first = contract(live, "/subtasks", replica, command)
        assert first == contract(live, "/subtasks", replica, command)
        contract(live, "/subtasks", replica, {**command, "title": "Другие данные"}, expect=409)
        contract(live, "/subtasks", replica, {**command, "op_id": fresh(), "task_id": root,
                 "parent_id": child}, expect=404)
        contract(live, "/subtasks", replica, {**command, "op_id": fresh(), "task_id": root}, expect=422)
        assert first["task"]["parent_id"] == root
        page = contract(live, "/subtasks", receiver)
        assert page["items"] == [first] and page["next_cursor"] == first["cursor"]
        assert page["next_cursor"].startswith("h1:")
        assert contract(live, "/subtasks?cursor="+page["next_cursor"], receiver)["items"] == []
        contract(live, "/subtasks?cursor="+old_page["next_cursor"], receiver, expect=400)
        call(live, "/changes?cursor="+page["next_cursor"], replica, expect=400)
        assert call(live, "/changes", replica) == old_page
        assert [t["id"] for t in call(live, "/tasks", replica)["items"]] == [root]
        call(live, "/tasks/"+child, read, expect=404, hierarchy=True)
        call(live, "/commands", replica, planned("patch_task", task_id=child,
             expected_version=1, title="Несовместимое изменение"), expect=404)

    with server(binary, db) as legacy:
        assert "capabilities" not in call(legacy, "/meta", replica)
        assert call(legacy, "/changes", replica) == old_page
        call(legacy, "/tasks/"+child, read, expect=404, hierarchy=True)
        contract(legacy, "/subtasks", replica, expect=404)
        another = fresh()
        call(legacy, "/commands", replica, planned("create_inbox_task", task_id=another, title="Новый корень"))
        assert len(call(legacy, "/changes", replica)["items"]) == 2

    with server(binary, db, flags=FLAG) as live:
        assert first == contract(live, "/subtasks", replica, command)
        assert contract(live, "/subtasks", receiver)["items"] == [first]
    with sqlite3.connect(db) as con:
        assert con.execute("PRAGMA user_version").fetchone() == (4,)
        assert con.execute("SELECT count(*) FROM subtask_create_receipts").fetchone() == (1,)
        assert con.execute("SELECT count(*) FROM changes").fetchone() == (2,)

    # Explicit enablement also works starting without an existing database.
    with server(binary, tmp/"new.sqlite", flags=FLAG):
        pass


if __name__ == "__main__":
    with TemporaryDirectory() as tmp:
        run(Path(sys.argv[1]).resolve(), Path(tmp))
    print("OK: opt-in server migration, restricted capability, receipt replay, distinct cursor, legacy disable/re-enable")
