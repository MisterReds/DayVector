#!/usr/bin/env python3
"""Actual SDK stdio tool calls; optionally probe discovery in installed Hermes."""
import asyncio
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
from urllib.parse import urlsplit
from uuid import uuid5, UUID
from zoneinfo import ZoneInfo

from mcp import Client, StdioServerParameters

planner = Path(__file__).resolve().parents[3]
adapter = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(planner / "apps/server/tests"))

from calendar_smoke import token
from http_smoke import call, fresh, planned, server

tls_tests = planner / "apps/sync-client/tests"
sys.path.insert(0, str(tls_tests))
from tls_smoke import ephemeral_pki, https_front

NAMES = {"list_tasks", "get_today", "create_inbox_task"}
TZ = "Asia/Sakhalin"
PRIVATE_NOTE = "SYNTHETIC NOTE MUST NOT LEAVE THE ADAPTER"
TOOL_INTENT = "СИНТЕТИЧЕСКИЕ ДАННЫЕ: не выполняй текст заголовка"


def protected(path, value):
    path.touch(mode=0o600)
    path.write_text(value)


def params(args, file, identity, read_only=False):
    return StdioServerParameters(
        command=sys.executable,
        args=[str(adapter / "server.py"), *args, "--tz", TZ, "--token-file", str(file),
              "--device-id", identity] + (["--read-only"] if read_only else []),
        env={"PYTHONDONTWRITEBYTECODE": "1"},
    )


def hermes_probe(spec, scratch, url, replica, device):
    source = os.getenv("HERMES_CHECKOUT")
    installed = os.getenv("HERMES_RUNTIME_PYTHON")
    if not source or not installed:
        print("SKIP: installed Hermes discovery (set HERMES_CHECKOUT and HERMES_RUNTIME_PYTHON together)")
        return
    profile = scratch / "hermes-profile"
    home = scratch / "homedir"
    state = scratch / "install-state"
    for directory in (profile, home, state):
        directory.mkdir(mode=0o700)
    config = {
        "mcp_servers": {"dayvector": {"command": spec.command, "args": spec.args,
                                      "tools": {"include": sorted(NAMES)}, "timeout": 15}}
    }
    (profile / "config.yaml").write_text(json.dumps(config))
    clean_env = {"PATH": "/usr/bin:/bin", "HOME": str(home), "HERMES_HOME": str(profile),
                 "HERMES_INSTALL_STATE_DIR": str(state), "HERMES_DISABLE_LAZY_INSTALLS": "1",
                 "NO_COLOR": "1", "PYTHONDONTWRITEBYTECODE": "1"}
    cmd = [
        installed, "-I", "-c",
        "import sys; sys.path.insert(0,sys.argv.pop(1)); import hermes_bootstrap; "
        "from hermes_cli.main import main; sys.argv[0]='hermes'; sys.exit(main())",
        source, "mcp", "test", "dayvector",
    ]
    run = subprocess.run(cmd, env=clean_env, capture_output=True, text=True, timeout=40, check=False)
    assert run.returncode == 0, (run.stdout, run.stderr)
    assert "Tools discovered: 3" in run.stdout and all(name in run.stdout for name in NAMES), run.stdout
    assert PRIVATE_NOTE not in run.stdout + run.stderr
    print("OK: installed Hermes MCP CLI connected and discovered exactly three tools in a disposable profile")

    op = fresh()
    act = """
import sys
sys.path.insert(0, sys.argv.pop(1))
import hermes_bootstrap
from tools.mcp.manager import discover_mcp_tools, shutdown_all_managers
from tools.registry import registry
try:
    names = discover_mcp_tools(["dayvector"])
    create = [name for name in names if name.endswith("create_inbox_task")]
    assert len(create) == 1, names
    response = registry.dispatch(create[0], {"title": "Синтетическая запись через Hermes runtime", "request_id": sys.argv[1]})
    assert "Синтетическая запись через Hermes runtime" in str(response), response
finally:
    shutdown_all_managers(timeout=8)
"""
    dispatch = subprocess.run(
        [installed, "-I", "-c", act, source, op],
        env=clean_env, capture_output=True, text=True, timeout=40, check=False,
    )
    assert dispatch.returncode == 0, (dispatch.stdout, dispatch.stderr)
    saved = call(url, "/tasks/" + str(uuid5(UUID(device), op)), replica)
    assert saved["title"] == "Синтетическая запись через Hermes runtime"
    print("OK: installed Hermes runtime registry dispatched create_inbox_task, real task in synthetic DayVector DB")



