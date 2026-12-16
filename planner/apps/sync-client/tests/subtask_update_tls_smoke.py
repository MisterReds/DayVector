"""Real opt-in serve, v14 sender upgrade, previous client and a second SQLite store."""
import json
import sqlite3
import ssl
import urllib.request
import urllib.error
import uuid
import subprocess
import sys
from pathlib import Path
from tempfile import TemporaryDirectory
from urllib.parse import urlsplit

from full_subtask_receive_tls_smoke import token, server, ephemeral_pki, https_front

UPDATE = ("--enable-subtask-update",)


def run(driver, backend, old, tmp):
    a, b, legacy, db = [tmp / n for n in ("sender", "peer", "legacy", "server")]
    ca, _, cert, key = ephemeral_pki(tmp)
    auth = {}
    basic=tmp/"basic-v14"
    for path in (a, b, legacy,basic):
        f = tmp / (path.name + ".token")
        f.touch(mode=0o600)
        f.write_text(token(backend, db, "replica"))
        auth[path] = f

    def step(command, path, *args, binary=driver, fail=False):
        result = subprocess.run([binary, command, path, *args], capture_output=True,
                                text=True, timeout=20)
        assert bool(result.returncode) == fail, (command, result.stderr)
        if fail:
            return result.stderr
        return json.loads(result.stdout) if result.stdout else None

    def cycle(path, **kwargs):
        return step("cycle", path, origin, auth[path], ca, **kwargs)

    def rows(path, table):
        with sqlite3.connect(path) as c:
            assert c.execute("PRAGMA integrity_check").fetchall() == [("ok",)]
            return c.execute("SELECT * FROM " + table + " ORDER BY rowid").fetchall()

    def card(path):
        task, = [r for r in rows(path, "tasks") if r[0] == child]
        assert task[-1] == ids["root"]
        return task, sorted(rows(path, "time_blocks")), sorted(rows(path, "checklist_items"))

    ids = step("seed-rich", a, binary=old)
    child = ids["child"]
    step("init", b)
    step("init", legacy, binary=old)
    with server(backend, db, flags=("--enable-subtask-plan",)) as live, https_front(live, cert, key) as (origin, calls):
        port = urlsplit(origin).port
        assert cycle(a, binary=old)["sent"] == 1
        assert cycle(b)["received"] == 1
        assert cycle(legacy, binary=old)["received"] == 1
        step("init",basic,binary=old)
        step("legacy",basic,origin,auth[basic],ca,binary=old)
        assert step("receive",basic,origin,auth[basic],ca,binary=old)["count"]==1
        step("edit",basic,child,ids["root"],binary=old)
        unverified=card(basic)
        assert step("choice",basic,child,"show")["resave"]
        assert not rows(basic,"subtask_edits") and card(basic)==unverified
        baseline = card(a)
        # Clone synthetic v14 data before upgrading, then use only the old editor.
        old_edit=tmp/"v14-unsent"
        with sqlite3.connect(a) as src, sqlite3.connect(old_edit) as dst:
            src.backup(dst)
        step("edit",old_edit,child,ids["root"],binary=old)
        old_card=card(old_edit)
        assert old_card!=baseline
        assert step("choice",old_edit,child,"show")["resave"]
        assert card(old_edit)==old_card and not rows(old_edit,"subtask_edits")
        assert rows(old_edit,"subtask_create_dispatch")==rows(a,"subtask_create_dispatch")
        auth[old_edit]=auth[a]
        calls.clear()
        assert cycle(old_edit)["pending"]==0 and "POST" not in calls
        assert step("choice",old_edit,child,"show")["resave"]
        step("resave",old_edit,child)
        assert not step("choice",old_edit,child,"show")["resave"]
        assert cycle(old_edit)["pending"]==1 and "POST" not in calls
        assert card(old_edit)==old_card and rows(old_edit,"subtask_edits")[0][4]==1
        print("PASS v14 post-ACK edit preserved, no inferred writes, explicit resave queues once")
        assert card(b) == card(legacy) == baseline
        create = rows(a, "subtask_create_dispatch")
        assert create[0][-1]
        with sqlite3.connect(a) as c:
            assert c.execute("PRAGMA user_version").fetchone() == (14,)
        step("revise", a, child, "ChildEditedAgain")
        pending = rows(a, "subtask_edits")
        assert len(pending) == 1 and pending[0][-2:] == (None, 0)
        changed = card(a)
        assert changed[0][1:5] == ("ChildEditedAgain", 1, "https://example.org/changed", 1900000000)
        assert len(changed[2]) == 3 and len(changed[1]) == 2
        calls.clear()
        assert cycle(a)["pending"] == 1 and "POST" not in calls
        assert rows(a, "subtask_edits") == pending and rows(a, "subtask_create_dispatch") == create
        print("PASS v14 receipt retained, old plan server gets no update and sender reports pending")

    sent = []
    with sqlite3.connect(a) as c:
        generation, = c.execute("SELECT generation FROM replica").fetchone()
    read_token = token(backend, db, "read")
    full = "subtask-create-read-v1,subtask-plan-v1,subtask-update-v1"

    def rejected(command, status, history=generation, capability=full, bearer=None):
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}),
            urllib.request.HTTPSHandler(context=ssl.create_default_context(cafile=ca)))
        req = urllib.request.Request(origin + "/v1/subtasks/updates/" + history,
            data=json.dumps(command).encode(), headers={
                "Authorization":"Bearer " + (bearer or auth[a].read_text()),
                "Content-Type":"application/json", "DayVector-Capabilities":capability})
        try:
            with opener.open(req, timeout=10):
                raise AssertionError("unexpected write")
        except urllib.error.HTTPError as err:
            assert err.code == status, (status, err.code)
            err.close()

    def intercept(path, body, status):
        if path.startswith("/v1/subtasks/updates/") and body is not None:
            sent.append((body, status))
            return status == 200 and sum(s == 200 for _, s in sent) == 1
        return False

    def front():
        return https_front(live, cert, key, bind_port=port, on_reply=intercept)

    with server(backend, db, flags=UPDATE) as live, front() as (origin, calls):
        cmd = json.loads(pending[0][5])
        rejected(cmd, 403, bearer=read_token)
        rejected(cmd, 404, capability="subtask-create-read-v1,subtask-plan-v1")
        rejected(cmd, 410, history=str(uuid.uuid4()))
        rejected(dict(cmd, parent_id=str(uuid.uuid4())), 404)
        rejected(dict(cmd, task_id=ids["root"], parent_id=child), 404)
        rejected(dict(cmd, plan=dict(cmd["plan"], deadline={"kind":"date","date":"2025-02-29"})), 422)
        assert rows(db, "subtask_updates") == []
        sent.clear()
        print("PASS read scope, absent capability, wrong generation or parent, root and bad date rejected")
        with sqlite3.connect(db) as c:
            c.execute("CREATE TRIGGER abort_edit BEFORE INSERT ON subtask_updates BEGIN SELECT RAISE(ABORT,'late'); END")
        before = [rows(db, t) for t in ("tasks","blocks","checklist","hierarchy_changes","subtask_create_receipts")]
        cycle(a, fail=True)
        assert sent == [(pending[0][5], 503)]
        assert before == [rows(db, t) for t in ("tasks","blocks","checklist","hierarchy_changes","subtask_create_receipts")]
        assert rows(db, "subtask_updates") == [] and rows(a, "subtask_edits") == pending
        with sqlite3.connect(db) as c:
            c.execute("DROP TRIGGER abort_edit")
        cycle(a, fail=True)
        committed = rows(db, "subtask_updates")
        assert len(committed) == 1 and committed[0][1] == pending[0][1]
        assert card(a) == changed and rows(a, "subtask_edits") == pending
        assert cycle(legacy, binary=old)["received"] == 0 and card(legacy) == baseline
        with sqlite3.connect(b) as c:
            c.execute("CREATE TRIGGER abort_cursor BEFORE INSERT ON subtask_update_receive BEGIN SELECT RAISE(ABORT,'late'); END")
        cycle(b, fail=True)
        assert card(b) == baseline and not rows(b, "subtask_update_receive")
        with sqlite3.connect(b) as c:
            c.execute("DROP TRIGGER abort_cursor")
        assert cycle(b)["received"] == 1 and card(b) == changed
        assert cycle(b)["received"] == 0
        print("PASS late SQL rollback, lost HTTPS reply, receiver has full plan, v14 reads only creates")

    with server(backend, db, flags=UPDATE) as live, front() as (origin, calls):
        assert cycle(a)["sent"] == 1
        assert sent[1:] == [(pending[0][5], 200)] * 2
        rejected(dict(cmd, title="Different payload"), 409)
        assert rows(db, "subtask_updates") == committed
        assert rows(a, "subtask_edits")[0][-2] and rows(a, "subtask_create_dispatch") == create
        assert cycle(a)["pending"] == 0 and card(a) == changed
        print("PASS restart, byte-identical replay, one update receipt, original create receipt unchanged")
        step("revise", a, child, "Keep this offline")
        local, queued = card(a), rows(a, "subtask_edits")[-1]
        step("edit", b, child, ids["root"])
        assert cycle(b)["sent"] == 1
        assert card(b)[0][4] is None and not card(b)[2]
        cursor = rows(a, "subtask_update_receive")
        conflict = cycle(a)
        assert conflict["pending"] == 1 and sent[-1] == (queued[5], 409)
        assert rows(a, "subtask_edits")[-1] == (*queued[:-1], 1)
        assert card(a) == local and rows(a, "subtask_update_receive") != cursor
        calls.clear()
        assert cycle(a)["pending"] == 1 and "POST" not in calls and card(a) == local
        assert len(rows(db, "subtask_updates")) == 2
        assert rows(db, "subtask_create_receipts") == before[-1]
        print("PASS peer update, explicit 409, preserved offline text and staged server version, no blind retry")
        assert cycle(legacy)["received"] == 2 and card(legacy) == card(b)
        print("PASS upgraded late reader catches both edits and explicit removal of deadline and checklist")

        calls.clear()
        assert cycle(basic)["sent"]==0 and "POST" not in calls
        assert card(basic)==unverified and step("choice",basic,child,"show")["server"]["version"]==3
        print("PASS basic v14 without full checkpoint keeps original fields until explicit choice")
        view=step("choice",a,child,"show")
        assert view["local"]["title"]=="Keep this offline" and view["server"]["version"]==3
        assert step("choice",a,child,"show")==view
        # Another child must still sync in both directions during review.
        other=step("seed",b)
        assert cycle(b)["sent"]==1 and cycle(a)["received"]==1
        step("revise",b,other["child"],"Unrelated")
        assert cycle(b)["sent"]==1 and cycle(a)["received"]==1
        assert any(r[1]=="Unrelated" for r in rows(a,"tasks"))
        step("revise",a,other["child"],"Independent return")
        assert cycle(a)["sent"]==1 and cycle(b)["received"]==1
        assert step("choice",a,child,"show")==view
        print("PASS unrelated child sent and received during durable review")
        with sqlite3.connect(a) as c:
            c.execute("CREATE TRIGGER fail_choice BEFORE DELETE ON subtask_reviews BEGIN SELECT RAISE(ABORT,'late'); END")
        step("choice",a,child,"mine",fail=True)
        assert step("choice",a,child,"show")==view and not rows(a,"subtask_decisions")
        with sqlite3.connect(a) as c:
            c.execute("DROP TRIGGER fail_choice")
        step("choice",a,child,"mine")
        assert rows(a,"subtask_superseded")[0][-1]==queued[5]
        assert rows(a,"subtask_edits")[-1][4]==3 and rows(a,"subtask_edits")[-1][1]!=queued[1]
        assert cycle(a)["sent"]==1 and cycle(b)["received"]==1
        assert card(a)==card(b) and card(b)[0][1]=="Keep this offline"
        print("PASS decision rollback, keep mine against v3 with fresh UUID, restored checklist")
        step("revise",a,child,"Pending")
        step("revise",a,child,"Latest offline")
        step("revise",b,child,"Concurrent")
        assert cycle(b)["sent"]==1 and cycle(a)["pending"]==2
        step("choice",a,child,"mine")
        step("revise",b,child,"Concurrent again")
        assert cycle(b)["sent"]==1 and cycle(a)["pending"]==1
        view=step("choice",a,child,"show")
        assert view["local"]["title"]=="Latest offline" and view["server"]["title"]=="Concurrent again"
        step("choice",a,child,"server")
        calls.clear()
        assert cycle(a)["pending"]==0 and "POST" not in calls
        assert card(a)==card(b) and not rows(a,"subtask_reviews")
        assert len(rows(a,"subtask_superseded"))==4
        assert rows(a,"subtask_create_dispatch")==create
        print("PASS chained edits, second 409, take server after restart, original receipt and archived edits")


if __name__ == "__main__":
    with TemporaryDirectory() as tmp:
        run(*(Path(p).resolve() for p in sys.argv[1:]), Path(tmp))
