#!/usr/bin/env python3
"""Read contract for the intermediate, not advertised hierarchy implementation."""
import json
import sqlite3
import subprocess
import sys
import tempfile
import urllib.parse
import urllib.request
from pathlib import Path

from http_smoke import HTTP, call, planned, server


def test(exe, db):
    token = subprocess.check_output(
        [str(exe), "issue-token", str(db), "replica", "synthetic-hierarchy"], text=True,
    ).strip().splitlines()[-1]
    root, child, second = [f"00000000-0000-4000-8000-{n:012}" for n in (1, 2, 3)]
    with server(exe, db) as url:
        for item, title in ((root, "Первая"), (child, "Подзадача"), (second, "Вторая")):
            call(url, "/commands", token, planned("create_inbox_task", task_id=item, title=title))
        baseline_meta = call(url, "/meta", token)
        baseline_changes = call(url, "/changes", token)
    with sqlite3.connect(db) as con:
        con.execute("UPDATE tasks SET parent_id=? WHERE id=?", (root, child))
    with server(exe, db) as url:
        def opt(path, header="hierarchy-v1", expect=200):
            req = urllib.request.Request(url + path, headers={
                "Authorization": "Bearer " + token, "DayVector-Capabilities": header,
            })
            try:
                response = HTTP.open(req, timeout=10)
            except urllib.error.HTTPError as exc:
                response = exc
            with response:
                assert response.status == expect, (path, response.status, expect)
                return json.load(response)

        assert call(url, "/tasks/" + child, token, expect=404)["code"] == "not_found"
        assert opt("/tasks/" + child, "hierarchy-v10", 404)["code"] == "not_found"
        assert opt("/tasks/" + child)["parent_id"] == root
        assert "parent_id" not in opt("/tasks/" + root)
        assert call(url, "/tasks/" + child, expect=401)["code"] == "invalid_token"
        assert [t["id"] for t in opt("/tasks")["items"]] == [root, child, second]
        assert call(url, "/tasks?q=" + urllib.parse.quote("Подзадача"), token)["items"] == []
        legacy = call(url, "/tasks?limit=1", token)
        aware = opt("/tasks?limit=1")
        legacy_next = "/tasks?" + urllib.parse.urlencode({"page": legacy["next_page"]})
        aware_next = "/tasks?" + urllib.parse.urlencode({"page": aware["next_page"]})
        assert [t["id"] for t in call(url, legacy_next, token)["items"]] == [second]
        assert [t["id"] for t in opt(aware_next)["items"]] == [child, second]
        assert opt(legacy_next, expect=400)["code"] == "invalid_request"
        assert call(url, aware_next, token, expect=400)["code"] == "invalid_request"
        assert opt("/meta") == baseline_meta
        assert opt("/changes") == baseline_changes


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as temp:
        test(Path(sys.argv[1]).resolve(), Path(temp) / "test.sqlite")
    print("hierarchy read HTTP smoke passed")
