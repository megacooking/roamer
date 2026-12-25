"""Runs in the host container as its root, and answers questions about the host.

The client part creates /share/ask-NAME. The answer appears in /share/answer-NAME,
and starts with "ok" or says what is wrong.
"""
import glob, os, re, shutil, signal, socket, subprocess, time

SESSIONS = "/run/user/1000/roamer"


def output(*command):
    return subprocess.run(command, capture_output=True, text=True).stdout


def as_user(uid, task):
    """Runs `task` as another user, in another process, and returns its text."""
    reader, writer = os.pipe()
    if os.fork() == 0:
        try:
            os.setgroups([])
            os.setresgid(uid, uid, uid)
            os.setresuid(uid, uid, uid)
            text = task()
        except BaseException as error:
            text = f"broken: {error!r}"
        os.write(writer, text.encode())
        os._exit(0)
    os.close(writer)
    text = os.read(reader, 4096).decode()
    os.close(reader)
    os.wait()
    return text


def connect(path):
    def task():
        s = socket.socket(socket.AF_UNIX)
        s.settimeout(5)
        try:
            s.connect(path)
        except OSError as error:
            return type(error).__name__
        if "X11-unix" not in path:
            return "connected"
        s.send(b"l\0\x0b\0\0\0\0\0\0\0\0\0")
        return {0: "X refused", 1: "connected"}.get((s.recv(1) or b"?")[0], "closed")

    return task


def processes():
    names = "^(roamer-composi.*|Xwayland|dbus-daemon|mousepad|xterm|bash|gnome-t.*|dconf.*|pipewire|wireplumber|paplay|pw-.*)$"
    return [line for line in output("ps", "-eo", "uid,pid,comm").splitlines() if re.search(names, line.split()[2])]


def leftovers():
    left = [*glob.glob(SESSIONS + "/*"), *glob.glob("/tmp/.X*-lock"), *glob.glob("/tmp/.X11-unix/*")]
    return left + processes()


def access():
    """No TCP, only the agent's UDP port, and nothing for another local user."""
    problems = []
    if tcp := output("ss", "-Hltn"):
        problems.append(f"TCP listeners: {tcp}")
    udp = [line.split()[3] for line in output("ss", "-Hlun").splitlines()]
    # The relay's own sockets have a random port and are not bound to an address.
    if "127.0.0.1:47600" not in udp or any(not a.startswith("0.0.0.0:") for a in udp if a != "127.0.0.1:47600"):
        problems.append(f"UDP sockets: {udp}")
    if root := [line for line in processes() if line.split()[0] != "1000"]:
        problems.append(f"not the user's processes: {root}")
    sockets = ("rdp", "wayland-0", "bus", "pulse/native", "pipewire-0", "sound")
    private = [f"{d}/{name}" for d in glob.glob(SESSIONS + "/*") for name in sockets]
    private = [p for p in private if os.path.exists(p)]
    numbers = [os.path.basename(p)[1:] for p in glob.glob("/tmp/.X11-unix/X*")]
    shared = [f"/tmp/.X11-unix/X{n}" for n in numbers]
    if abstract := [line for line in open("/proc/net/unix") if "@" in line and "X11" in line]:
        problems.append(f"sockets without a file, which anybody can reach: {abstract}")
    if len(private) < 12 or len(numbers) < 2:
        problems.append(f"expected two sessions: {private} {numbers}")
    for path in private:
        if (got := as_user(1001, connect(path))) != "PermissionError":
            problems.append(f"another user at {path!r}: {got}")
    for path in shared:
        if (got := as_user(1001, connect(path))) not in ("X refused", "PermissionError"):
            problems.append(f"another user at {path!r}: {got}")
    # The same attempts have to work for the owner, or they would prove nothing.
    for path in [p for p in private if p.endswith("/bus")] + shared:
        if (got := as_user(1000, connect(path))) != "connected":
            problems.append(f"the owner at {path!r}: {got}")
    print(f"checked {len(private)} private and {len(shared)} shared sockets", flush=True)
    return problems


def nothing_left():
    end = time.time() + 5
    while (left := leftovers()) and time.time() < end:
        time.sleep(0.2)
    return left


def stop():
    pid = output("pgrep", "-f", "roamer agent serve").split()
    for one in pid:
        os.kill(int(one), signal.SIGTERM)
    end = time.time() + 15
    while output("pgrep", "-f", "roamer agent serve") and time.time() < end:
        time.sleep(0.1)
    return ([] if pid else ["the agent was not running"]) + nothing_left()


def gpu():
    """With a GPU, the game and the compositor both have to use it."""
    using = set()
    for file in glob.glob("/proc/[0-9]*/fd/*"):
        try:
            if os.readlink(file).startswith("/dev/dri/render"):
                using.add(open(f"/proc/{file.split('/')[2]}/comm").read().strip())
        except OSError:
            pass  # It has just been closed.
    expected = {"python3", "roamer-composit"} if os.environ.get("GPU") else set()
    print(f"use the GPU: {using}", flush=True)
    return [] if using >= expected else [f"only {using} use the GPU"]


def encoder():
    """The compositor uses the encoder that was chosen."""
    [log] = [open(path).read() for path in glob.glob(SESSIONS + "/*/compositor.log")]
    [used] = re.findall("video is encoded by (.*)", log)
    print(f"video is encoded by {used}", flush=True)
    names = {"vaapi": "VAAPI", "nvenc": "NVENC", "x264": "CPU", "auto": ""}
    if os.environ["ENCODER_SETTINGS"] and "the encoder takes them all" not in log:
        return ["the settings do not count"]
    return [] if names[os.environ["ENCODER"]] in used else [f"{used} encodes video"]


def explicit():
    """Something uses explicit sync."""
    [log] = [open(path).read() for path in glob.glob(SESSIONS + "/*/compositor.log")]
    return [] if "syncs a surface explicitly" in log else ["nothing syncs explicitly"]


events_before = []


def events():
    """The compositor waits for no more than when this was last asked."""
    [compositor] = output("pgrep", "roamer-composit").split()
    count = 0
    for file in glob.glob(f"/proc/{compositor}/fd/*"):
        try:
            count += "eventfd" in os.readlink(file)
        except OSError:
            pass  # It has just been closed.
    print(f"the compositor has {count} events", flush=True)
    events_before.append(count)
    return [] if count <= events_before[0] else [f"{events_before} events"]


def logs():
    """For whoever looks into a failure."""
    for path in glob.glob(SESSIONS + "/*/compositor.log"):
        shutil.copy(path, f"/share/compositor-{path.split('/')[-2]}.log")
    return []


questions = {"logs": logs, "access": access, "nothing-left": nothing_left, "gpu": gpu, "encoder": encoder, "explicit": explicit, "events": events, "stop": stop}
while True:
    for name, question in questions.items():
        ask = f"/share/ask-{name}"
        if os.path.exists(ask):
            os.unlink(ask)
            problems = question()
            with open("/share/answer.new", "w") as answer:
                answer.write("\n".join(map(str, problems)) or "ok")
            os.rename("/share/answer.new", f"/share/answer-{name}")
    time.sleep(0.1)
