"""Stage notices for a Linux release built using Cargo and official rustc."""
import json
from pathlib import Path
import re
import shutil
import subprocess
import sys

# Cargo normal+build closure is conservative. Cargo metadata unifies features
# and may list target-independent crates not linked into the release ELF.
out = Path(sys.argv[1])
meta = json.load(sys.stdin)
nodes = {node["id"]: node for node in meta["resolve"]["nodes"]}
todo, seen = [meta["resolve"]["root"]], set()
while todo:
    item = todo.pop()
    if item in seen:
        continue
    seen.add(item)
    todo.extend(dep["pkg"] for dep in nodes[item]["deps"]
                if any(kind["kind"] in (None, "build") for kind in dep["dep_kinds"]))

preamble = """# DayVector · third-party notices

This is a conservative Cargo inventory for normal and build dependencies for
Linux x86_64, not an exact inventory of ELF symbols. Package name, version, and
declared license come from the locked build; individual notice files prevail
over package-level summaries. The statically linked Rust standard library
has separate notices in rust-std/. SQLite's own public-domain notice is
included separately from the binding crate, and IANA tzdb notices separately
from chrono-tz. Caddy, OS shared libraries, Python and the pip/uv packages are
not in this archive; the uv.lock recipe installs the optional MCP dependencies
on the recipient's system. Nothing here declares a license for DayVector itself.

| Package | Version | Cargo license | Notices |
| --- | --- | --- | --- |
"""
notice = re.compile(r"^(LICEN[CS]ES?|NOTICE|COPYRIGHT|COPYING)([._-].*)?$", re.I)
lines = []
for pkg in sorted(meta["packages"], key=lambda p: (p["name"], p["version"])):
    if pkg["id"] not in seen or pkg["source"] is None:
        continue
    label = f'{pkg["name"]}-{pkg["version"]}'
    crate = Path(pkg["manifest_path"]).parent
    files = [p for p in crate.iterdir() if notice.match(p.name)]
    if pkg["license_file"]:
        files.append(crate / pkg["license_file"])
    if pkg["name"] == "chrono-tz":
        files.append(crate / "tz/LICENSE")
    texts = set()
    for path in files:
        if path.is_dir():
            texts.update(p for p in path.rglob("*") if p.is_file())
        else:
            texts.add(path)
    if not texts or not (pkg["license"] or pkg["license_file"]):
        raise SystemExit(f"No usable license/notice for {label}. Do not distribute.")
    for source in sorted(texts):
        relative = source.relative_to(crate)
        if source.resolve() != crate.resolve() / relative or not source.is_file():
            raise SystemExit(f"Invalid notice path for {label}: {relative}")
        dest = out / "cargo" / label / relative
        dest.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source, dest)
    if pkg["name"] == "libsqlite3-sys":
        with (crate / "sqlite3/sqlite3.c").open(encoding="utf-8") as amalgamation:
            header = amalgamation.read(128_000)
        raw = next((comment for comment in re.findall(r"/\*[\s\S]*?\*/", header)
                    if "here is a blessing:" in comment), None)
        if raw is None:
            raise SystemExit("SQLite public-domain notice was not found")
        (out / "cargo" / label / "SQLITE-PUBLIC-DOMAIN.txt").write_text(
            raw + "\n", encoding="utf-8")
    declared = pkg["license"] or pkg["license_file"]
    lines.append(f'| {pkg["name"]} | {pkg["version"]} | {declared} | [Files](cargo/{label}/) |')

rust = Path(subprocess.check_output(["rustc", "--print", "sysroot"], text=True).strip())
doc = rust / "share/doc/rust"
std = out / "rust-std"
std.mkdir()
shutil.copyfile(doc / "COPYRIGHT-library.html", std / "COPYRIGHT-library.html")
shutil.copytree(doc / "licenses", std / "licenses", symlinks=False)
(std / "toolchain.txt").write_text(
    subprocess.check_output(["rustc", "--version", "--verbose"], text=True), encoding="utf-8")
(out / "README.md").write_text(preamble + "\n".join(lines) + "\n", encoding="utf-8")
