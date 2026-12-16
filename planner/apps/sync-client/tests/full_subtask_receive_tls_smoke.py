#!/usr/bin/env python3
"""Full-plan receive through the strict native HTTPS client into a private SQLite replica."""
import json
import sqlite3
import subprocess
import sys
import uuid
from pathlib import Path
from tempfile import TemporaryDirectory

SERVER_TESTS = Path(__file__).resolve().parents[2] / "server" / "tests"
sys.path.insert(0, str(SERVER_TESTS))

from calendar_smoke import token
from http_smoke import call, fresh, planned, server
from subtask_contract_smoke import CAP, contract
from tls_smoke import ephemeral_pki, https_front

PLAN = CAP + ",subtask-plan-v1"


def run(driver, backend, d):
    ca, _, cert, key = ephemeral_pki(d)
    db, local, token_path = d / "server.sqlite", d / "replica.sqlite", d / "replica.token"
    auth = token(backend, db, "replica")
    token_path.touch(mode=0o600)
    token_path.write_text(auth)
    def run_driver(*args, ok=True):
        p = subprocess.run([str(driver), *map(str, args)], capture_output=True, text=True, timeout=20)
        assert (p.returncode == 0) == ok, (args[0], p.stderr)
        return json.loads(p.stdout) if p.stdout else p.stderr
    def rows(sql, params=()):
        with sqlite3.connect(local) as con:
            return con.execute(sql, params).fetchall()

    root, new_id, existing_id = fresh(), fresh(), fresh()
    with server(backend, db, flags=("--enable-subtask-plan",)) as live:
        call(live, "/commands", auth, planned("create_inbox_task", task_id=root, title="Корень"))
        # Existing simplified local card represents an earlier projection/offline edit.
        run_driver("init", local)
        with https_front(live, cert, key) as (origin, requests):
            run_driver("legacy", local, origin, token_path, ca)
            with sqlite3.connect(local) as con:
                con.execute("INSERT INTO tasks(id,title,body_md,done,parent_id) VALUES(?,?,?,?,?)",
                            (existing_id, "Моя офлайн-правка", "локальная заметка", 0, root))
            def rich(task_id, title, op_id):
                return {"op_id": str(op_id), "task_id": str(task_id), "parent_id": str(root),
                    "title": title, "body_md": "полная заметка",
                    "initial": {"done": True,
                        "deadline": {"kind": "date", "date": "2026-12-18"},
                        "time_blocks": [{"id": str(uuid.uuid4()), "start_utc": "2026-12-12T01:00:00Z",
                            "end_utc": "2026-12-12T01:40:00Z", "display_tzid": "Asia/Sakhalin"}],
                        "checklist": [{"id": str(uuid.uuid4()), "title": "Проверить", "done": True}]}}
            r1 = contract(live, "/subtasks", auth, rich(new_id, "Новая полная", fresh()), cap=PLAN)
            r2 = contract(live, "/subtasks", auth, rich(existing_id, "Удалённая версия", fresh()), cap=PLAN)
            assert rows("SELECT cursor FROM subtask_plan_receive") == []
            assert rows("SELECT cursor FROM subtask_receive") == []
            with sqlite3.connect(local) as con:
                con.execute("CREATE TRIGGER fail_plan BEFORE INSERT ON subtask_plan_checkpoint BEGIN SELECT RAISE(ABORT,'checkpoint validation fixture'); END")
            err = run_driver("receive-full", local, origin, token_path, ca, ok=False)
            assert "checkpoint validation fixture" in err
            assert rows("SELECT id FROM tasks WHERE id=?", (new_id,)) == []
            assert rows("SELECT cursor FROM subtask_plan_receive") == []
            assert rows("SELECT cursor FROM subtask_receive") == []
            with sqlite3.connect(local) as con:
                con.execute("DROP TRIGGER fail_plan")
            result = run_driver("receive-full", local, origin, token_path, ca)
            assert result == {"count": 2, "more": False}
            assert rows("SELECT cursor FROM subtask_receive") == []
            assert rows("SELECT cursor FROM subtask_plan_receive") == [(r2["cursor"],)]
            assert run_driver("receive-full", local, origin, token_path, ca) == {"count": 0, "more": False}
            [snapshot_json] = rows("SELECT snapshot_json FROM subtask_plan_checkpoint WHERE task_id=?", (new_id,))
            snapshot = json.loads(snapshot_json[0])
            assert snapshot["deadline"] == r1["task"]["deadline"]
            assert snapshot["time_blocks"][0]["id"] == r1["task"]["time_blocks"][0]["id"]
            assert snapshot["checklist"][0]["id"] == r1["task"]["checklist"][0]["id"]
            assert rows("SELECT deadline_utc FROM tasks WHERE id=?", (new_id,)) == [(None,)]
            assert rows("SELECT id FROM time_blocks WHERE task_id=?", (new_id,)) == [(snapshot["time_blocks"][0]["id"],)]
            assert rows("SELECT id,done FROM checklist_items WHERE task_id=?", (new_id,)) == [(snapshot["checklist"][0]["id"],1)]
            assert rows("SELECT title,body_md,done,parent_id FROM tasks WHERE id=?", (new_id,)) == [
                ("Новая полная", "полная заметка", 1, root)]
            assert rows("SELECT title,body_md FROM tasks WHERE id=?", (existing_id,)) == [
                ("Моя офлайн-правка", "локальная заметка")]
            assert rows("SELECT count(*) FROM subtask_plan_checkpoint WHERE task_id=?", (existing_id,)) == [(0,)]
            assert requests.count("GET") >= 3
            second = d / "second-replica.sqlite"
            run_driver("init", second)
            assert run_driver("cycle", second, origin, token_path, ca) == {
                "supported": True, "sent": 0, "received": 2, "pending": 0,
            }
            with sqlite3.connect(second) as con:
                assert con.execute("SELECT cursor FROM subtask_receive").fetchall() == []
                assert con.execute("SELECT cursor FROM subtask_plan_receive").fetchall() == [(r2["cursor"],)]
                assert con.execute("SELECT count(*) FROM subtask_plan_checkpoint").fetchone() == (2,)

            collision = run_driver("save-root", local, "Unsent local root")["id"]
            def state():
                with sqlite3.connect(local) as con:
                    return list(con.iterdump())
            saved = state()
            contract(live, "/subtasks", auth, rich(fresh(), "Сосед", fresh()), cap=PLAN)
            contract(live, "/subtasks", auth, rich(collision, "Другая связь", fresh()), cap=PLAN)
            for _ in range(2):
                error = run_driver("receive-full", local, origin, token_path, ca, ok=False)
                assert "конфликтует с локальной связью" in error
                assert state() == saved
            print("PASS collision on unsent root retained original command and rolled back adjacent plan and cursor twice")


if __name__ == "__main__":
    with TemporaryDirectory() as tmp:
        run(Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve(), Path(tmp))
    print("OK: strict HTTPS full snapshot receive; independent checkpoint rolls back atomically; new card added, prior offline edit retained")
