#!/usr/bin/env python3
"""Compile the shaders of the window. This is all of its build that needs Windows:

    python dev/windows/shaders.py        writes to target/shaders

build.sh takes them from there. The source comes from the version of the renderer in
Cargo.lock, and fxc.exe from the Windows SDK, or from GPUI_FXC_PATH. The renderer's own
build.rs does the same if all of the window is built on Windows.
"""
import hashlib
import io
import os
import pathlib
import subprocess
import tarfile
import tempfile
import tomllib
import urllib.request

RENDERER = "gpui_renderer_d3d11"
# As in its build.rs. If one is missing, the build of the window says so.
MODULES = [
    "quad", "opaque_quad", "shadow", "path_tile", "underline",
    "monochrome_sprite", "subpixel_sprite", "polychrome_sprite",
]
STAGES = {"vertex": "vs", "fragment": "ps"}

root = pathlib.Path(__file__).resolve().parent.parent.parent


def source():
    lock = tomllib.loads((root / "Cargo.lock").read_text(encoding="utf-8"))
    [package] = [one for one in lock["package"] if one["name"] == RENDERER]
    name = f"{RENDERER}-{package['version']}"
    url = f"https://static.crates.io/crates/{RENDERER}/{name}.crate"
    with urllib.request.urlopen(url, timeout=60) as answer:
        crate = answer.read()
    assert hashlib.sha256(crate).hexdigest() == package["checksum"], f"{url} is not what Cargo.lock says"
    with tarfile.open(fileobj=io.BytesIO(crate)) as files:
        return files.extractfile(f"{name}/src/shaders.hlsl").read()


def compiler():
    if path := os.environ.get("GPUI_FXC_PATH"):
        return path
    kits = pathlib.Path(os.environ["ProgramFiles(x86)"], "Windows Kits", "10", "bin")
    number = lambda path: [int(part) for part in path.parent.parent.name.split(".")]
    return max(kits.glob("10.*/x64/fxc.exe"), key=number)


to = root / "target" / "shaders"
to.mkdir(parents=True, exist_ok=True)
with tempfile.TemporaryDirectory() as folder:
    shaders = pathlib.Path(folder, "shaders.hlsl")
    shaders.write_bytes(source())
    fxc = compiler()
    print("with", fxc)
    for module in MODULES:
        for stage, short in STAGES.items():
            made = to / f"{module}_{short}.cso"
            entry = f"{module}_{stage}"
            subprocess.run([fxc, "/nologo", "/T", f"{short}_4_1", "/E", entry, "/Fo", made, "/O3", shaders], check=True)
            assert made.stat().st_size, f"{made} is empty"
