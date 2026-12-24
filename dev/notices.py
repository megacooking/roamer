#!/usr/bin/env python3
"""Print the licences of all libraries that are inside the programs.

    dev/notices.py TARGET PACKAGE...        for example: x86_64-pc-windows-msvc roamer-gui

Cargo downloads what it does not have yet.
"""
import json
import pathlib
import re
import subprocess
import sys

sys.stdout.reconfigure(encoding="utf-8", newline="\n")
target, *roots = sys.argv[1:]
root = pathlib.Path(__file__).resolve().parent.parent
command = ["cargo", "metadata", "--locked", "--format-version=1", f"--filter-platform={target}"]
found = json.loads(subprocess.run(command, cwd=root, check=True, stdout=subprocess.PIPE).stdout)
packages = {package["id"]: package for package in found["packages"]}
needs = {
    node["id"]: [dep["pkg"] for dep in node["deps"] if any(kind["kind"] is None for kind in dep["dep_kinds"])]
    for node in found["resolve"]["nodes"]
}
todo = [id for id, package in packages.items() if package["name"] in roots]
assert len(todo) == len(roots), f"not all of {roots} are packages"
inside = set()
while todo:
    id = todo.pop()
    if id not in inside:
        inside.add(id)
        todo += needs[id]

# Many have the same text.
texts = {}
for id in inside:
    package = packages[id]
    if package["source"] is None:  # Roamer's own.
        continue
    place = pathlib.Path(package["manifest_path"]).parent
    name = f"{package['name']} {package['version']} ({package['license'] or 'see its text'})"
    is_notice = re.compile(r"(licen[sc]e|copying|copyright|notice|unlicense)([-._].*)?$", re.I)
    files = [file for file in sorted(place.iterdir()) if file.is_file() and is_notice.match(file.name)]
    if not files:
        by = ", ".join(package["authors"]) or package["repository"] or "its authors"
        texts.setdefault(f"By {by}. The package has no file with the licence.", set()).add(name)
    for file in files:
        texts.setdefault(file.read_text(encoding="utf-8", errors="replace").strip(), set()).add(name)

print("The programs of Roamer contain these libraries. Each has the licence below its name.")
for text, names in sorted(texts.items(), key=lambda it: sorted(it[1])):
    print("\n" + "=" * 80 + "\n" + "\n".join(sorted(names)) + "\n" + "-" * 80 + "\n" + text)
