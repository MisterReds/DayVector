#!/usr/bin/env python3
"""Rich creates in ordinary serve, with narrow scope and compatible old snapshots."""
import copy
import sqlite3
import sys
from pathlib import Path
from tempfile import TemporaryDirectory

from calendar_smoke import token
from http_smoke import call, fresh, planned, server
from subtask_contract_smoke import CAP, FLAG, contract

FULL = CAP + ",subtask-plan-v1"
PLAN_FLAG = ("--enable-subtask-plan",)


def run(exe, temp):
    db = temp / "server.sqlite"
    replica = token(exe, db, "replica")
    read = token(exe, db, "read")
    root, base_child, rich_child = fresh(), fresh(), fresh()
    plain = {"op_id":fresh(), "task_id":base_child,"parent_id":root,"title":"Простая"}
    rich = {"op_id":fresh(), "task_id":rich_child,"parent_id":root,"title":"Полная",
            "body_md":"[Ссылка](https://example.invalid)",
            "initial":{"done":True,
                "deadline":{"kind":"date_time","at_utc":"2026-12-12T02:30:00Z","display_tzid":"Asia/Sakhalin"},
                "time_blocks":[{"id":fresh(),"start_utc":"2026-12-12T01:00:00Z",
                                "end_utc":"2026-12-12T01:40:00Z","display_tzid":"Asia/Sakhalin"}],
                "checklist":[{"id":fresh(),"title":"Первый","done":True},{"id":fresh(),"title":"Второй"}]}}
    with server(exe,db,flags=FLAG) as base:
        call(base,"/commands",replica,planned("create_inbox_task",task_id=root,title="Корень"))
        before=call(base,"/changes",replica)
        first=contract(base,"/subtasks",replica,plain)
        contract(base,"/subtasks",replica,rich,expect=404,cap=FULL)
    with sqlite3.connect(db) as con:
        assert con.execute("PRAGMA user_version").fetchone()==(4,)

    def query(q):
        with sqlite3.connect(db) as con:
            return con.execute(q).fetchall()

    with server(exe,db,flags=PLAN_FLAG) as live:
        assert call(live,"/meta",replica)["capabilities"] == [CAP,"subtask-plan-v1"]
        assert "capabilities" not in call(live,"/meta",read)
        assert contract(live,"/subtasks",replica,plain)==first
        contract(live,"/subtasks",replica,rich,expect=422)
        contract(live,"/subtasks",read,rich,expect=403,cap=FULL)

        bad=copy.deepcopy(rich)
        bad["initial"]["checklist"][1]["title"]=""
        contract(live,"/subtasks",replica,bad,expect=422,cap=FULL)
        assert query("SELECT count(*) FROM tasks")==[(2,)]
        assert query("SELECT count(*) FROM blocks")==[(0,)]
        assert query("SELECT count(*) FROM checklist")==[(0,)]
        assert query("SELECT count(*) FROM subtask_create_receipts")==[(1,)]
        assert query("SELECT count(*) FROM hierarchy_changes")==[(1,)]

        receipt=contract(live,"/subtasks",replica,rich,cap=FULL)
        assert contract(live,"/subtasks",replica,rich,cap=FULL)==receipt
        card=receipt["task"]
        assert (card["parent_id"],card["status"],card["body_md"])==(root,"done",rich["body_md"])
        assert card["deadline"]==rich["initial"]["deadline"]
        assert [b["id"] for b in card["time_blocks"]]==[rich["initial"]["time_blocks"][0]["id"]]
        assert [x["done"] for x in card["checklist"]]==[True,False]

        colliding=copy.deepcopy(rich)
        colliding.update(op_id=fresh(),task_id=fresh())
        contract(live,"/subtasks",replica,colliding,expect=409,cap=FULL)
        assert query("SELECT count(*) FROM tasks")==[(3,)]
        assert query("SELECT count(*) FROM blocks")==[(1,)]
        assert query("SELECT count(*) FROM checklist")==[(2,)]
        assert query("SELECT count(*) FROM subtask_create_receipts")==[(2,)]

        endpoint="/subtasks?cursor="+first["cursor"]
        assert contract(live,endpoint,replica,cap=FULL)["items"]==[receipt]
        [projection]=contract(live,endpoint,replica)["items"]
        assert projection["cursor"]==receipt["cursor"]
        assert projection["task"]=={**card,"status":"open","deadline":None,"time_blocks":[],"checklist":[]}
        assert call(live,"/changes",replica)==before
        assert {x["id"] for x in call(live,"/tasks",replica)["items"]}=={root}
        assert query("PRAGMA user_version")==[(5,)]

    # Same new binary with the rich flag off: base clients still work,
    # no new rich reads are offered, rich data stays available on re-enable.
    with server(exe,db,flags=FLAG) as live:
        assert call(live,"/meta",replica)["capabilities"]==[CAP]
        assert contract(live,endpoint,replica)["items"]==[projection]
        contract(live,endpoint,replica,expect=404,cap=FULL)
    with server(exe,db,flags=PLAN_FLAG) as live:
        assert contract(live,"/subtasks",replica,rich,cap=FULL)==receipt
        assert contract(live,endpoint,replica,cap=FULL)["items"]==[receipt]


if __name__=="__main__":
    with TemporaryDirectory() as d:
        run(Path(sys.argv[1]).resolve(),Path(d))
    print("OK: rich subtask create/receipt atomic, tracks IDs, old projection and token scope preserved")
