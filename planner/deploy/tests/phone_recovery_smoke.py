"""Synthetic Linux self-host -> two HTTPS replicas -> new server and fresh replica."""
import contextlib
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
from tempfile import TemporaryDirectory

from deploy_smoke import cmd, op, server, vacant_port
from calendar_smoke import token
from http_smoke import call, fresh, planned, server as direct
from subtask_contract_smoke import contract
from tls_smoke import ephemeral_pki, https_front

CAPS = ["subtask-create-read-v1", "subtask-plan-v1", "subtask-update-v1"]
DB = "dayvector.sqlite"


def rows(db, query):
    with contextlib.closing(sqlite3.connect(db.as_uri() + "?mode=ro", uri=True)) as con:
        return con.execute(query).fetchall()


def credential(command, state, label):
    out = op(command, "phone-token", label)
    path = state / f"phone-{label}.token"
    assert path.stat().st_mode & 0o777 == 0o600
    assert ("Revocation ID: " + path.read_text().split(".")[1]) in out
    return path


def upgrades(exe, base):
    sql = Path(__file__).resolve().parents[2] / "apps/server/sql"
    for version in range(1, 6):
        state = base / f"upgrade-{version}"
        state.mkdir(mode=0o700)
        db = state / DB
        db.touch(mode=0o600)
        # Files through v2 predate hierarchy. Use the exact historical DDL.
        if version <= 2:
            with contextlib.closing(sqlite3.connect(db)) as c, c:
                c.executescript((sql / "001_init.sql").read_text())
                if version == 2:
                    c.executescript((sql / "002_calendar.sql").read_text())
                c.execute("PRAGMA application_id=1146509617")
                c.execute(f"PRAGMA user_version={version}")
                c.execute("INSERT INTO server_meta VALUES(1,?)", (fresh(),))
                c.execute("INSERT INTO tasks(id,version,title,body_md,status,search_text) "
                          "VALUES (?,1,'old','','open','old')", (fresh(),))
        else:
            auth = token(exe, db, "replica")
            flags = {3: (), 4: ("--enable-subtask-create-read",), 5: ("--enable-subtask-plan",)}
            with direct(exe, db, flags=flags[version]) as url:
                call(url, "/commands", auth, planned("create_inbox_task", task_id=fresh(), title="old"))
        command = cmd(exe, state, vacant_port())
        generation = rows(db, "SELECT generation FROM server_meta")
        previous = rows(db, "SELECT id,title FROM tasks")
        with server(command) as url:
            snapshot, = state.glob(f"before-upgrade-v{version}-*.sqlite")
            assert rows(snapshot, "PRAGMA user_version") == [(version,)]
            assert rows(snapshot, "SELECT id,title FROM tasks") == previous
            assert rows(db, "PRAGMA user_version") == [(5,)]
            assert rows(db, "SELECT generation FROM server_meta") == generation
            assert rows(db, "SELECT id,title FROM tasks") == previous
            assert call(url, "/meta", token(exe, db, "replica"))["capabilities"] == CAPS
        with server(command):
            assert len(list(state.glob("before-upgrade-*.sqlite"))) == 1
    print("PASS schema 1/2/3/4/5-plan -> full 5, pre-upgrade snapshots, restart, IDs and generation")


