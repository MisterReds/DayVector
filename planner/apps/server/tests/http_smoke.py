#!/usr/bin/env python3
"""Original HTTP entry-point regression using only disposable loopback data."""
import concurrent.futures
import contextlib
import hashlib
import json
import os
from pathlib import Path
import selectors
import sqlite3
import subprocess
import sys
import tempfile
import urllib.error
import urllib.parse
import urllib.request
import uuid


def fresh():
    return str(uuid.uuid4())


DEV = fresh()
HTTP = urllib.request.build_opener(urllib.request.ProxyHandler({}))


def planned(action, **fields):
    return {
        "op_id": fresh(),
        "device_id": DEV,
        "protocol_version": 1,
        "action": {"type": action, **fields},
    }


@contextlib.contextmanager
def server(exe, db, command="serve", flags=()):
    child = subprocess.Popen(
        [str(exe), command, str(db), "127.0.0.1:0", *flags],
        text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
    )
    try:
        with selectors.DefaultSelector() as events:
            events.register(child.stdout, selectors.EVENT_READ)
            assert events.select(timeout=15), "server did not bind in 15 s"
        line = child.stdout.readline().strip()
        if not line.startswith("READY 127.0.0.1:"):
            raise AssertionError("server failed to start: " + child.stderr.read())
        yield "http://" + line.removeprefix("READY ") + "/v1"
    finally:
        child.terminate()
        try:
            child.wait(timeout=5)
        except subprocess.TimeoutExpired:
            child.kill()
            child.wait(timeout=5)


def call(url, path, token=None, body=None, expect=200, raw=None, hierarchy=False):
    data = raw if raw is not None else (json.dumps(body).encode("utf-8") if body is not None else None)
    req = urllib.request.Request(
        url + path, data=data, headers={
            **({"Authorization": "Bearer " + token} if token else {}),
            **({"DayVector-Capabilities": "hierarchy-v1"} if hierarchy else {}),
            **({"Content-Type": "application/json"} if data is not None else {}),
        },
    )
    try:
        response = HTTP.open(req, timeout=10)
    except urllib.error.HTTPError as err:
        response = err
    with response:
        payload = json.load(response)
        assert response.status == expect, (path, response.status, expect, str(payload)[:180])
        if expect >= 400:
            assert uuid.UUID(payload["request_id"])
            assert "code" in payload
        return payload


