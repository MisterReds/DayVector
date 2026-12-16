#!/usr/bin/env python3
"""Two existing Rust clients negotiate a limited fixture capability over trusted TLS."""
import json
import sqlite3
import subprocess
import sys
from pathlib import Path
from tempfile import TemporaryDirectory
from tls_smoke import ephemeral_pki, https_front
from sync_smoke import fresh, server

MODE = "sync-hierarchy-https-fixture"

def run(client, backend, d):
    ca, wrong_ca, cert, key = ephemeral_pki(d)
    a,b,db,ta,tb = (d/x for x in ("first.sqlite","second.sqlite","server.sqlite","first.token","second.token"))
    root,child = fresh(),fresh()
    def cli(*args, body=None, ok=True):
        r = subprocess.run([str(client),*map(str,args)],input=json.dumps(body) if body else None,
                           text=True,capture_output=True,timeout=20)
        assert (r.returncode == 0) == ok,(args[0],r.stderr)
        return json.loads(r.stdout) if ok else r.stderr
    with server(backend,db,"serve-hierarchy-fixture") as loop:
        for p,label in [(ta,"first-replica"),(tb,"second-replica")]:
            p.touch(mode=0o600)
            p.write_text(subprocess.check_output([str(backend),"issue-token",str(db),"replica",label],text=True).strip())
        with https_front(loop,cert,key) as (origin,calls):
            cli("enqueue",a,"-",body={"type":"create_inbox_task","task_id":root,"title":"Корень"})
            cli("sync-https",a,origin,ta,ca)
            assert calls.count("POST") == 1
    cli("enqueue-hierarchy-fixture",a,"-",body={"task_id":child,"parent_id":root,"title":"Дочерняя","body_md":"Заметка"})
    initial = cli("show-hierarchy-fixture",a)
    initial_legacy = cli("show",a)

    # Same DB, credentials and generation: normal serve omits just the fixture capability.
    with server(backend,db) as loop:
        with https_front(loop,cert,key) as (origin,calls):
            assert "did not negotiate" in cli(MODE,a,origin,ta,ca,ok=False)
            assert calls == ["GET"]
    assert cli("show-hierarchy-fixture",a) == initial and cli("show",a) == initial_legacy
    with server(backend,db,"serve-hierarchy-fixture") as loop:
        with https_front(loop,cert,key) as (origin,calls):
            assert "verified HTTPS" in cli(MODE,a,origin,ta,wrong_ca,ok=False)
            assert "verified HTTPS" in cli(MODE,a,origin.replace("localhost","127.0.0.1"),ta,ca,ok=False)
            assert "HTTPS origin" in cli(MODE,a,origin.replace("https:","http:"),ta,ca,ok=False)
            assert calls == []
            assert cli("show-hierarchy-fixture",a) == initial
            assert cli(MODE,a,origin,ta,ca)["acknowledged"] == 1
            assert cli(MODE,b,origin,tb,ca)["acknowledged"] == 0
            assert calls.count("POST") == 1 and calls[0] == "GET"
            left,right = [cli("show-hierarchy-fixture",p) for p in (a,b)]
            assert left["cards"] == right["cards"]
            card, = right["cards"]
            assert (card["id"],card["parent_id"],card["body_md"]) == (child,root,"Заметка")
            assert left["outbox"][0]["state"] == "applied"
            assert cli("show",a) == initial_legacy
    with sqlite3.connect(db) as con:
        for table in ("hierarchy_changes","hierarchy_fixture_receipts","changes"):
            assert con.execute(f"SELECT COUNT(*) FROM {table}").fetchone() == (1,)

if __name__ == "__main__":
    with TemporaryDirectory() as tmp:
        run(Path(sys.argv[1]).resolve(),Path(sys.argv[2]).resolve(),Path(tmp))
    print("Negotiated HTTPS fixture: two replicas, capability refusal, wrong CA/name without POST")
