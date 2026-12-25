"""Writes to /share/usage-SIDE what the programs of a container used between /share/begin and /share/end: seconds
of the CPU for each name, and seconds of each part of the GPU."""
import collections, glob, json, os, re, shutil, sys, time


def read(path):
    try:
        return open(path).read()
    except OSError:
        return ""


def used():
    all = collections.Counter()
    clients = set()
    for process in glob.glob("/proc/[0-9]*"):
        name, _, rest = read(f"{process}/stat").rpartition(")")
        if not rest:
            continue
        name, rest = name.partition("(")[2], rest.split()
        all[name] += (int(rest[11]) + int(rest[12])) / os.sysconf("SC_CLK_TCK")
        for file in glob.glob(f"{process}/fdinfo/*"):
            text = read(file)
            client = re.search(r"drm-client-id:\s*(\d+)", text)
            if not client or client[1] in clients:
                continue
            clients.add(client[1])
            for engine, busy in re.findall(r"drm-engine-(\S+):\s*(\d+) ns", text):
                all[f"{name} gpu {engine}"] += int(busy) / 1e9
    return all


def wait(path):
    while not os.path.exists(path):
        time.sleep(0.05)


wait("/share/begin")
before = used()
wait("/share/end")
after = used()
with open(f"/share/usage-{sys.argv[1]}", "w") as file:
    json.dump({name: after[name] - before[name] for name in after if after[name] - before[name] > 0.05}, file)
# The log of the session goes with it.
for log in glob.glob("/run/user/1000/roamer/*/compositor.log"):
    shutil.copy(log, "/share/compositor.log")