def test(exe, tmp):
    db = tmp / "disposable.sqlite"
    bad = subprocess.run([str(exe), "serve", str(db), "0.0.0.0:0"], capture_output=True, timeout=10)
    assert bad.returncode != 0 and not db.exists()
    foreign = tmp / "foreign.sqlite"
    with sqlite3.connect(foreign) as other:
        other.execute("create table unknown_table(id integer)")
    os.chmod(foreign, 0o600)
    bad = subprocess.run([str(exe), "issue-token", str(foreign), "read", "demo"], capture_output=True, timeout=10)
    assert bad.returncode != 0

    def token(scope):
        return subprocess.check_output(
            [str(exe), "issue-token", str(db), scope, "synthetic-" + scope],
            text=True, timeout=10,
        ).strip()

    phone = token("replica")
    editor = token("replica")
    read = token("read")
    assistant = token("limited-write")
    assert db.stat().st_mode & 0o777 == 0o600

    task_id = fresh()
    create = planned("create_inbox_task", task_id=task_id, title="  Подготовить смету 📝  ", body_md="[Материалы](https://example.invalid)")
    with server(exe, db) as url:
        assert call(url, "/meta", expect=401)["code"] == "invalid_token"
        assert call(url, "/meta", phone[:-1] + ("a" if phone[-1] != "a" else "b"), expect=401)["code"] == "invalid_token"
        generation = call(url, "/meta", phone)["generation"]
        assert call(url, "/commands", read, create, expect=403)["code"] == "forbidden"
        assert call(url, "/changes", assistant, expect=403)["code"] == "forbidden"
        assert call(url, "/commands", phone, raw=b"{" + b" " * 33000, expect=413)["code"] == "body_too_large"
        ignored = planned("create_inbox_task", task_id=fresh(), title=" ")
        assert call(url, "/commands", phone, ignored, expect=422)["code"] == "invalid_value"
        first = call(url, "/commands", assistant, create)
        assert first["task"]["version"] == 1 and first["task"]["title"] == "Подготовить смету 📝"
        assert call(url, "/commands", assistant, create) == first
        changed = {**create, "action": {**create["action"], "title": "new body under old op_id"}}
        assert call(url, "/commands", assistant, changed, expect=409)["code"] == "idempotency_mismatch"

        patch = planned("patch_task", task_id=task_id, expected_version=1, status="done", title="Смета проверена")
        assert call(url, "/commands", assistant, patch, expect=403)["code"] == "forbidden"
        second = call(url, "/commands", editor, patch)
        assert second["task"]["version"] == 2
        assert second["task"]["body_md"] == create["action"]["body_md"]
        stale = planned("patch_task", task_id=task_id, expected_version=1, title="Старая правка")
        conflict = call(url, "/commands", phone, stale, expect=409)
        assert conflict["code"] == "version_conflict" and conflict["details"]["current"] == second["task"]
        assert call(url, f"/tasks/{task_id}", read) == second["task"]
        assert len(call(url, "/tasks?" + urllib.parse.urlencode({"q": "СМЕТА", "status": "done"}), read)["items"]) == 1
        assert call(url, "/tasks?inbox=true", read)["items"] == []

        # Concurrent submissions of identical op_id produce the same receipt once.
        third = planned("create_inbox_task", task_id=fresh(), title="Входящее")
        with concurrent.futures.ThreadPoolExecutor(max_workers=4) as pool:
            commits = list(pool.map(lambda _: call(url, "/commands", phone, third), range(4)))
        assert commits[0] == commits[1] == commits[2] == commits[3]
        # Distinct operations racing on the same version: one commits, one conflicts.
        patch_a = planned("patch_task", task_id=task_id, expected_version=2, title="Телефон А")
        patch_b = planned("patch_task", task_id=task_id, expected_version=2, title="Телефон Б")
        def race(command):
            req = urllib.request.Request(url + "/commands", data=json.dumps(command).encode(), headers={
                "Authorization": "Bearer " + phone, "Content-Type": "application/json",
            })
            try:
                with HTTP.open(req, timeout=10) as resp:
                    return resp.status
            except urllib.error.HTTPError as err:
                with err:
                    assert json.load(err)["code"] == "version_conflict"
                    return err.status
        with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
            assert sorted(pool.map(race, (patch_a, patch_b))) == [200, 409]
        fourth = call(url, f"/tasks/{task_id}", phone)
        assert fourth["version"] == 3 and fourth["title"] in {"Телефон А", "Телефон Б"}

        first_page = call(url, "/tasks?limit=1", read)
        next_page = first_page["next_page"]
        assert next_page
        next_url = "/tasks?" + urllib.parse.urlencode({"page": next_page})
        assert call(url, next_url, read)["items"][0]["id"] != first_page["items"][0]["id"]
        assert call(url, next_url + "&inbox=true", read, expect=400)["code"] == "invalid_request"

        first_changes = call(url, "/changes?limit=1", phone)
        assert first_changes["items"] == [first] and first_changes["has_more"]
        seq = urllib.parse.quote(first_changes["next_cursor"])
        rest = call(url, f"/changes?cursor={seq}", phone)
        assert len(rest["items"]) == 3 and rest["items"][0] == second and not rest["has_more"]
        assert call(url, f"/changes?cursor={fresh()}:2", phone, expect=410)["code"] == "cursor_expired"
        subprocess.run([str(exe), "revoke-token", str(db), assistant.split(".")[1]], check=True, timeout=10)
        assert call(url, "/commands", assistant, create, expect=401)["code"] == "invalid_token"

    with server(exe, db) as url:
        assert call(url, "/meta", phone)["generation"] == generation
        assert call(url, f"/tasks/{task_id}", read) == fourth
        assert call(url, "/commands", phone, create) == first
        assert call(url, "/changes?cursor=" + urllib.parse.quote(rest["next_cursor"]), phone)["items"] == []
    with sqlite3.connect(db) as conn:
        assert conn.execute("pragma integrity_check").fetchone() == ("ok",)
        assert list(conn.execute("pragma foreign_key_check")) == []
        for table in ("changes", "audit", "receipts"):
            assert conn.execute(f"select count(*) from {table}").fetchone() == (4,)
        token_id, token_hash = conn.execute(
            "select id, secret_hash from tokens where id = ?", (phone.split(".")[1],)
        ).fetchone()
        assert token_id == phone.split(".")[1]
        assert token_hash == hashlib.sha256(phone.encode()).digest()
        assert phone.encode() not in db.read_bytes()

    print("OK: isolated HTTP permission checks, revocation, Unicode search, paging, atomic idempotency, optimistic conflicts, revision replay and restart")


if __name__ == "__main__":
    binary = Path(sys.argv[1] if len(sys.argv) == 2 else "target/debug/dayvector-server").resolve()
    with tempfile.TemporaryDirectory(prefix="dayvector-http-test-") as work:
        test(binary, Path(work))
