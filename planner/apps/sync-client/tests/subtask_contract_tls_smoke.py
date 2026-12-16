#!/usr/bin/env python3
"""Real restricted server and two native SQLite Stores, using the production HTTPS client."""
import json
import sqlite3
import subprocess
import sys
from pathlib import Path
from tempfile import TemporaryDirectory
from sync_smoke import server
from tls_smoke import ephemeral_pki, https_front

FLAG = ("--enable-subtask-create-read",)


def run(driver, backend, d):
    ca, wrong_ca, leaf, key = ephemeral_pki(d)
    a,b,db,ta,tb = (d/x for x in ("a.sqlite","b.sqlite","remote.sqlite","a.token","b.token"))

    def cli(*args, ok=True):
        proc = subprocess.run([str(driver),*map(str,args)], capture_output=True,text=True,timeout=15)
        assert (proc.returncode==0) == ok, (args[0],proc.stderr)
        return (json.loads(proc.stdout) if proc.stdout else None) if ok else proc.stderr

    def sql(path, stmt):
        with sqlite3.connect(path) as conn:
            return conn.execute(stmt).fetchall()

    def legacy(path):
        return [sql(path, f"SELECT * FROM {t}") for t in ("outbox","replica","observed")]

    for p,label in [(ta,"a"),(tb,"b")]:
        p.touch(mode=0o600)
        p.write_text(subprocess.check_output([str(backend),"issue-token",str(db),"replica",label],
                                             text=True,timeout=15).strip())
    seed = cli("seed",a)
    op, = sql(a,"SELECT op_id FROM subtask_create_intents")[0]
    cli("init",b)
    with server(backend,db) as address:
        with https_front(address,leaf,key) as (origin,hits):
            cli("legacy",a,origin,ta,ca)
            initial = legacy(a)
            hits.clear()
            assert "did not negotiate" in cli("send",a,origin,ta,ca,op,ok=False)
            assert hits == ["GET"]
            assert not sql(a,"SELECT * FROM subtask_create_dispatch")

    payloads = []
    def drop_ack(path,payload,status):
        if path == "/v1/subtasks" and payload is not None:
            assert status == 200
            payloads.append(payload)
            return len(payloads) == 1
        return False

    with server(backend,db,flags=FLAG) as address:
        with https_front(address,leaf,key,on_reply=drop_ack) as (origin,hits):
            assert "verified HTTPS" in cli("send",a,origin,ta,wrong_ca,op,ok=False)
            assert "verified HTTPS" in cli("send",a,origin.replace("localhost","127.0.0.1"),ta,ca,op,ok=False)
            assert hits == [] and not sql(a,"SELECT * FROM subtask_create_dispatch")
            assert "outcome unknown" in cli("send",a,origin,ta,ca,op,ok=False)
            assert sql(a,"SELECT request,receipt FROM subtask_create_dispatch") == [(payloads[0],None)]
            assert sql(db,"SELECT count(*) FROM subtask_create_receipts") == [(1,)]
            cli("edit",a,seed["child"],seed["root"])
            ack = cli("send",a,origin,ta,ca,op)["receipt"]
            assert payloads[0] == payloads[1] and len(payloads) == 2
            assert cli("send",a,origin,ta,ca,op)["receipt"] is None
            assert cli("receive",a,origin,ta,ca) == {"count":1,"more":False}
            assert sql(a,"SELECT title FROM tasks WHERE parent_id IS NOT NULL") == [("Моя правка",)]
            assert sql(a,"SELECT receipt FROM subtask_create_dispatch") == [(ack,)]

            assert "родительскую" in cli("receive",b,origin,tb,ca,ok=False)
            assert not sql(b,"SELECT * FROM tasks") and not sql(b,"SELECT * FROM subtask_receive")
            cli("legacy",b,origin,tb,ca)
            b_legacy = legacy(b)
            with sqlite3.connect(b) as con:
                con.execute("""CREATE TRIGGER fail_cursor BEFORE INSERT ON subtask_receive
                    BEGIN SELECT RAISE(ABORT,'simulated cursor write failure'); END""")
            assert "simulated cursor write failure" in cli("receive",b,origin,tb,ca,ok=False)
            assert not sql(b,"SELECT id FROM tasks WHERE parent_id IS NOT NULL")
            assert not sql(b,"SELECT * FROM subtask_receive")
            with sqlite3.connect(b) as con:
                con.execute("DROP TRIGGER fail_cursor")
            assert cli("receive",b,origin,tb,ca) == {"count":1,"more":False}
            assert cli("receive",b,origin,tb,ca) == {"count":0,"more":False}
            assert sql(b,"SELECT id,parent_id,title FROM tasks WHERE parent_id IS NOT NULL") == [
                (seed["child"],seed["root"],"Первая версия")]
            assert sql(b,"SELECT cursor FROM subtask_receive") == [(ack,)]
            assert legacy(a) == initial and legacy(b) == b_legacy
            assert sql(db,"SELECT count(*) FROM hierarchy_changes") == [(1,)]
            assert sql(db,"SELECT count(*) FROM changes") == [(1,)]


if __name__ == "__main__":
    with TemporaryDirectory() as d:
        run(Path(sys.argv[1]).resolve(),Path(sys.argv[2]).resolve(),Path(d))
    print("OK: two native Stores via real HTTPS; capability and CA gate, lost ACK, delayed parent, independent cursor")
