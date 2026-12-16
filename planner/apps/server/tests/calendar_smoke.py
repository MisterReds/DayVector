#!/usr/bin/env python3
"""Synthetic loopback calendar, checklist, conflict, rollback and migration checks."""
from pathlib import Path
from tempfile import TemporaryDirectory
from urllib.parse import quote
import concurrent.futures
import sqlite3
import subprocess
import sys

from http_smoke import call, fresh, planned, server


def token(exe, db, role):
    return subprocess.check_output(
        [str(exe), "issue-token", str(db), role, "synthetic-" + role],
        text=True, timeout=10,
    ).strip()


def task_at(url, auth, task_id):
    return call(url, f"/tasks/{task_id}", auth)


def put_block(task, block, expected, start, end):
    return planned("put_time_block", task_id=task, block_id=block, expected_version=expected,
                   start_utc=start, end_utc=end, display_tzid="Asia/Sakhalin")


def put_item(task, item, expected, title, done, pos):
    return planned("put_checklist_item", task_id=task, item_id=item, expected_version=expected,
                   title=title, done=done, position=pos)


def calendar(exe, db):
    phone, laptop, mcp = (token(exe, db, role) for role in ("replica", "replica", "limited-write"))
    task_id, b1, b2, i1, i2 = [fresh() for _ in range(5)]
    day = "/days/2026-12-09?tz=Asia%2FSakhalin"
    with server(exe, db) as url:
        initial = call(url, "/commands", mcp, planned("create_inbox_task", task_id=task_id, title="Сдать смету"))
        assert initial["task"]["deadline"] is None
        assert initial["task"]["time_blocks"] == initial["task"]["checklist"] == []
        date_only = planned("set_task_deadline", task_id=task_id, expected_version=1,
                            deadline={"kind": "date", "date": "2026-12-09"})
        assert call(url, "/commands", mcp, date_only, expect=403)["code"] == "forbidden"
        wrong_date = planned("set_task_deadline", task_id=task_id, expected_version=1,
                             deadline={"kind": "date", "date": "2026-02-29"})
        assert call(url, "/commands", phone, wrong_date, expect=422)["code"] == "invalid_value"
        absent = planned("set_task_deadline", task_id=task_id, expected_version=1)
        assert call(url, "/commands", phone, absent, expect=400)["code"] == "invalid_request"
        initial_deadline = call(url, "/commands", phone, date_only)["task"]
        assert initial_deadline["version"] == 2
        assert initial_deadline["time_blocks"] == []
        assert call(url, day, mcp)["deadlines"][0]["deadline"] == date_only["action"]["deadline"]

        crossing = put_block(task_id, b1, None, "2026-12-08T12:50:00Z", "2026-12-08T13:20:00Z")
        trial = put_block(task_id, fresh(), None, "2026-12-08T13:20:00Z", "2026-12-08T13:20:00Z")
        assert call(url, "/commands", phone, trial, expect=422)["code"] == "invalid_value"
        cross = call(url, "/commands", phone, crossing)
        second_block = put_block(task_id, b2, None, "2026-12-09T11:00:00Z", "2026-12-09T11:45:00Z")
        after_two = call(url, "/commands", phone, second_block)["task"]
        assert [b["id"] for b in after_two["time_blocks"]] == [b1, b2]
        assert [b["version"] for b in after_two["time_blocks"]] == [1, 1]
        move = put_block(task_id, b2, 1, "2026-12-09T13:00:00Z", "2026-12-09T13:45:00Z")
        after_move = call(url, "/commands", laptop, move)["task"]
        assert after_move["version"] == 2 and after_move["deadline"] == initial_deadline["deadline"]
        assert after_move["time_blocks"][0] == after_two["time_blocks"][0]
        assert after_move["time_blocks"][1]["id"] == b2 and after_move["time_blocks"][1]["version"] == 2
        stale = put_block(task_id, b2, 1, "2026-12-09T11:00:00Z", "2026-12-09T11:50:00Z")
        conflict = call(url, "/commands", phone, stale, expect=409)
        assert conflict["code"] == "version_conflict"
        assert conflict["details"] == {"entity_type": "time_block", "current": after_move["time_blocks"][1]}

        day_result = call(url, day, mcp)
        assert day_result["start_utc"] == "2026-12-08T13:00:00Z"
        assert day_result["end_utc"] == "2026-12-09T13:00:00Z"
        assert [b["id"] for b in day_result["time_blocks"]] == [b1]
        deadline_exact = planned("set_task_deadline", task_id=task_id, expected_version=2,
                                 deadline={"kind": "date_time", "at_utc": "2026-12-08T14:20:00+00:00",
                                           "display_tzid": "Europe/Berlin"})
        exact = call(url, "/commands", laptop, deadline_exact)["task"]["deadline"]
        assert exact["at_utc"] == "2026-12-08T14:20:00Z"
        assert call(url, day, mcp)["deadlines"][0]["deadline"] == exact
        assert call(url, "/days/2026-12-09?tz=Europe%2FBerlin", mcp)["deadlines"] == []
        assert call(url, day.replace("Asia%2FSakhalin", "Mars%2FOlympus"), mcp, expect=422)["code"] == "invalid_value"

        one = put_item(task_id, i1, None, "Согласовать список", False, 1)
        two = put_item(task_id, i2, None, "Проверить цифры", False, 2)
        call(url, "/commands", phone, one)
        call(url, "/commands", laptop, two)
        check_one = put_item(task_id, i1, 1, "Согласовать список", True, 1)
        check_two = put_item(task_id, i2, 1, "Проверить цифры", True, 2)
        with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
            futures = [
                pool.submit(call, url, "/commands", phone, check_one),
                pool.submit(call, url, "/commands", laptop, check_two),
            ]
            for future in futures:
                assert future.result()["task"]["version"] == 3
        merged = task_at(url, phone, task_id)
        assert [(q["id"], q["version"], q["done"]) for q in merged["checklist"]] == [(i1, 2, True), (i2, 2, True)]
        stale_check = put_item(task_id, i1, 1, "Старый текст", False, 1)
        assert call(url, "/commands", phone, stale_check, expect=409)["details"]["entity_type"] == "checklist_item"

        remove = planned("delete_time_block", task_id=task_id, block_id=b1, expected_version=1)
        removed = call(url, "/commands", phone, remove)
        assert call(url, "/commands", phone, remove) == removed
        assert call(url, "/commands", phone, crossing) == cross  # original receipt; it doesn't resurrect
        resurrect = put_block(task_id, b1, None, "2026-12-08T12:50:00Z", "2026-12-08T13:20:00Z")
        assert call(url, "/commands", laptop, resurrect, expect=409)["code"] == "target_deleted"
        drop = planned("delete_checklist_item", task_id=task_id, item_id=i1, expected_version=2)
        assert [c["id"] for c in call(url, "/commands", laptop, drop)["task"]["checklist"]] == [i2]
        clear = planned("set_task_deadline", task_id=task_id, expected_version=3, deadline=None)
        final = call(url, "/commands", laptop, clear)
        assert final["task"]["deadline"] is None
        assert [b["id"] for b in final["task"]["time_blocks"]] == [b2]
        assert call(url, day, mcp)["deadlines"] == []
        batched = call(url, "/changes?limit=50", laptop)
        assert len(batched["items"]) == 13 and batched["items"][-1] == final

    with server(exe, db) as url:
        assert task_at(url, phone, task_id) == final["task"]
        assert call(url, "/changes?cursor=" + quote(final["cursor"]), phone)["items"] == []
        assert call(url, "/commands", laptop, resurrect, expect=409)["code"] == "target_deleted"
    with sqlite3.connect(db) as conn:
        assert conn.execute("pragma user_version").fetchone() == (3,)
        assert list(conn.execute("pragma foreign_key_check")) == []
        assert conn.execute("select deleted,version from blocks where id=?", (b1,)).fetchone() == (1, 2)
        assert conn.execute("select deleted,version from checklist where id=?", (i1,)).fetchone() == (1, 3)
        assert conn.execute("select count(*) from audit").fetchone() == (13,)
    print("OK: date and UTC deadline, bounded local day, independent block/checklist revisions, overlapping intervals, tombstone and restart")


