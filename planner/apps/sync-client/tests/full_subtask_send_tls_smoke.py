#!/usr/bin/env python3
"""Two native stores; negotiated rich initial snapshot, lost response, restart."""
import json
import sqlite3
import subprocess
import sys
from pathlib import Path
from tempfile import TemporaryDirectory

from full_subtask_receive_tls_smoke import token, server, ephemeral_pki, https_front

def run(driver, backend, tmp):
    a, b, db, ta, tb = (tmp / p for p in ("a.sqlite","b.sqlite","server.sqlite","a.token","b.token"))
    ca, bad, cert, key = ephemeral_pki(tmp)
    for f in (ta,tb):
        f.touch(mode=0o600)
        f.write_text(token(backend,db,"replica"))
    def step(*args, ok=True):
        p = subprocess.run([str(driver), *map(str,args)], capture_output=True, text=True, timeout=20)
        assert (p.returncode == 0) == ok, (args[0], p.stderr)
        return json.loads(p.stdout) if p.stdout else p.stderr
    def rows(path, sql):
        with sqlite3.connect(path) as conn:
            return conn.execute(sql).fetchall()

    ids = step("seed-rich",a)
    step("init",b)
    with server(backend,db,flags=("--enable-subtask-create-read",)) as live:
        with https_front(live,cert,key) as (origin,_):
            assert step("cycle",a,origin,ta,ca)["pending"] == 1
            assert rows(a,"SELECT scope FROM subtask_create_dispatch") == []
    payloads = []
    def lose_once(path, body, status):
        if path == "/v1/subtasks" and body is not None:
            assert status == 200
            payloads.append(body)
            return len(payloads) == 1
        return False
    with server(backend,db,flags=("--enable-subtask-plan",)) as live:
        with https_front(live,cert,key,on_reply=lose_once) as (origin,hits):
            step("cycle",a,origin,ta,bad,ok=False)
            assert hits == []
            step("cycle",a,origin,ta,ca,ok=False)
            assert len(payloads) == 1
            assert rows(a,"SELECT request,receipt FROM subtask_create_dispatch") == [(payloads[0],None)]
            original = json.loads(payloads[0])
            assert original["parent_id"] == ids["root"]
            rich = original["initial"]
            assert rich["done"] and rich["deadline"]["kind"] == "date_time"
            assert len(rich["time_blocks"]) == 2
            assert [check["done"] for check in rich["checklist"]] == [True,False]
            step("edit",a,ids["child"],ids["root"])
            assert step("cycle",a,origin,ta,ca)["sent"] == 1
            assert payloads == [payloads[0],payloads[0]]
            assert step("cycle",b,origin,tb,ca)["received"] == 1
            assert step("cycle",b,origin,tb,ca)["received"] == 0
            [(snapshot,)] = rows(b,"SELECT snapshot_json FROM subtask_plan_checkpoint")
            result = json.loads(snapshot)
            assert result["title"] == "Полная подзадача"
            assert result["deadline"] == rich["deadline"]
            for field in ("time_blocks","checklist"):
                assert len(result[field]) == len(rich[field])
                by_id = {item["id"]: item for item in result[field]}
                for expected in rich[field]:
                    got = by_id[expected["id"]]
                    assert {key: got[key] for key in expected} == expected
            assert rows(a,"SELECT title FROM tasks WHERE parent_id IS NOT NULL") == [("Моя правка",)]
            assert rows(db,"SELECT count(*) FROM subtask_create_receipts") == [(1,)]
            assert rows(db,"SELECT count(*) FROM hierarchy_changes") == [(1,)]

        c = tmp / "c.sqlite"
        step("seed",c)
        [(basic_op,)] = rows(c,"SELECT op_id FROM subtask_create_intents")
        payloads.clear()
        with https_front(live,cert,key,on_reply=lose_once) as (origin,_):
            step("legacy",c,origin,ta,ca)
            step("send",c,origin,ta,ca,basic_op,ok=False)
            assert len(payloads) == 1
            assert "initial" not in json.loads(payloads[0])
            [(old_scope, old_wire)] = rows(c,"SELECT scope,request FROM subtask_create_dispatch")
            assert old_wire == payloads[0] and not old_scope.endswith("subtask-plan-v1")
            assert step("cycle",c,origin,ta,ca)["sent"] == 1
            assert payloads == [old_wire,old_wire]
            assert rows(db,"SELECT count(*) FROM subtask_create_receipts") == [(2,)]

if __name__ == "__main__":
    with TemporaryDirectory() as tmp:
        run(Path(sys.argv[1]).resolve(),Path(sys.argv[2]).resolve(),Path(tmp))
    print("OK: two stores exchanged rich fields over HTTPS; old mode retained queued rich card; exact retry after lost ACK; one receipt, offline edit retained")
