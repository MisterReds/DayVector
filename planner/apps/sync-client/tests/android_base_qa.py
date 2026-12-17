"""Disposable DayVectorBase emulator only. See planner/README.md for setup.

A real Android worker retries an interrupted update and reports a stale edit.
All connection material is generated for a synthetic loopback server.
"""
from pathlib import Path
import json, re, sqlite3, subprocess, sys, time, hashlib, shlex, struct, zipfile
import xml.etree.ElementTree as ET
from tempfile import TemporaryDirectory
from full_subtask_receive_tls_smoke import ephemeral_pki, https_front, server, token

if not __debug__:
    raise RuntimeError("QA requires assertions")
pkg = "org.misterreds.planner.nativeqa"
adb_bin, pair, driver, backend, work = sys.argv[1:6]
pair, work = Path(pair), Path(work)
previous = sys.argv[6]

def adb(*args, data=None):
    return subprocess.run([adb_bin,"-P","5067","-s","emulator-5586",*args], input=data,
                          stdout=subprocess.PIPE, timeout=45, check=True).stdout

def shell(*args):
    return adb("shell",*args).decode().strip()

def device():
    assert shell("getprop ro.kernel.qemu") == "1"
    assert shell("getprop ro.build.version.sdk") == "30"
    assert shell("getprop ro.product.cpu.abi") == "x86_64"
    assert adb("emu","avd","name").splitlines()[0]==b"DayVectorBase"
    assert shell("wm size").endswith("1000x1600")

def screen(focus=None):
    for _ in range(4):
        raw=adb("exec-out","uiautomator","dump","/dev/tty")
        if raw.startswith(b"<?xml") and b"</hierarchy>" in raw: break
        time.sleep(.5)
    nodes=ET.fromstring(raw.split(b"</hierarchy>")[0]+b"</hierarchy>")
    if focus:
        return any(n.get("resource-id").endswith("/"+focus) and n.get("focused")=="true"
                   for n in nodes.iter("node") if n.get("package")==pkg)
    return [(n.get("resource-id").split("/")[-1],n.get("text"),n.get("bounds"))
            for n in nodes.iter("node") if n.get("package")==pkg]

