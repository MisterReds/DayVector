#!/usr/bin/env python3
"""The same I/O cycle as the Android worker, driven on Linux (not an APK)."""
import json
import sqlite3
import subprocess
import sys
from pathlib import Path
from tempfile import TemporaryDirectory

from sync_smoke import server
from tls_smoke import ephemeral_pki, https_front


def run(driver, backend, d):
    ca, _, cert, key = ephemeral_pki(d)
    a,b,bad,remote,cred = (d / x for x in ("a.sqlite","b.sqlite","bad.sqlite","remote.sqlite","replica.token"))
    cred.touch(mode=0o600)
    cred.write_text(subprocess.check_output(
        [str(backend),"issue-token",str(remote),"replica","cycle"],text=True,timeout=10).strip())

    def cli(*args, ok=True):
        p=subprocess.run([str(driver),*map(str,args)],capture_output=True,text=True,timeout=20)
        assert (p.returncode == 0)==ok,(args,p.stderr)
        return (json.loads(p.stdout) if p.stdout else None) if ok else p.stderr

    def rows(path, query):
        with sqlite3.connect(path) as conn:
            return conn.execute(query).fetchall()

    a_data=cli("seed",a)
    cli("init",b)
    bad_data=cli("seed",bad)
    # Simulate a pre-migration build's durable, root-shaped child request.
    with sqlite3.connect(bad) as con:
        seq,body=con.execute("SELECT seq,request_json FROM outbox").fetchone()
        request=json.loads(body)
        request["action"]["task_id"]=bad_data["child"]
        con.execute("UPDATE outbox SET task_id=?,request_json=? WHERE seq=?",
                    (bad_data["child"],json.dumps(request),seq))
    untouched=rows(bad,"SELECT * FROM outbox")

    with server(backend,remote) as address:
        with https_front(address,cert,key) as (origin,hits):
            assert "LegacySubtaskConflict" in cli("cycle",bad,origin,cred,ca,ok=False)
            assert hits==[] and rows(bad,"SELECT * FROM outbox")==untouched
            assert cli("cycle",a,origin,cred,ca)=={"supported":False,"sent":0,"received":0,"pending":1}
            assert hits.count("POST")==1
            assert not rows(a,"SELECT * FROM subtask_create_dispatch")

    payload=[]
    def lose_ack(path,body,status):
        if path == "/v1/subtasks" and body is not None:
            assert status==200
            payload.append(body)
            return len(payload)==1
        return False

    with server(backend,remote,flags=("--enable-subtask-create-read",)) as address:
        with https_front(address,cert,key,on_reply=lose_ack) as (origin,_):
            assert "outcome unknown" in cli("cycle",a,origin,cred,ca,ok=False)
            cli("edit",a,a_data["child"],a_data["root"])
            assert cli("cycle",a,origin,cred,ca)=={"supported":True,"sent":1,"received":1,"pending":0}
            assert len(payload)==2 and payload[0]==payload[1]
            assert cli("cycle",b,origin,cred,ca)=={"supported":True,"sent":0,"received":1,"pending":0}
            assert rows(b,"SELECT id,parent_id FROM tasks WHERE parent_id IS NOT NULL")==[(a_data["child"],a_data["root"])]
            assert rows(a,"SELECT title FROM tasks WHERE parent_id IS NOT NULL")==[("Моя правка",)]
            assert rows(remote,"SELECT count(*) FROM hierarchy_changes")==[(1,)]
            assert rows(remote,"SELECT count(*) FROM changes")==[(1,)]


if __name__=="__main__":
    with TemporaryDirectory() as d:
        run(Path(sys.argv[1]).resolve(),Path(sys.argv[2]).resolve(),Path(d))
    print("OK: Android I/O cycle on host; old child queue halted intact, old server works, two stores exchange without duplication")
