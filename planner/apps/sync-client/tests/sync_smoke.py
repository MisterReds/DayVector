#!/usr/bin/env python3
"""Two disposable local replicas, real Axum server and a lost-ACK fixture."""
import contextlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import socket
import sqlite3
import subprocess
import sys
from tempfile import TemporaryDirectory
import threading
import urllib.error
import urllib.request

server_apps = Path(__file__).resolve().parents[2] / "server"
sys.path.insert(0, str(server_apps / "tests"))

from calendar_smoke import token
from http_smoke import call, fresh, planned, server


@contextlib.contextmanager
def lose_first_acceptance(url, drop=True):
    sent = []
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    class Handler(BaseHTTPRequestHandler):
        def bridge(self):
            assert self.path.startswith("/v1/") and not self.path.startswith("//")
            data = None
            if self.command == "POST":
                data = self.rfile.read(int(self.headers["Content-Length"]))
                sent.append(data)
            req = urllib.request.Request(
                url.removesuffix("/v1") + self.path, data,
                headers={k: self.headers[k] for k in ("Authorization", "Content-Type", "DayVector-Capabilities") if k in self.headers},
            )
            try:
                resp = opener.open(req, timeout=5)
            except urllib.error.HTTPError as err:
                resp = err
            with resp:
                status, payload = resp.status, resp.read()
            if drop and data is not None and len(sent) == 1:
                assert status == 200  # actual durable commit, only the ACK is lost
                self.close_connection = True
                self.connection.shutdown(socket.SHUT_RDWR)
                return
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)

        do_GET = bridge
        do_POST = bridge

        def log_message(self, *_):
            pass

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as httpd:
        t = threading.Thread(target=httpd.serve_forever, daemon=True)
        t.start()
        try:
            yield f"127.0.0.1:{httpd.server_port}", sent
        finally:
            httpd.shutdown()
            t.join(timeout=5)