def run(exe, driver, base):
    ca, wrong, cert, key = ephemeral_pki(base)
    state, restored = base / "primary", base / "restored"
    db, image = state / DB, base / "live-backup.sqlite"
    a, b, c = (base / name for name in ("a", "b", "c"))
    command, recovery = (cmd(exe, p, vacant_port()) for p in (state, restored))

    def step(action, path, *args, fail=False):
        result = subprocess.run([driver, action, path, *args], text=True, capture_output=True, timeout=20)
        assert bool(result.returncode) == fail, (action, result.stderr)
        if fail:
            return result.stderr
        return json.loads(result.stdout) if result.stdout else None

    def card(path):
        return [rows(path, "SELECT * FROM " + name + " ORDER BY id")
                for name in ("tasks", "time_blocks", "checklist_items")]

    with server(command) as url, https_front(url, cert, key) as (origin, requests):
        assert not list(state.glob("before-upgrade-*"))
        op(command, "phone-token", "../bad", success=False)
        first = credential(command, state, "alpha")
        second = credential(command, state, "beta")
        op(command, "phone-token", "alpha", success=False)
        auth = first.read_text().strip()
        assert auth != second.read_text().strip()
        meta = call(url, "/meta", auth)
        assert meta["capabilities"] == CAPS and meta["scope"] == "replica"
        generation = meta["generation"]
        ids = step("seed-rich", a)
        step("init", b)
        step("cycle", a, origin, first, wrong, fail=True)
        assert not requests
        assert step("cycle", a, origin, first, ca)["sent"] == 1
        assert step("cycle", b, origin, second, ca)["received"] == 1
        assert card(a) == card(b)
        step("revise", a, ids["child"], "Редакция до копии")
        assert step("cycle", a, origin, first, ca)["sent"] == 1
        assert step("cycle", b, origin, second, ca)["received"] == 1
        saved = card(b)
        assert card(a) == saved and len(saved[1]) == 2 and len(saved[2]) == 3
        root_op, child_op, edit_op = [rows(db, "SELECT op_id FROM " + t)[0][0]
                                      for t in ("receipts", "hierarchy_changes", "subtask_updates")]
        for op_id in (child_op, edit_op):
            bad = planned("create_inbox_task", task_id=fresh(), title="must not exist")
            bad["op_id"] = op_id
            assert call(url, "/commands", auth, bad, expect=409)["code"] == "idempotency_mismatch"
        for op_id in (root_op, edit_op):
            contract(url, "/subtasks", auth, dict(op_id=op_id, parent_id=ids["root"],
                                                  task_id=fresh(), title="bad"), expect=409)
        assert rows(db, "SELECT count(*) FROM tasks") == [(2,)]
        op(command, "backup", image)
        assert image.stat().st_mode & 0o777 == 0o600
        assert not list(base.glob(image.name + "-*"))
        assert auth.encode() not in image.read_bytes()
        assert rows(image, "PRAGMA integrity_check") == [("ok",)]
        assert rows(image, "PRAGMA foreign_key_check") == []
        assert rows(image, "SELECT op_id FROM subtask_updates") == [(edit_op,)]
        op(command, "revoke-token", second.read_text().split(".")[1])
        call(url, "/meta", second.read_text().strip(), expect=401)
        call(url, "/meta", auth)
        step("revise", a, ids["child"], "Локальный черновик после копии")
        offline = card(a), rows(a, "SELECT * FROM subtask_edits")
    print("PASS issued private tokens, two HTTPS peers, offline edit, cross-journal 409, online backup, revoke")

    stray = base / "stray.sqlite"
    stray.touch(mode=0o600)
    stray.write_bytes(image.read_bytes())
    (base / "stray.sqlite-wal").touch(mode=0o600)
    op(recovery, "restore", stray, success=False)
    assert not (restored / DB).exists()
    (base / "new-copy.sqlite-shm").touch(mode=0o600)
    op(command, "backup", base / "new-copy.sqlite", success=False)
    assert not (base / "new-copy.sqlite").exists()
    op(recovery, "restore", image)
    with server(recovery) as url, https_front(url, cert, key) as (origin, requests):
        new = credential(recovery, restored, "new")
        new_auth = new.read_text().strip()
        call(url, "/meta", auth, expect=401)
        assert call(url, "/meta", new_auth)["generation"] != generation
        call(url, "/changes?cursor=" + generation + ":1", new_auth, expect=410)
        contract(url, "/subtasks?cursor=h1:" + generation + ":1", new_auth, expect=410)
        contract(url, "/subtasks/updates/" + generation, new_auth, cap=",".join(CAPS), expect=410)
        step("cycle", a, origin, new, ca, fail=True)
        assert "POST" not in requests
        assert (card(a), rows(a, "SELECT * FROM subtask_edits")) == offline
        step("init", c)
        assert step("cycle", c, origin, new, ca)["received"] == 2
        assert card(c) == saved
        assert step("cycle", c, origin, new, ca)["received"] == 0
        assert rows(restored / DB, "SELECT op_id FROM subtask_updates") == [(edit_op,)]
        op(recovery, "restore", image, success=False)
    print("PASS fresh token and generation; 3 expired streams, queued edit retained, clean replica recovered")


if __name__ == "__main__":
    binary, client = (Path(arg).resolve(strict=True) for arg in sys.argv[1:])
    with TemporaryDirectory(prefix="dayvector-recovery-") as folder:
        upgrades(binary, Path(folder))
        run(binary, client, Path(folder))
