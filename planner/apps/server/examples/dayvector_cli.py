#!/usr/bin/env python3
"""Restricted local examples for a future Hermes adapter. No MCP/provider setup."""
import argparse
import json
import os
from pathlib import Path
import re
import sys
import urllib.error
import urllib.parse
import urllib.request
import uuid


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *_args, **_kwargs):
        return None


def request(addr, token, endpoint, data=None):
    http = urllib.request.build_opener(urllib.request.ProxyHandler({}), NoRedirect)
    req = urllib.request.Request(
        addr + endpoint,
        data=None if data is None else json.dumps(data, ensure_ascii=False).encode(),
        headers={"Authorization": "Bearer " + token, "Content-Type": "application/json"},
    )
    try:
        response = http.open(req, timeout=10)
    except urllib.error.HTTPError as err:
        response = err
    with response:
        if not 200 <= response.status < 500 or response.headers.get_content_type() != "application/json":
            print(json.dumps({"code": "unexpected_http_response", "status": response.status}))
            return 1
        payload = json.load(response)
        print(json.dumps(payload, ensure_ascii=False))
        return int(response.status >= 400)


def read_token(path):
    attrs = path.lstat()
    if path.is_symlink() or not path.is_file() or attrs.st_size > 256:
        raise ValueError("token file must be a small regular file, not a link")
    if os.name == "posix" and attrs.st_mode & 0o077:
        raise ValueError("token file must have private permissions (0600)")
    token = path.read_text(encoding="ascii").strip()
    if not re.fullmatch(r"dv1\.[0-9a-f-]{36}\.[0-9a-f]{64}", token):
        raise ValueError("token has invalid format")
    return token


def port_range(value):
    port = int(value)
    if not 1 <= port <= 65535:
        raise argparse.ArgumentTypeError("port must be 1..65535")
    return port


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--token-file", type=Path, required=True)
    parser.add_argument("--port", type=port_range, default=4088)
    cmd = parser.add_subparsers(dest="action", required=True)
    tasks = cmd.add_parser("list-tasks")
    tasks.add_argument("--inbox", action="store_true")
    tasks.add_argument("--q", default="")
    tasks.add_argument("--page")
    tasks.add_argument("--limit", type=int, default=25)
    day = cmd.add_parser("get-day")
    day.add_argument("date")
    day.add_argument("--tz", required=True)
    create = cmd.add_parser("create-inbox-task")
    create.add_argument("title")
    create.add_argument("--body-md", default="")
    for k in ("device-id", "op-id", "task-id"):
        create.add_argument("--" + k, required=True, type=uuid.UUID,
                            help="caller-generated stable UUID; preserve it on retry")
    args = parser.parse_args()
    try:
        token = read_token(args.token_file)
        addr = f"http://127.0.0.1:{args.port}/v1"
        if args.action == "list-tasks":
            query = {
                "q": args.q,
                "limit": args.limit,
                "inbox": "true" if args.inbox else "false",
            }
            if args.page:
                query["page"] = args.page
            return request(addr, token, "/tasks?" + urllib.parse.urlencode(query))
        if args.action == "get-day":
            endpoint = "/days/" + urllib.parse.quote(args.date, safe="")
            return request(addr, token, endpoint + "?" + urllib.parse.urlencode({"tz": args.tz}))
        return request(addr, token, "/commands", {
            "protocol_version": 1,
            "device_id": str(args.device_id),
            "op_id": str(args.op_id),
            "action": {
                "type": "create_inbox_task",
                "task_id": str(args.task_id),
                "title": args.title,
                "body_md": args.body_md,
            },
        })
    except (ValueError, UnicodeError) as err:
        print(f"DayVector CLI: {err}", file=sys.stderr)
    except (OSError, TimeoutError, urllib.error.URLError):
        print("DayVector CLI: could not access the private token or localhost server", file=sys.stderr)
    return 1


if __name__ == "__main__":
    sys.exit(main())