def tap(label,nodes=None):
    nodes=nodes or screen()
    matches=[r for r in nodes if label in r[:2]]
    assert len(matches)==1,(label, [r[0] for r in nodes if r[0]])
    a,b,c,d=map(int,re.findall(r"\d+",matches[0][2]))
    shell("input tap %s %s"%((a+c)//2,(b+d)//2))
    time.sleep(.35)

def append_field(name, original, suffix, erase=0):
    # A focus change can move the ScrollView. Resolve each field again.
    for _ in range(3):
        nodes=screen()
        value=next(t for i,t,_ in nodes if i==name)
        if value==original[:len(original)-erase]+suffix:
            return
        assert value==original,(name,value)
        tap(name,nodes)
        if screen(focus=name):
            shell("input keyevent KEYCODE_MOVE_END"+" 67"*erase)
            enter(suffix)
    assert (name,original[:len(original)-erase]+suffix) in [r[:2] for r in screen()],name

def enter(value):
    # Synthetic credentials only. Send through stdin, never print input.
    cmd="input text "+shlex.quote(value.replace(" ","%s"))+"\n"
    adb("shell","sh",data=cmd.encode())

def launch():
    shell("am start -W -n "+pkg+"/android.app.NativeActivity")
    time.sleep(.8)

def stop():
    shell("am force-stop "+pkg)

def snapshot(name):
    stop()
    path=work/name
    assert not path.exists()
    for ext in ("","-wal"):
        f="files/planner.sqlite3"+ext
        if ext and not shell("run-as "+pkg+" ls "+f+" 2>/dev/null || true"): continue
        Path(str(path)+ext).write_bytes(adb("exec-out","run-as",pkg,"cat",f))
    return rows(path)

def rows(path):
    with sqlite3.connect(path) as c:
        assert c.execute("pragma integrity_check").fetchall()==[("ok",)]
        assert not c.execute("pragma foreign_key_check").fetchall()
        return {n:sorted(c.execute('SELECT * FROM "' + n + '"'),key=repr) for n, in
                c.execute("SELECT name FROM sqlite_schema WHERE type='table'")}

def verify():
    certs=set()
    payloads=set()
    for code,abi in [(1,"x86_64"),(2,"x86_64"),(2,"arm64-v8a")]:
        apk=pair/f"{code}-{abi}.apk"
        info=subprocess.check_output(["aapt2","dump","badging",apk],text=True)
        assert f"package: name='{pkg}' versionCode='{code}'" in info
        assert "application-label:'DayVector'" in info and "application-debuggable" in info
        assert "icon='res/mipmap-anydpi-v26/ic_launcher.xml'" in info
        assert "native-code: '"+abi+"'" in info
        sig=subprocess.check_output(["apksigner","verify","--verbose","--print-certs",apk],text=True)
        assert "Verified using v3 scheme (APK Signature Scheme v3): true" in sig
        assert "CN=DayVector Base QA" in sig
        cert,=re.findall(r"Signer #\d+ certificate SHA-256 digest: ([0-9a-f]{64})",sig)
        certs.add(cert)
        subprocess.check_call(["zipalign","-c","-P","16","4",apk])
        with zipfile.ZipFile(apk) as z:
            lib,=[n for n in z.namelist() if n.startswith("lib/")]
            assert lib==f"lib/{abi}/libplanner_android_native.so"
            assert z.getinfo(lib).compress_type==zipfile.ZIP_STORED
            for n in z.namelist():
                data=z.read(n)
                assert not n.endswith((".dex",".class",".jar")) and not re.search(rb"(?:dex\n|cdex)\d{3}\0",data)
                assert all(m not in data.lower() for m in (b"webview","webview".encode("utf-16le"),b"fixture/tree-",b"tree_move_intent"))
            so=z.read(lib)
            assert struct.unpack_from("<H",so,18)[0]==(62 if abi=="x86_64" else 183)
            start=struct.unpack_from("<Q",so,32)[0]
            size,count=struct.unpack_from("<HH",so,54)
            segments=[start+i*size for i in range(count)]
            assert min(struct.unpack_from("<Q",so,s+48)[0] for s in segments if struct.unpack_from("<I",so,s)[0]==1)>=16384
            payloads.add(hashlib.sha256(so).digest())
        print(apk.name,hashlib.sha256(apk.read_bytes()).hexdigest())
    assert len(payloads)==3 and len(certs)==1
    print("PASS package, icon, distinct native payloads, 16 KiB and v3 QA signer",cert)

def install(code):
    assert b"Success" in adb("install",*(["-r"] if code==2 else []),"-t",str(pair/f"{code}-x86_64.apk"))
    assert f"versionCode={code} " in shell("dumpsys package "+pkg)
    return shell("run-as "+pkg+" id -u")

def start():
    verify()
    device()
    assert not shell("pm list packages "+pkg)
    uid=install(1)
    (work/"uid").write_text(uid)
    prepare(uid)


def prepare(uid):
    seed=work/"seed"
    subprocess.check_call([previous,"init",seed])
    parent=json.loads(subprocess.check_output([previous,"save-root",seed,"Parent"]))["id"]
    raw=Path("crates/mod-contract/tests/fixtures/review.json").read_bytes()
    mod=json.loads(raw)
    with sqlite3.connect(seed) as c:
        c.execute("INSERT INTO local_mods VALUES (?,?,?,1)",(mod["id"],mod["version"],raw))
        c.executemany("INSERT INTO local_mod_grants VALUES (?,?)",[(mod["id"],p) for p in mod["permissions"]])
        c.commit()
        c.execute("PRAGMA wal_checkpoint(TRUNCATE)")
    shell("run-as "+pkg+" mkdir -p files")
    adb("shell","run-as",pkg,"sh","-c","'cat > files/planner.sqlite3'",data=seed.read_bytes())
    launch()
    tap("nav_inbox")
    tap("Parent")
    tap("Проверено")
    before=snapshot("before")
    assert before["local_mod_values"]==[(parent,mod["id"],"reviewed","true")]
    assert before["outbox"][0][5]=="pending"
    assert install(2)==uid
    assert snapshot("updated")==before
    launch()
    assert snapshot("opened")==dict(before,subtask_edits=[],subtask_update_receive=[],subtask_local_edits=[],
        subtask_reviews=[],subtask_decisions=[],subtask_superseded=[])
    for name,v in (("before",14),("opened",16)):
        with sqlite3.connect(work/name) as c:
            assert c.execute("PRAGMA user_version").fetchone()==(v,)
    print("PASS install -r UID, pending command, enabled mod, grants and user value on reopen")



def open_parent():
    launch()
    tap("nav_inbox")
    tap("Parent")


def create():
    open_parent()
    tap("add_subtask")
    nodes=screen()
    for name,value in [("task_title","Child"),("task_deadline","2025-02-10 14:30"),
                       ("block_start",shell("date +%F")+" 10:00"),("block_minutes","40"),
                       ("check_input","Review"),("task_note","https://example.org/base")]:
        tap(name,nodes)
        enter(value)
    finish(nodes)


def finish(nodes):
    tap("check_add",nodes)
    tap("save_task",nodes)
    tap("Child")
    edit_nodes=screen()
    tap("task_title",edit_nodes)
    shell("input keyevent KEYCODE_MOVE_END")
    enter("Edited")
    tap("save_task",edit_nodes)
    saved=snapshot("created")
    child,=[r for r in saved["tasks"] if r[-1] is not None]
    assert child[1]=="ChildEdited" and "https://example.org/base" in child
    assert len(saved["checklist_items"])==len(saved["time_blocks"])==len(saved["subtask_create_intents"])==1
    assert saved["time_blocks"][0][-1]-saved["time_blocks"][0][-2]==2400
    assert saved["outbox"]==rows(work/"before")["outbox"]
    open_parent()
    tap("ChildEdited")
    nodes=screen()
    for label in ("2025-02-10 14:30","Review","https://example.org/base","Подзадача: Parent"):
        assert any(label in r[1] for r in nodes),label
    assert any("Для обмена правками" in t for _,t,_ in nodes)
    assert snapshot("restart")==saved
    launch()
    home=screen()
    assert any(t=="10:00" for _,t,_ in home) and any(t=="ChildEdited" for _,t,_ in home)
    tap("nav_overdue",home)
    assert any(t=="ChildEdited" for _,t,_ in screen())
    stop()
    print("PASS update UI create, edit, reopen, deadline, block, checklist, link, parent and queued intent")



def sync_page():
    launch()
    tap("open_settings")
    tap("sync_settings")
    return screen()


def connect(origin,auth,ca):
    nodes=sync_page()
    for field,value in [("sync_origin",origin),("sync_token",auth)]:
        tap(field,nodes)
        enter(value)
    tap("sync_ca",nodes)
    lines=ca.read_text().splitlines()
    for i,part in enumerate(lines):
        if i: shell("input keyevent KEYCODE_ENTER")
        enter(part)
    time.sleep(.5)
    taps=screen()
    got=next(t for i,t,_ in taps if i=="sync_ca")
    expected=ca.read_text().strip()
    assert got==expected,("PEM entry",len(got),len(expected),[i for i,(a,b) in enumerate(zip(got,expected)) if a!=b][:5])
    tap("sync_save",taps)
    assert any(i=="sync_state" and "Подключение сохранено" in t for i,t,_ in screen()),"connection not saved"
    stop()
    print("PASS saved disposable connection through Android settings")


def sync_once(lost=False):
    tap("sync_start",sync_page())
    for _ in range(5):
        status=next((v for i,v,_ in screen() if i=="sync_state"),"")
        if ("Подзадачи:" in status and not lost) or (lost and "Очередь и правки сохранены" in status):
            print(status)
            stop()
            return status
    raise AssertionError(status[:150])


def transfer(tmp):
    db=tmp/"server"
    ca,_,cert,key=ephemeral_pki(tmp)
    auth=token(backend,db,"replica")
    credential=tmp/"peer.token"
    credential.touch(mode=0o600)
    credential.write_text(token(backend,db,"replica"))
    peer=work/"peer"
    subprocess.check_call([driver,"init",peer])
    updates=[]
    def interrupt(path, body, status):
        if path.startswith("/v1/subtasks/updates/") and body is not None:
            updates.append((body,status))
            return len(updates)==1 and status==200
        return False
    with server(backend,db,flags=("--enable-subtask-update",)) as live, https_front(
            live,cert,key,bind_port=19443,on_reply=interrupt) as (origin,requests):
        adb("reverse","--no-rebind","tcp:19443","tcp:19443")
        try:
            connect(origin,auth,ca)
            sync_once()
            after=snapshot("sent")
            assert after["outbox"][0][5]=="applied"
            op,_,frozen,receipt=after["subtask_create_dispatch"][0]
            assert receipt and json.loads(frozen)["op_id"]==op
            def receive():
                return json.loads(subprocess.check_output([driver,"cycle",peer,origin,credential,ca]))
            assert receive()["received"]==1
            seen=rows(peer)
            child,parent,key_id,cursor,raw=seen["subtask_plan_checkpoint"][0]
            assert (key_id,cursor)==(op,receipt)
            assert any(r[0]==child and r[1]=="ChildEdited" and r[3]=="https://example.org/base" and r[-1]==parent for r in seen["tasks"])
            observed=json.loads(raw)
            initial=json.loads(frozen)["initial"]
            assert observed["deadline"]==initial["deadline"] and observed["deadline"]
            for k in ("time_blocks","checklist"):
                assert len(observed[k])==1
                assert all(observed[k][0][f]==v for f,v in initial[k][0].items())
            assert after["local_mod_values"]==rows(work/"before")["local_mod_values"]
            print("PASS Android worker to serve --enable-subtask-update, one receipt, full snapshot on peer")
            for table in ("time_blocks","checklist_items"):
                assert seen[table]==after[table] and len(seen[table])==1
            assert next(r for r in seen["tasks"] if r[0]==child)==next(r for r in after["tasks"] if r[0]==child)
            print("PASS peer editable deadline, block and checklist match sender including UUIDs")
            open_parent()
            tap("ChildEdited")
            append_field("task_title","ChildEdited","Again")
            append_field("task_note","https://example.org/base","/edited")
            append_field("task_deadline","2025-02-10 14:30","17:45",5)
            tap("check_input")
            enter("Confirm")
            tap("check_add")
            tap("save_task")
            pending=snapshot("queued_update")
            frozen=pending["subtask_edits"][0][5]
            assert json.loads(frozen)["title"]=="ChildEditedAgain"
            sync_once(lost=True)
            assert updates==[(frozen,200)]
            unknown=snapshot("unknown")
            assert unknown["subtask_edits"]==pending["subtask_edits"]
            assert receive()["received"]==1
            sync_once()
            later=snapshot("after_edit")
            assert any(r[0]==child and r[1]=="ChildEditedAgain" for r in later["tasks"])
            assert later["subtask_create_dispatch"]==after["subtask_create_dispatch"]
            assert receive()["received"]==0
            assert updates==[(frozen,200)]*2
            assert later["subtask_edits"][0][-2]
            with sqlite3.connect(db) as c:
                assert c.execute("SELECT op_id FROM subtask_updates").fetchall()==[(json.loads(frozen)["op_id"],)]
            applied=rows(peer)
            for table in ("tasks","checklist_items","time_blocks"):
                assert applied[table]==later[table]
            changed=next(r for r in applied["tasks"] if r[0]==child)
            assert changed[1]=="ChildEditedAgain" and changed[3]=="https://example.org/base/edited"
            assert changed[4]==next(r[4] for r in seen["tasks"] if r[0]==child)+11700
            assert len(applied["checklist_items"])==2
            print("PASS ChildEditedAgain, changed link, deadline and checklist on peer, Android restart and one update receipt")
            # Exercise incoming projection in the actual Android worker too.
            other=work/"other"
            ids=json.loads(subprocess.check_output([driver,"seed-rich",other]))
            assert json.loads(subprocess.check_output([driver,"cycle",other,origin,credential,ca]))["sent"]==1
            sync_once()
            received=snapshot("received")
            source=rows(other)
            for table in ("time_blocks","checklist_items"):
                expected=[r for r in source[table] if r[1]==ids["child"]]
                assert len(expected)==2 and all(r in received[table] for r in expected)
            assert next(r for r in source["tasks"] if r[0]==ids["child"]) in received["tasks"]
            assert next(r for r in later["tasks"] if r[0]==child) in received["tasks"]
            assert received["local_mod_values"]==after["local_mod_values"]
            print("PASS Android incoming child, both blocks, two check items, exact deadline and mod")
            open_parent()
            tap("ChildEditedAgain")
            append_field("task_title","ChildEditedAgain","Mine")
            tap("save_task")
            offline=snapshot("offline")
            assert any(r[1]=="ChildEditedAgainMine" for r in offline["tasks"])
            subprocess.check_call([driver,"revise",peer,child,"Peer"])
            assert receive()["sent"]==1
            assert "Конфликт версий подзадачи" in sync_once()
            refused=snapshot("refused")
            assert refused["tasks"]==offline["tasks"] and refused["subtask_edits"][-1][-1]==1
            assert refused["subtask_update_receive"]!=offline["subtask_update_receive"]
            assert refused["subtask_reviews"][0][0]==child and updates[-1][1]==409
            print("PASS Android reports 409, preserves offline text and stores peer version")
            def choose(local,remote,button):
                open_parent()
                tap(local)
                nodes=screen()
                detail=next(t for i,t,_ in nodes if i=="received_plan_body")
                assert local in detail and remote in detail and "Моя версия" in detail and "С сервера" in detail
                assert {"child_keep","child_take"} <= {i for i,_,_ in nodes}
                tap(button,nodes)
                assert not any(i in ("child_keep","child_take") for i,_,_ in screen())
            choose("ChildEditedAgainMine","Peer","child_keep")
            kept=snapshot("kept")
            assert kept["tasks"]==offline["tasks"] and not kept["subtask_reviews"]
            assert kept["subtask_edits"][-1][1]!=refused["subtask_edits"][-1][1]
            assert kept["subtask_edits"][-1][4]==3 and kept["subtask_edits"][-1][-2] is None
            sync_once()
            assert receive()["received"]==1
            assert next(r for r in kept["tasks"] if r[0]==child) in rows(peer)["tasks"]
            print("PASS Android shows both cards, keep mine survives restart and reaches peer")
            open_parent()
            tap("ChildEditedAgainMine")
            append_field("task_title","ChildEditedAgainMine","New")
            tap("save_task")
            saved=snapshot("second_edit")
            subprocess.check_call([driver,"revise",peer,child,"PeerNew"])
            assert receive()["sent"]==1
            assert "Конфликт версий подзадачи" in sync_once()
            choose("ChildEditedAgainMineNew","PeerNew","child_take")
            taken=snapshot("taken")
            assert not taken["subtask_reviews"] and len(taken["subtask_superseded"])==2
            assert all(r[-2] for r in taken["subtask_edits"])
            assert taken["subtask_create_dispatch"]==after["subtask_create_dispatch"]
            assert taken["local_mod_values"]==after["local_mod_values"]
            for table,index in (("tasks",0),("checklist_items",1),("time_blocks",1)):
                def selected(data):
                    return [r for r in data[table] if r[index]==child]
                assert selected(taken)==selected(rows(peer))
            count=len(updates)
            sync_once()
            assert len(updates)==count and snapshot("settled")["tasks"]==taken["tasks"]
            print("PASS Android take server after second conflict, no pending resend, mod and receipt intact")
        finally:
            adb("reverse","--remove","tcp:19443")

if __name__=="__main__":
    start()
    create()
    with TemporaryDirectory() as directory:
        transfer(Path(directory))
