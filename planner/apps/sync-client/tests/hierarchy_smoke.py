#!/usr/bin/env python3
"""Drive the compiled Rust client, not Python surrogate replicas."""
import json
import socket
import sqlite3
import subprocess
import sys
import tempfile
from pathlib import Path

from sync_smoke import fresh, lose_first_acceptance, server

def run(client, backend, d):
    a, b, remote, other = (d / (name + ".sqlite") for name in ("replica-a","replica-b","server","other"))
    at, bt = d / "a.token", d / "b.token"
    root, child = fresh(), fresh()
    def issue(db, path, label):
        secret = subprocess.check_output([str(backend), "issue-token", str(db), "replica", label], text=True).strip()
        path.touch(mode=0o600)
        path.write_text(secret)
    def cli(*args, body=None, ok=True):
        r = subprocess.run([str(client),*map(str,args)],input=json.dumps(body) if body else None,text=True,
                           capture_output=True,timeout=20)
        assert (r.returncode == 0) == ok, (args[0],r.stderr)
        return json.loads(r.stdout) if ok else r.stderr
    def address(url):
        return url.removeprefix("http://").removesuffix("/v1")
    def queued(path):
        return cli("show-hierarchy-fixture", path)
    def legacy(path):
        return cli("show", path)
    with server(backend, remote, "serve-hierarchy-fixture") as url:
        issue(remote, at, "first")
        issue(remote, bt, "second")
        cli("enqueue", a, "-", body={"type":"create_inbox_task","task_id":root,"title":"Проект"})
        cli("sync-fixture", a, address(url), at)
        cli("sync-fixture", b, address(url), bt)
        cli("enqueue", a, "-", body={"type":"patch_task","task_id":root,"title":"Офлайн-правка корня","expected_version":1})
        old_a, old_b = legacy(a), legacy(b)
        assert [x["state"] for x in old_a["outbox"]] == ["applied","pending"]
        assert old_a["cursor"] == old_b["cursor"]
    task = {"task_id":child,"parent_id":root,"title":"Офлайн-подзадача","body_md":"[Исходник](https://example.invalid)"}
    op = cli("enqueue-hierarchy-fixture", a, "-", body=task)["op_id"]
    offline = queued(a)
    assert offline["outbox"] == [{"op_id":op,"draft":{**task,"op_id":op},"state":"pending","receipt":None}]
    with socket.socket() as absent:
        absent.bind(("127.0.0.1",0))
        cli("sync-hierarchy-fixture",a,f"127.0.0.1:{absent.getsockname()[1]}",at,ok=False)
    assert queued(a) == offline
    with server(backend, remote, "serve-hierarchy-fixture") as url:
        with lose_first_acceptance(url) as (proxy, wire):
            assert "outcome unknown" in cli("sync-hierarchy-fixture",a,proxy,at,ok=False)
            assert queued(a)["outbox"] == offline["outbox"]
            assert len(wire) == 1 and json.loads(wire[0])["op_id"] == op
            frozen = wire[0]
            assert legacy(a) == old_a
    with server(backend, remote, "serve-hierarchy-fixture") as url:
        with lose_first_acceptance(url, drop=False) as (proxy, retransmit):
            done = cli("sync-hierarchy-fixture",a,proxy,at)
            assert done["acknowledged"] == 1 and retransmit == [frozen]
        cli("sync-hierarchy-fixture",b,address(url),bt)
        ours, theirs = queued(a), queued(b)
        assert ours["cursor"] == theirs["cursor"] and ours["cursor"].startswith("h1:")
        assert ours["cards"] == theirs["cards"]
        card, = theirs["cards"]
        assert card["id"] == child and card["parent_id"] == root and card["body_md"] == task["body_md"]
        assert card["title"] == task["title"] and card["version"] == 1
        assert ours["outbox"][0]["state"] == "applied" and ours["outbox"][0]["receipt"] == ours["cursor"]
        assert json.loads(frozen) == ours["outbox"][0]["draft"]
        assert cli("sync-hierarchy-fixture",a,address(url),at)["acknowledged"] == 0
        assert legacy(a) == old_a and legacy(b) == old_b
    with sqlite3.connect(remote) as con:
        for table in ("hierarchy_changes","hierarchy_fixture_receipts","changes"):
            assert con.execute(f"SELECT COUNT(*) FROM {table}").fetchone() == (1,)
    with server(backend, other, "serve-hierarchy-fixture") as url:
        wrong = d / "other.token"
        issue(other, wrong, "wrong-generation")
        assert "history changed" in cli("sync-hierarchy-fixture",a,address(url),wrong,ok=False)
        assert queued(a) == ours and legacy(a) == old_a

if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        run(Path(sys.argv[1]).resolve(),Path(sys.argv[2]).resolve(),Path(tmp))
    print("Rust offline hierarchy fixture: two SQLite replicas, lost ACK, restart, preserved legacy state")