def migration_002_to_003(exe, db):
    with sqlite3.connect(db) as conn:
        conn.executescript((Path(__file__).parent / "../sql/001_init.sql").read_text())
        conn.execute("INSERT INTO server_meta VALUES (1, '11111111-1111-4111-8111-111111111111')")
        conn.execute("INSERT INTO tasks (id,version,title,body_md,status,search_text) VALUES ('existing-root',1,'Existing','body','open','Existing')")
        conn.executescript((Path(__file__).parent / "../sql/002_calendar.sql").read_text())
        conn.execute("PRAGMA application_id = 1146509617")
        conn.execute("PRAGMA user_version = 2")
    db.chmod(0o600)
    with server(exe, db):
        pass
    with sqlite3.connect(db) as conn:
        cols = {row[1]: row for row in conn.execute("PRAGMA table_info(tasks)")}
        assert "parent_id" in cols and cols["parent_id"][3] == 0
        assert conn.execute("SELECT id,parent_id FROM tasks").fetchall() == [("existing-root", None)]
        assert conn.execute("SELECT name FROM sqlite_schema WHERE type='index' AND name='tasks_by_parent'").fetchone()
        assert conn.execute("PRAGMA user_version").fetchone() == (3,)
    print("OK: v2 database upgrades to v3; existing tasks remain roots")


def upgrade(previous, exe, db):
    auth = token(previous, db, "replica")
    task_id = fresh()
    create = planned("create_inbox_task", task_id=task_id, title="Сохранится после миграции")
    with server(previous, db) as url:
        old = call(url, "/commands", auth, create)
        old_generation = call(url, "/meta", auth)["generation"]
    with server(exe, db) as url:
        assert call(url, "/meta", auth)["generation"] == old_generation
        card = task_at(url, auth, task_id)
        assert card["title"] == old["task"]["title"] and card["version"] == old["task"]["version"]
        assert card["deadline"] is None and card["time_blocks"] == card["checklist"] == []
        retry = call(url, "/commands", auth, create)
        assert retry == {"task": card, "cursor": old["cursor"], "op_id": old["op_id"]}
        after = call(url, "/commands", auth, planned(
            "put_checklist_item", task_id=task_id, item_id=fresh(), expected_version=None,
            title="Работает после обновления", done=False, position=0,
        ))
        assert len(after["task"]["checklist"]) == 1
        assert call(url, "/changes?cursor=" + quote(old["cursor"]), auth)["items"] == [after]
    print("OK: existing v1 database, token, journal, original receipt and versions survive schema v2")


if __name__ == "__main__":
    binary = Path(sys.argv[1] if len(sys.argv) > 1 else "target/debug/dayvector-server").resolve()
    with TemporaryDirectory(prefix="dayvector-calendar-test-") as tmp:
        migration_002_to_003(binary, Path(tmp) / "v2.sqlite")
        calendar(binary, Path(tmp) / "calendar.sqlite")
        if len(sys.argv) > 2:
            upgrade(Path(sys.argv[2]).resolve(), binary, Path(tmp) / "v1.sqlite")