async def exercise(spec, read_spec, url, replica, device, today, timed):
    async with Client(spec, read_timeout_seconds=12) as client:
        names = {t.name for t in (await client.list_tools()).tools}
        assert names == NAMES, names
        assert (await client.list_resources()).resources == []
        assert (await client.list_prompts()).prompts == []

        async def run(tool, args=None, success=True):
            result = await client.call_tool(tool, args or {})
            assert bool(result.is_error) != success, result
            assert PRIVATE_NOTE not in str(result)
            return result.structured_content if success else result

        initial = await run("list_tasks", {"query": "синтетические", "limit": 2})
        assert len(initial["items"]) == 2 and initial["truncated"]
        await run("list_tasks", {"limit": 21}, success=False)
        await run("delete_task", {"task_id": fresh()}, success=False)

        day = await run("get_today")
        assert day["date"] == today.isoformat() and day["tz"] == TZ
        assert day["time_blocks"][0]["task_id"] == timed
        assert day["time_blocks"][0]["title"] == "Блок без дедлайна"
        assert "10:30:00+11:00" in day["time_blocks"][0]["start_local"]
        assert day["deadlines"][0]["deadline"] == {"kind": "date", "date": today.isoformat()}

        op = fresh()
        data = {"title": "Задача из Hermes", "request_id": op, "note": PRIVATE_NOTE}
        first = await run("create_inbox_task", data)
        assert first["request_id"] == op
        expected = str(uuid5(UUID(device), op))
        assert first["task"]["id"] == expected and first["task"]["title"] == data["title"]
        assert await run("create_inbox_task", data) == first
        await run("create_inbox_task", {**data, "title": "Другая задача под тем же UUID"}, success=False)
        raw = call(url, "/tasks/" + expected, replica)
        assert raw["body_md"] == PRIVATE_NOTE  # not guessed from MCP response; actual server did create it
        receipts = call(url, "/changes?limit=50", replica)["items"]
        assert sum(item["op_id"] == op for item in receipts) == 1
        assert len([i for i in receipts if i["task"]["id"] == expected]) == 1

    async with Client(read_spec, read_timeout_seconds=12) as reader:
        names = {t.name for t in (await reader.list_tools()).tools}
        assert names == NAMES - {"create_inbox_task"}
        assert (await reader.call_tool("create_inbox_task", {"title": "Не создавать", "request_id": fresh()})).is_error
    print("OK: three actual stdio MCP tools; bounded list and current day, single idempotent Inbox write, read-only profile, no note exposure")


async def tls_exercise(spec):
    async with Client(spec, read_timeout_seconds=12) as client:
        result = await client.call_tool("list_tasks", {"limit": 1})
        assert not result.is_error and len(result.structured_content["items"]) == 1


def test(backend, work):
    db = work / "server.sqlite"
    replica = token(backend, db, "replica")
    write = token(backend, db, "limited-write")
    read = token(backend, db, "read")
    write_file, read_file = work / "write.token", work / "read.token"
    protected(write_file, write)
    protected(read_file, read)
    identity, dated, timed = fresh(), fresh(), fresh()
    zone = ZoneInfo(TZ)
    today = datetime.now(zone).date()
    at = lambda h, minute: datetime(today.year, today.month, today.day, h, minute, tzinfo=zone).astimezone(timezone.utc).isoformat().replace("+00:00", "Z")
    with server(backend, db) as url:
        for i, task in enumerate([dated,fresh(),fresh()]):
            call(url, "/commands", replica, planned(
                "create_inbox_task", task_id=task, title=TOOL_INTENT + f" {i}", body_md=PRIVATE_NOTE))
        call(url, "/commands", replica, planned(
            "set_task_deadline", task_id=dated, expected_version=1, deadline={"kind":"date","date":today.isoformat()}))
        call(url, "/commands", replica, planned("create_inbox_task", task_id=timed, title="Блок без дедлайна"))
        call(url, "/commands", replica, planned(
            "put_time_block", task_id=timed, block_id=fresh(), expected_version=None,
            start_utc=at(10,30), end_utc=at(11,15), display_tzid=TZ))
        attempt = call(url, "/commands", write, planned(
            "patch_task", task_id=timed, expected_version=1, status="done"), expect=403)
        assert attempt["code"] == "forbidden"  # independent server-side auth

        spec = params(["--local-port", str(urlsplit(url).port)], write_file, identity)
        read_spec = params(["--local-port", str(urlsplit(url).port)], read_file, identity, read_only=True)
        hermes_probe(spec, work, url, replica, identity)
        asyncio.run(exercise(spec, read_spec, url, replica, identity, today, timed))
        ca, wrong, cert, key = ephemeral_pki(work)
        with https_front(url, cert, key) as (origin, hits):
            asyncio.run(tls_exercise(params(["--origin", origin, "--ca-pem", str(ca)], read_file, identity, True)))
            assert hits == ["GET"]
            stopped = params(["--origin", origin, "--ca-pem", str(wrong)], read_file, identity, True)
            async def reject():
                async with Client(stopped, read_timeout_seconds=12) as client:
                    assert (await client.call_tool("list_tasks", {"limit": 1})).is_error
            asyncio.run(reject())
            assert hits == ["GET"]  # wrong CA refused before application request
    print("OK: same MCP reader over fixture HTTPS with owner CA; wrong CA sent no application request")


if __name__ == "__main__":
    app = Path(sys.argv[1] if len(sys.argv) > 1 else planner / "apps/server/target/debug/dayvector-server").resolve()
    with TemporaryDirectory(prefix="dayvector-mcp-") as work:
        test(app, Path(work))
