"""Owner-local DayVector launcher. Python stdlib only; Linux mini-PC."""
import argparse
import contextlib
import json
import os
from pathlib import Path
import re
import sqlite3
import stat
import subprocess
import sys
import tempfile
import uuid
from zoneinfo import ZoneInfo, ZoneInfoNotFoundError

PLANNER = Path(__file__).resolve().parents[1]
REPO = PLANNER.parent
HERMES = PLANNER / "integrations/hermes"
APP_ID = 1146509617
DB = "dayvector.sqlite"


def external(path):
    path = Path(path).expanduser().absolute()
    resolved = path.resolve()
    if any(candidate.is_relative_to(REPO)
           or any((parent / ".git").exists() for parent in (candidate, *candidate.parents))
           for candidate in (path, resolved)):
        raise ValueError("state, tokens and backups must be outside Git checkouts")
    return path


def private(path, *, directory=False):
    meta = path.lstat()
    valid_type = stat.S_ISDIR if directory else stat.S_ISREG
    if not valid_type(meta.st_mode) or meta.st_uid != os.getuid() or meta.st_mode & 0o077:
        raise ValueError("expected an owner-only directory (0700) or file (0600)")
    return path


def state_dir(path):
    path = external(path)
    path.mkdir(mode=0o700, parents=True, exist_ok=True)
    return private(path, directory=True)


