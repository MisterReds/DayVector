"""Actual CLI and generated Hermes settings; no personal data or accounts."""
import contextlib
import json
import os
from pathlib import Path
import selectors
import socket
import ssl
import subprocess
import sys
from tempfile import TemporaryDirectory
import time
import urllib.error
import urllib.request
import uuid

deploy = Path(__file__).resolve().parents[1]
planner = deploy.parent
sys.path[:0] = [str(planner / "apps/sync-client/tests"), str(planner / "apps/server/tests")]
from http_smoke import call
from tls_smoke import ephemeral_pki

title = "Синтетическая задача из Hermes"


def vacant_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def cmd(exe, state, port):
    return [sys.executable, "-B", str(deploy / "dayvector.py"), "--server-binary", str(exe),
            "--state", str(state), "--port", str(port)]


def op(command, *args, success=True):
    result = subprocess.run([*command, *map(str, args)], capture_output=True, text=True, timeout=60)
    assert (result.returncode == 0) == success, (args[0], result.stderr)
    assert "dv1." not in result.stdout + result.stderr
    return result.stdout


@contextlib.contextmanager
def server(command):
    child = subprocess.Popen([*command, "run"], text=True, stdout=subprocess.PIPE,
                             stderr=subprocess.PIPE)
    try:
        with selectors.DefaultSelector() as events:
            events.register(child.stdout, selectors.EVENT_READ)
            assert events.select(timeout=20), "launcher did not bind"
        line = child.stdout.readline().strip()
        assert line.startswith("READY 127.0.0.1:"), child.stderr.read()
        yield f"http://{line.removeprefix('READY ')}/v1"
    finally:
        child.terminate()
        child.wait(timeout=10)


def exercise_mcp(entry):
    script = """
import asyncio,json,sys
from mcp import Client,StdioServerParameters
async def run():
    entry,title,key = json.loads(sys.stdin.read())
    params = StdioServerParameters(command=entry["command"], args=entry["args"], env={"PYTHONDONTWRITEBYTECODE":"1"})
    async with Client(params, read_timeout_seconds=15) as client:
        tools = {t.name for t in (await client.list_tools()).tools}
        assert tools == set(entry["tools"]["include"]), tools
        if "create_inbox_task" in tools:
            result = await client.call_tool("create_inbox_task", {"title": title, "request_id": key})
            assert not result.is_error
            print(json.dumps(result.structured_content["task"]["id"]))
        else:
            result = await client.call_tool("list_tasks")
            assert not result.is_error
            print(json.dumps([item["title"] for item in result.structured_content["items"]]))
asyncio.run(run())
"""
    result = subprocess.run([entry["command"], "-B", "-c", script], text=True,
                            input=json.dumps([entry, title, str(uuid.uuid4())]),
                            capture_output=True, timeout=25)
    assert result.returncode == 0, result.stderr
    return json.loads(result.stdout)


def config(command, *, writable=False):
    out = op(command, "hermes-config", "--tz", "Asia/Sakhalin", *(["--allow-add"] if writable else []))
    return json.loads(out)["mcp_servers"]["dayvector"]


def token_for(entry):
    path = Path(entry["args"][entry["args"].index("--token-file") + 1])
    assert path.stat().st_mode & 0o777 == 0o600
    return path.read_text().strip()