def main(client, backend, d):
    db = d / "phone.sqlite3"
    second = d / "tablet.sqlite3"
    remote = d / "server.sqlite3"
    protected = d / "phone.token"
    phone, laptop = [token(backend, remote, "replica") for _ in range(2)]
    protected.touch(mode=0o600)
    protected.write_text(phone)
    a, b = fresh(), fresh()
    def invoke(*args, body=None, success=True):
        result = subprocess.run([str(client), *map(str, args)], input=json.dumps(body) if body else None,
                                capture_output=True, timeout=20, text=True)
        assert (result.returncode == 0) == success, (args[0], result.stderr)
        assert phone not in result.stdout and phone not in result.stderr
        return json.loads(result.stdout) if success else result.stderr

    def queue(kind, **fields):
        return invoke("enqueue", db, "-", body={"type": kind, **fields})["op_id"]

    def snapshot(path=db):
        return invoke("show", path)

    def byid(card_id, path=db):
        return next(c for c in snapshot(path)["cards"] if c["id"] == card_id)

    def state(op, path=db):
        return next(o for o in snapshot(path)["outbox"] if o["op_id"] == op)

    first = queue("create_inbox_task", task_id=a, title="Офлайн из телефона", body_md="[Смета](https://example.invalid)")
    first_view = snapshot()
    assert first_view["cards"] == [] and state(first)["state"] == "pending"
    assert db.stat().st_mode & 0o777 == 0o600
    with socket.socket() as absent:
        absent.bind(("127.0.0.1", 0))  # no listener; connect fails, no accidental network
        invoke("sync-fixture", db, f"127.0.0.1:{absent.getsockname()[1]}", protected, success=False)
    assert snapshot() == first_view
    invoke("sync-fixture", db, "192.0.2.1:4088", protected, success=False)

    with server(backend, remote) as url:
        addr = url.removeprefix("http://").removesuffix("/v1")
        with lose_first_acceptance(url) as (proxy, calls):
            assert "outcome unknown" in invoke("sync-fixture", db, proxy, protected, success=False)
            assert state(first)["state"] == "pending"
            assert len(call(url, "/changes", laptop)["items"]) == 1
            assert byid_or_none(snapshot(), a) is None
            result = invoke("sync-fixture", db, proxy, protected)
            assert result["acknowledged"] == 1 and result["pulled"] == 1
            assert len(calls) == 2 and calls[0] == calls[1]
            assert len(call(url, "/changes", laptop)["items"]) == 1
            assert state(first)["state"] == "applied"
        tablet = invoke("sync-fixture", second, addr, protected)
        assert tablet["pulled"] == 1 and byid(a, second) == byid(a)

        stale = queue("patch_task", task_id=a, expected_version=1, title="Офлайн заголовок")
        later = queue("patch_task", task_id=a, expected_version=3, status="done")
        independent = queue("create_inbox_task", task_id=b, title="Независимая задача")
        remote_edit = planned("patch_task", task_id=a, expected_version=1, body_md="Изменено с другой машины")
        call(url, "/commands", laptop, remote_edit)
        summary = invoke("sync-fixture", db, addr, protected)
        assert summary["conflicts"] == 1 and summary["acknowledged"] == 1
        assert state(stale)["failure"]["code"] == "version_conflict"
        assert state(stale)["failure"]["details"]["current"]["version"] == 2
        assert state(later)["state"] == "pending" and state(independent)["state"] == "applied"
        assert byid(a)["body_md"] == "Изменено с другой машины"
        replaced = invoke("replace-conflict", db, stale, "-", body={"type": "patch_task", "task_id": a,
                          "expected_version": 2, "title": "Сохранили офлайн заголовок"})["op_id"]
        assert replaced != stale and state(stale)["state"] == "superseded"
        result = invoke("sync-fixture", db, addr, protected)
        assert result["acknowledged"] == 2 and result["conflicts"] == 0
        assert state(later)["state"] == state(replaced)["state"] == "applied"
        assert byid(a)["version"] == 4 and byid(a)["status"] == "done"
        assert byid(a)["title"] == "Сохранили офлайн заголовок"
        assert byid(a)["body_md"] == "Изменено с другой машины"
        assert byid(b)["title"] == "Независимая задача"

        block = fresh()
        schedule = queue("put_time_block", task_id=a, block_id=block, expected_version=None,
                         start_utc="2026-12-09T05:00:00Z", end_utc="2026-12-09T05:45:00Z",
                         display_tzid="Asia/Sakhalin")
        invoke("sync-fixture", db, addr, protected)
        assert state(schedule)["state"] == "applied"
        assert byid(a)["version"] == 4 and byid(a)["time_blocks"][0]["id"] == block
        invoke("sync-fixture", second, addr, protected)
        assert byid(a, second) == byid(a)
        assert invoke("sync-fixture", db, addr, protected)["pulled"] == 0
    with sqlite3.connect(db) as conn:
        assert conn.execute("pragma integrity_check").fetchone() == ("ok",)
        assert conn.execute("select count(*) from observed").fetchone() == (6,)
        assert conn.execute("select count(distinct op_id) from outbox").fetchone() == (6,)
        assert phone.encode() not in db.read_bytes()

    # Pointing at another owner history never wipes cached data or pending operations.
    other_db = d / "other.sqlite3"
    other = token(backend, other_db, "replica")
    other_token = d / "other.token"
    other_token.touch(mode=0o600)
    other_token.write_text(other)
    queue("create_inbox_task", task_id=fresh(), title="Останется в очереди")
    old = snapshot()
    with server(backend, other_db) as url:
        assert "remote history changed" in invoke(
            "sync-fixture", db, url.removeprefix("http://").removesuffix("/v1"), other_token, success=False)
        assert snapshot() == old
        assert call(url, "/changes", other)["items"] == []
    print("OK: offline queue and reopen, remote commit with lost ACK, bit-identical retry, two-device cursor replay, conflict isolation/resolution, child-only updates, and history-change refusal")


def pages(client, backend, d):
    db = d / "pager.sqlite3"
    remote = d / "pages.sqlite3"
    protected = d / "pager.token"
    auth = token(backend, remote, "replica")
    protected.touch(mode=0o600)
    protected.write_text(auth)
    with server(backend, remote) as url:
        for i in range(55):
            call(url, "/commands", auth, planned("create_inbox_task", task_id=fresh(), title="Page " + str(i)))
        addr = url.removeprefix("http://").removesuffix("/v1")
        cmd = [str(client), "sync-fixture", str(db), addr, str(protected)]
        result = json.loads(subprocess.check_output(cmd, text=True, timeout=20))
        assert result["pulled"] == 55 and not result["more_pages"]
        second = json.loads(subprocess.check_output(cmd, text=True, timeout=20))
        assert second["pulled"] == 0
        view = json.loads(subprocess.check_output([str(client), "show", str(db)], text=True, timeout=20))
        assert len(view["cards"]) == 55 and len(view["outbox"]) == 0
    print("OK: two transactional journal pages; empty replay appends no data")


def byid_or_none(data, key):
    return next((c for c in data["cards"] if c["id"] == key), None)


if __name__ == "__main__":
    app = Path(sys.argv[1] if len(sys.argv) > 1 else "target/debug/dayvector-sync-client").resolve()
    srv = Path(sys.argv[2] if len(sys.argv) > 2 else server_apps / "target/debug/dayvector-server").resolve()
    with TemporaryDirectory(prefix="dayvector-replica-") as work:
        main(app, srv, Path(work))
        pages(app, srv, Path(work))
