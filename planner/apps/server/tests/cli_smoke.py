#!/usr/bin/env python3
"""Run the Hermes-friendly command examples on a real local HTTP server."""
import json
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
from urllib.parse import urlsplit

from calendar_smoke import token
from http_smoke import fresh, server

if __name__ == "__main__":
    exe = Path(sys.argv[1] if len(sys.argv) >= 2 else "target/debug/dayvector-server").resolve()
    cli = Path(__file__).resolve().parents[1] / "examples" / "dayvector_cli.py"
    with TemporaryDirectory(prefix="dayvector-cli-test-") as folder:
        db = Path(folder) / "cli.sqlite3"
        auth = token(exe, db, "limited-write")
        protected = Path(folder) / "token"
        protected.touch(mode=0o600)
        protected.write_text(auth)
        with server(exe, db) as url:
            cmd = [sys.executable, str(cli), "--port", str(urlsplit(url).port), "--token-file", str(protected)]
            create = cmd + ["create-inbox-task", "Задача от тестового агента", "--device-id", fresh(), "--op-id", fresh(), "--task-id", fresh()]
            def checked(args):
                out = subprocess.check_output(args, text=True, timeout=10)
                assert auth not in out
                return json.loads(out)
            result = checked(create)
            assert checked(create) == result
            assert checked(cmd + ["list-tasks", "--inbox"])["items"] == [result["task"]]
            assert checked(cmd + ["get-day", "2026-12-12", "--tz", "Asia/Sakhalin"])["deadlines"] == []
    print("OK: Hermes-friendly local CLI examples, idempotent add, list and day read against real loopback HTTP")