def test_caddy(caddy, folder, backend_port, auth, task):
    trusted, wrong, cert, key = ephemeral_pki(folder)
    port = vacant_port()
    env = dict(os.environ, XDG_DATA_HOME=str(folder), XDG_CONFIG_HOME=str(folder),
               DAYVECTOR_CERT=str(cert), DAYVECTOR_KEY=str(key), DAYVECTOR_HOST="localhost",
               DAYVECTOR_BIND="127.0.0.1", DAYVECTOR_PORT=str(backend_port),
               DAYVECTOR_TLS_PORT=str(port))
    cfg = ["--config", str(deploy / "Caddyfile"), "--adapter", "caddyfile"]
    subprocess.run([caddy, "validate", *cfg], env=env, check=True, capture_output=True, timeout=10)
    with subprocess.Popen([caddy, "run", *cfg], env=env, stdout=subprocess.DEVNULL,
                          stderr=subprocess.PIPE) as proc:
        try:
            req = urllib.request.Request(f"https://localhost:{port}/v1/tasks/{task}",
                                         headers={"Authorization": "Bearer " + auth})
            ctx = ssl.create_default_context(cafile=trusted)
            opener = urllib.request.build_opener(urllib.request.ProxyHandler({}),
                                                 urllib.request.HTTPSHandler(context=ctx))
            for _ in range(40):
                try:
                    with opener.open(req, timeout=1) as response:
                        assert json.load(response)["title"] == title
                    break
                except urllib.error.URLError as err:
                    assert not isinstance(err.reason, ssl.SSLError), err
                    assert proc.poll() is None, "Caddy exited"
                    time.sleep(0.1)
            else:
                raise AssertionError("Caddy did not listen")
            bad_ctx = ssl.create_default_context(cafile=wrong)
            bad = urllib.request.build_opener(urllib.request.ProxyHandler({}),
                                              urllib.request.HTTPSHandler(context=bad_ctx))
            try:
                bad.open(req.full_url, timeout=3)
            except urllib.error.URLError as err:
                assert isinstance(err.reason, ssl.SSLCertVerificationError), err
            else:
                raise AssertionError("untrusted CA accepted")
            # Retain the valid SNI so Caddy presents the real leaf, then
            # deliberately require a hostname not present in that leaf.
            wrong_name = subprocess.run(
                ["openssl", "s_client", "-connect", f"127.0.0.1:{port}", "-servername", "localhost",
                 "-CAfile", trusted, "-verify_hostname", "wrong.invalid", "-verify_return_error"],
                stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=8,
            )
            assert wrong_name.returncode != 0 and "hostname mismatch" in wrong_name.stderr
        finally:
            proc.terminate()
            proc.wait(timeout=10)


def test(exe, caddy=None):
    with TemporaryDirectory(prefix="dayvector-deploy-smoke-") as folder:
        base = Path(folder)
        state, backup = base / "primary", base / "backup.sqlite"
        live_port = vacant_port()
        primary = cmd(exe, state, live_port)
        with server(primary) as url:
            assert state.stat().st_mode & 0o777 == 0o700
            assert (state / "dayvector.sqlite").stat().st_mode & 0o777 == 0o600
            op(primary, "backup", planner / "must-not-enter-git.sqlite", success=False)
            op(primary, "run", success=False)
            reader = config(primary)
            reader_token = token_for(reader)
            assert exercise_mcp(reader) == []
            writer = config(primary, writable=True)
            assert config(primary, writable=True) == writer
            writer_token = token_for(writer)
            assert reader_token != writer_token
            task = exercise_mcp(writer)
            assert exercise_mcp(reader) == [title]
            first_gen = call(url, "/meta", reader_token)["generation"]
            op(primary, "backup", backup)
            assert backup.stat().st_mode & 0o777 == 0o600
            backup_bytes = backup.read_bytes()
            assert all(secret.encode() not in backup_bytes for secret in (reader_token, writer_token))
            op(primary, "backup", backup, success=False)
            op(primary, "restore", backup, success=False)
            if caddy:
                test_caddy(caddy, base, live_port, reader_token, task)
        with server(primary) as url:
            assert call(url, "/tasks/" + task, writer_token)["title"] == title
            assert call(url, "/meta", reader_token)["generation"] == first_gen
            op(primary, "restore", backup, success=False)
        recovery = cmd(exe, base / "restored", vacant_port())
        op(recovery, "restore", backup)
        assert backup.read_bytes() == backup_bytes
        with server(recovery) as url:
            call(url, "/meta", reader_token, expect=401)
            call(url, "/meta", writer_token, expect=401)
            restored = config(recovery)
            assert exercise_mcp(restored) == [title]
            assert call(url, "/tasks/" + task, token_for(restored))["title"] == title
            assert call(url, "/meta", token_for(restored))["generation"] != first_gen
            replica = subprocess.check_output([exe, "issue-token", base / "restored/dayvector.sqlite",
                                               "replica", "synthetic-cursor"], text=True).strip()
            call(url, "/changes?cursor=" + first_gen + ":1", replica, expect=410)
        assert not list(base.glob("backup.sqlite-*")), "backup depends on SQLite sidecar files"
        foreign = base / "not-a-snapshot.sqlite"
        foreign.touch(mode=0o600)
        op(cmd(exe, base / "bad-restore", vacant_port()), "restore", foreign, success=False)
        assert not (base / "bad-restore/dayvector.sqlite").exists()
        print("OK: first start, generated read/write MCP settings, actual task, restart, online backup, restore with fresh auth/cursor")
        if caddy:
            print("OK: supplied Caddyfile forwarded HTTPS via trusted CA; wrong CA/name rejected")


if __name__ == "__main__":
    test(Path(sys.argv[1]).resolve(strict=True), sys.argv[2] if len(sys.argv) > 2 else None)
