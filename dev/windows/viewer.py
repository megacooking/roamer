"""Fetches FreeRDP's SDL client for Windows from MSYS2, for package.sh.

  viewer.py               puts what viewer.lock lists into target/roamer-windows/freerdp
  viewer.py --update      writes viewer.lock anew, for the current versions

A line of viewer.lock is the SHA-256 of a package, its name, and the files that
the client needs from it. They all go into one folder.
"""
import concurrent.futures, hashlib, pathlib, re, shutil, subprocess, sys, tempfile, urllib.request

HERE = pathlib.Path(__file__).resolve().parent
LOCK = HERE / "viewer.lock"
TARGET = HERE.parents[1] / "target"
CACHE = TARGET / "viewer-packages"
PLACE = TARGET / "roamer-windows/freerdp"
SERVER = "https://repo.msys2.org/mingw/ucrt64/"
PACKAGE = "mingw-w64-ucrt-x86_64-freerdp"
PROGRAM = "sdl-freerdp.exe"
# No program names this one in its headers. OpenSSL loads it for the old
# algorithms in a Windows login.
MODULE = "legacy.dll"
LICENSES = "ucrt64/share/licenses"


def download(name):
    request = urllib.request.Request(SERVER + name, headers={"User-Agent": "generic-client"})
    with urllib.request.urlopen(request, timeout=60) as response:
        return response.read()


def fetch(package):
    """Returns the path of a package that has the right content."""
    digest, name = package
    path = CACHE / name
    if not path.exists() or hashlib.sha256(path.read_bytes()).hexdigest() != digest:
        content = download(name)
        if hashlib.sha256(content).hexdigest() != digest:
            sys.exit(f"{name} is not the file that was expected")
        CACHE.mkdir(parents=True, exist_ok=True)
        path.write_bytes(content)
    return path


def fetch_all(packages):
    with concurrent.futures.ThreadPoolExecutor(8) as threads:
        return list(threads.map(fetch, packages))


def unpack(path, into, *names):
    command = ["tar", "--zstd", "-xf", path, "-C", into, "--no-same-owner", "--wildcards", *names]
    return subprocess.run(command, stderr=subprocess.DEVNULL).returncode == 0


def install():
    lines = [line.split() for line in LOCK.read_text().splitlines()]
    paths = fetch_all([line[:2] for line in lines])
    shutil.rmtree(PLACE, ignore_errors=True)
    PLACE.mkdir(parents=True)
    with tempfile.TemporaryDirectory(dir=TARGET) as scratch:
        for path, (_, name, *files) in zip(paths, lines):
            if not unpack(path, scratch, *(f"ucrt64/{file}" for file in files)):
                sys.exit(f"cannot unpack {name}")
            unpack(path, scratch, f"{LICENSES}/*")
            for file in files:
                shutil.move(pathlib.Path(scratch, "ucrt64", file), PLACE)
        shutil.move(pathlib.Path(scratch, LICENSES), PLACE / "licenses")


def database(scratch):
    """Returns the fields of every package, by its name and by what it provides."""
    path = pathlib.Path(scratch, "db")
    path.write_bytes(download("ucrt64.db"))
    listing = pathlib.Path(scratch, "packages")
    listing.mkdir()
    subprocess.run(["tar", "-xf", path, "-C", listing], check=True)
    packages, provided = {}, {}
    for entry in listing.glob("*/desc"):
        fields = {}
        for block in entry.read_text().strip().split("\n\n"):
            key, *values = block.split("\n")
            fields[key.strip("%")] = values
        packages[fields["NAME"][0]] = fields
        for name in fields.get("PROVIDES", []):
            provided.setdefault(re.split("[<>=]", name)[0], fields)
    return provided | packages


def update():
    with tempfile.TemporaryDirectory(dir=TARGET) as scratch:
        packages, needed, open_names = database(scratch), {}, [PACKAGE]
        while open_names:
            fields = packages[re.split("[<>=]", open_names.pop())[0]]
            if fields["NAME"][0] not in needed:
                needed[fields["NAME"][0]] = fields
                open_names += fields.get("DEPENDS", [])
        wanted = [(fields["SHA256SUM"][0], fields["FILENAME"][0]) for fields in needed.values()]
        origin = {}
        for path, package in zip(fetch_all(wanted), wanted):
            into = pathlib.Path(scratch, package[1])
            into.mkdir()
            unpack(path, into, "ucrt64/bin/*.dll", "ucrt64/bin/*.exe", f"ucrt64/lib/ossl-modules/{MODULE}")
            for file in [*into.glob("ucrt64/bin/*"), *into.glob("ucrt64/lib/ossl-modules/*")]:
                origin[file.name.lower()] = (package, file)
        # Many packages are only for features of a dependency that nobody uses.
        # The files that the program links to, directly or not, are enough.
        used, open_names = {}, [PROGRAM, MODULE]
        while open_names:
            name = open_names.pop().lower()
            if name in used or name not in origin:
                continue
            package, file = used[name] = origin[name]
            headers = subprocess.run(["objdump", "-p", file], capture_output=True, text=True, check=True)
            open_names += re.findall(r"DLL Name: (\S+)", headers.stdout)
        lines = {}
        for package, file in used.values():
            name = file.as_posix().split("/ucrt64/", 1)[1]
            lines.setdefault(package, []).append(name)
        LOCK.write_text("".join(
            " ".join([*package, *sorted(files)]) + "\n"
            for package, files in sorted(lines.items(), key=lambda line: line[0][1])))


TARGET.mkdir(exist_ok=True)
if sys.argv[1:] == ["--update"]:
    update()
elif sys.argv[1:]:
    sys.exit(__doc__)
else:
    install()