@contextlib.contextmanager
def lock(path, *, exclusive):
    import fcntl

    fd = os.open(path, os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
    try:
        private(path)
        try:
            fcntl.flock(fd, (fcntl.LOCK_EX if exclusive else fcntl.LOCK_SH) | fcntl.LOCK_NB)
        except BlockingIOError:
            raise ValueError("a DayVector process already holds this state lock") from None
        yield fd
    finally:
        os.close(fd)


def binary(state, override):
    if override:
        return Path(override).resolve(strict=True)
    target = state / "server-build"
    subprocess.run(
        ["cargo", "build", "--release", "--locked", "--manifest-path",
         PLANNER / "apps/server/Cargo.toml", "--target-dir", target],
        check=True,
    )
    return target / "release/dayvector-server"


@contextlib.contextmanager
def private_sibling(target):
    if os.path.lexists(target):
        raise FileExistsError(f"refusing to overwrite: {target.name}")
    fd, name = tempfile.mkstemp(dir=target.parent, prefix="." + target.name + ".")
    os.close(fd)
    temp = Path(name)
    try:
        yield temp
        # Link publishes atomically without replacing an existing destination.
        with temp.open("rb") as f:
            os.fsync(f.fileno())
        os.link(temp, target)
        parent = os.open(target.parent, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(parent)
        finally:
            os.close(parent)
    finally:
        temp.unlink(missing_ok=True)
        for suffix in ("-journal", "-wal", "-shm"):
            Path(str(temp) + suffix).unlink(missing_ok=True)


def schema_info(conn):
    app = conn.execute("PRAGMA application_id").fetchone()[0]
    schema = conn.execute("PRAGMA user_version").fetchone()[0]
    if app != APP_ID or schema not in (1, 2, 3, 4, 5):
        raise ValueError("file is not a supported DayVector database")
    tables = {row[0] for row in conn.execute("SELECT name FROM sqlite_schema WHERE type='table'")}
    required = {"server_meta", "tokens", "tasks", "changes", "receipts", "audit"}
    if schema >= 2:
        required.update(("blocks", "checklist"))
    if schema >= 4:
        required.update(("hierarchy_changes", "subtask_create_receipts"))
    if not required <= tables or "hierarchy_fixture_receipts" in tables:
        raise ValueError("incomplete or fixture DayVector database")
    generations = conn.execute("SELECT generation FROM server_meta WHERE singleton=1").fetchall()
    if len(generations) != 1 or not uuid.UUID(generations[0][0]).int:
        raise ValueError("invalid DayVector sync generation")
    if schema >= 3:
        conn.execute("SELECT parent_id FROM tasks LIMIT 0")
    if schema >= 4:
        conn.execute("SELECT seq, op_id, task_json FROM hierarchy_changes LIMIT 0")
        conn.execute("SELECT seq, request_hash FROM subtask_create_receipts LIMIT 0")
    if "subtask_updates" in tables:
        conn.execute("SELECT seq, op_id, request_hash, task_id, version, token_id, task_json "
                     "FROM subtask_updates LIMIT 0")
    return schema, "subtask_updates" in tables


def verify(conn):
    schema_info(conn)
    if conn.execute("PRAGMA integrity_check").fetchall() != [("ok",)]:
        raise ValueError("DayVector database failed its integrity check")
    if conn.execute("PRAGMA foreign_key_check").fetchone() is not None:
        raise ValueError("DayVector database has damaged references")


def current_schema(db):
    with contextlib.closing(sqlite3.connect(private(db).as_uri() + "?mode=ro", uri=True)) as conn:
        conn.execute("PRAGMA trusted_schema = OFF")
        return schema_info(conn)


def copy_database(source, target, *, restored):
    private(source)
    # Backups are single-file snapshots. Never silently attach a stale WAL
    # or journal, or confuse a copy of a live database for such a snapshot.
    for path in ((source, target) if restored else (target,)):
        if any(os.path.lexists(str(path) + suffix) for suffix in ("-journal", "-wal", "-shm")):
            raise ValueError("expected a standalone SQLite snapshot without sidecars")
    with (
        private_sibling(target) as temp,
        contextlib.closing(sqlite3.connect(source.as_uri() + "?mode=ro", uri=True)) as src,
        contextlib.closing(sqlite3.connect(temp)) as dest,
    ):
        for conn in (src, dest):
            conn.execute("PRAGMA trusted_schema = OFF")
        src.backup(dest)
        # Produce one file even if the live source used a WAL sidecar.
        dest.execute("PRAGMA journal_mode = DELETE")
        verify(dest)
        if restored:
            with dest:
                dest.execute("UPDATE server_meta SET generation = ? WHERE singleton = 1",
                             (str(uuid.uuid4()),))
                # Retain audit FK targets. Never resurrect pre-backup credentials.
                dest.execute("UPDATE tokens SET revoked_at = unixepoch() WHERE revoked_at IS NULL")
            verify(dest)


def issue_token(state, args, path, scope, label):
    with private_sibling(path) as temp:
        result = subprocess.run([binary(state, args.server_binary), "issue-token",
                                 state / DB, scope, label],
                                stdout=subprocess.PIPE, check=True)
        if not re.fullmatch(rb"dv1\.[0-9a-f-]{36}\.[0-9a-f]{64}\r?\n", result.stdout):
            raise ValueError("server did not return a valid scoped token")
        temp.write_bytes(result.stdout)
    return str(uuid.UUID(result.stdout.split(b".")[1].decode("ascii")))


def issue_hermes(state, args):
    try:
        ZoneInfo(args.tz)
    except (ZoneInfoNotFoundError, ValueError):
        raise ValueError("unknown IANA timezone") from None
    scope = "limited-write" if args.allow_add else "read"
    token_file = state / ("hermes-" + scope + ".token")
    device_file = state / "hermes-device-id"
    venv = state / "hermes-venv"
    subprocess.run(["uv", "sync", "--project", HERMES, "--locked", "--no-dev"],
                   env=dict(os.environ, UV_PROJECT_ENVIRONMENT=str(venv)), stdout=2, check=True)
    if not os.path.lexists(device_file):
        with private_sibling(device_file) as temp:
            temp.write_text(str(uuid.uuid4()) + "\n", encoding="ascii")
    device_id = str(uuid.UUID(private(device_file).read_text(encoding="ascii").strip()))
    if not os.path.lexists(token_file):
        issue_token(state, args, token_file, scope, "hermes-" + scope)
    private(token_file)
    settings = {
        "mcp_servers": {
            "dayvector": {
                "command": str(venv / "bin/python"),
                "args": [str(HERMES / "server.py"), "--local-port", str(args.port),
                         "--token-file", str(token_file), "--tz", args.tz, "--device-id", device_id],
                "timeout": 15,
                "tools": {"include": ["list_tasks", "get_today"]},
            }
        }
    }
    entry = settings["mcp_servers"]["dayvector"]
    if args.allow_add:
        entry["tools"]["include"].append("create_inbox_task")
    else:
        entry["args"].append("--read-only")
    # JSON is valid YAML; only metadata and absolute paths are sent to stdout.
    print(json.dumps(settings, indent=2))


def port(value):
    result = int(value)
    if not 1 <= result <= 65535:
        raise argparse.ArgumentTypeError("port must be 1–65535")
    return result


def main():
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    default = Path(os.environ.get("XDG_STATE_HOME") or Path.home() / ".local/state") / "dayvector"
    parser.add_argument("--state", type=Path, default=default, help="private data directory outside Git")
    parser.add_argument("--port", type=port, default=4088, help="127.0.0.1 port (default 4088)")
    parser.add_argument("--server-binary", type=Path, help="use an already built trusted DayVector")
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("run", help="build locked server and run in foreground")
    phone = commands.add_parser("phone-token", help="write a new private replica token, never print it")
    phone.add_argument("label", help="unique device label: 1–40 ASCII letters, numbers, _ or -")
    revoke = commands.add_parser("revoke-token", help="revoke a token by ID, not by secret")
    revoke.add_argument("id", type=uuid.UUID)
    hermes = commands.add_parser("hermes-config", help="prepare Hermes and print just its config")
    hermes.add_argument("--tz", required=True, help="IANA timezone, e.g. Asia/Sakhalin")
    hermes.add_argument("--allow-add", action="store_true", help="permit creation of one Inbox task")
    commands.add_parser("backup", help="consistent snapshot from live SQLite").add_argument("file")
    commands.add_parser("restore", help="restore into a new private state directory").add_argument("file")
    args = parser.parse_args()

    try:
        state = state_dir(args.state)
        db = state / DB
        # Block restore while a launcher is online; permit live backups.
        with lock(state / ".state.lock", exclusive=args.command == "restore") as state_lock:
            if args.command == "run":
                with lock(state / ".server.lock", exclusive=True) as server_lock:
                    executable = binary(state, args.server_binary)
                    if os.path.lexists(db):
                        version, updates = current_schema(db)
                        if version < 5 or not updates:
                            snapshot = state / f"before-upgrade-v{version}-{uuid.uuid4()}.sqlite"
                            copy_database(db, snapshot, restored=False)
                            print(f"Pre-upgrade backup: {snapshot}", file=sys.stderr)
                    for fd in (state_lock, server_lock):
                        os.set_inheritable(fd, True)
                    os.execv(executable, [str(executable), "serve", str(db), f"127.0.0.1:{args.port}",
                                         "--enable-subtask-update"])
            elif args.command == "phone-token":
                if not re.fullmatch(r"[a-zA-Z0-9_-]{1,40}", args.label):
                    raise ValueError("invalid phone label")
                if current_schema(db) != (5, True):
                    raise ValueError("run the launcher before issuing phone credentials")
                with lock(state / ".phone.lock", exclusive=True):
                    path = state / f"phone-{args.label}.token"
                    token_id = issue_token(state, args, path, "replica", "phone-" + args.label)
                    print(f"Private replica token: {path}\nRevocation ID: {token_id}")
            elif args.command == "revoke-token":
                private(db)
                subprocess.run([binary(state, args.server_binary), "revoke-token", db, str(args.id)],
                               check=True)
            elif args.command == "hermes-config":
                if current_schema(db) != (5, True):
                    raise ValueError("run the launcher before configuring Hermes")
                with lock(state / ".hermes.lock", exclusive=True):
                    issue_hermes(state, args)
            elif args.command == "backup":
                target = external(args.file)
                private(target.parent, directory=True)
                copy_database(db, target, restored=False)
                print("DayVector backup written.")
            else:
                if any(state.glob("phone-*.token")) or any(os.path.lexists(state / name) for name in
                       (DB, DB + "-wal", DB + "-shm", DB + "-journal", "hermes-device-id",
                        "hermes-read.token", "hermes-limited-write.token")):
                    raise ValueError("restore requires a fresh state directory; nothing was replaced")
                copy_database(external(args.file), db, restored=True)
                print("DayVector restored: new sync generation, all old tokens revoked.")
    except (OSError, ValueError, sqlite3.Error, subprocess.CalledProcessError) as err:
        parser.exit(1, f"DayVector: {err}\n")


if __name__ == "__main__":
    main()
