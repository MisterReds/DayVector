"""Smoke the extracted archive via its actual dayvector shell entry point."""
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory

import deploy_smoke as deployment
import phone_recovery_smoke as recovery
from tls_smoke import ephemeral_pki, https_front

name = "DayVector-server-linux-x86_64"


def test(image, driver, caddy):
    # Space in install directory exercises path quoting too.
    with TemporaryDirectory(prefix="dayvector portable ") as install:
        root = Path(install) / name
        subprocess.run(["tar", "xzf", image, "-C", install], check=True)
        subprocess.run(["sha256sum", "-c", "--quiet", "SHA256SUMS"], cwd=root, check=True)
        executable = root / "dayvector-server"
        entry = root / "dayvector"
        assert (root / "PLATFORM.txt").is_file()
        third_party = root / "third-party"
        assert (third_party / "rust-std/COPYRIGHT-library.html").is_file()
        assert len(list(third_party.glob("cargo/libsqlite3-sys-*/SQLITE-PUBLIC-DOMAIN.txt"))) == 1
        assert len(list(third_party.glob("cargo/chrono-tz-*/tz/LICENSE"))) == 1
        assert not any(item.suffix in (".sqlite", ".token", ".key", ".pem")
                       or item.name in (".git", ".venv", "caddy") for item in root.rglob("*"))

        def launch(_, state, port):
            return [entry, "--state", str(state), "--port", str(port)]

        for module in (deployment, recovery):
            module.cmd = launch
        deployment.planner = root / "planner"
        deployment.deploy = deployment.planner / "deploy"
        with TemporaryDirectory(prefix="dayvector-mcp-replica-") as sandbox:
            private = Path(sandbox)
            ca, _, cert, key = ephemeral_pki(private)
            launch_args = launch(executable, private / "host", deployment.vacant_port())
            with deployment.server(launch_args) as url, https_front(url, cert, key) as (origin, _):
                writer = deployment.config(launch_args, writable=True)
                task = deployment.exercise_mcp(writer)
                auth = recovery.credential(launch_args, private / "host", "phone")
                replica = private / "offline"
                subprocess.run([driver, "init", replica], check=True, capture_output=True)
                subprocess.run([driver, "cycle", replica, origin, auth, ca],
                               check=True, capture_output=True)
                assert recovery.rows(replica, "SELECT id,title FROM tasks") == [(task, deployment.title)]
            print("OK extracted MCP write -> Rust HTTPS replica with same UUID and Unicode title")

        deployment.test(executable, caddy)
        # Historical schema fixtures live in the source checkout; all launcher invocations
        # still use the extracted, relocated package above.
        with TemporaryDirectory(prefix="dayvector-restore-test-") as sandbox:
            recovery.upgrades(executable, Path(sandbox))
            recovery.run(executable, driver, Path(sandbox))
    print("OK fully tested portable stack via ./dayvector outside the checkout")


if __name__ == "__main__":
    image, driver = (Path(arg).resolve(strict=True) for arg in sys.argv[1:3])
    test(image, driver, sys.argv[3] if len(sys.argv) > 3 else None)
