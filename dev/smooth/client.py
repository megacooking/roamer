"""Runs in the client container: starts the game, watches the screen, and writes what it saw to /share/seen."""
import os, re, subprocess, sys, threading, time

sys.path.insert(0, "/e2e")
from desk import Desk

SECONDS, MOUSE = float(os.environ["SECONDS_LONG"]), float(os.environ["MOUSE"])
CLI = "/bin-client/roamer"
os.environ["WAYLAND_DISPLAY"] = "wayland-7"
screen = Desk(1920, 1080, refresh=float(os.environ["HZ"]))
for script in (["net.py", "client", os.environ["WAY"]], ["usage.py", "client"]):
    subprocess.Popen([sys.executable, f"/smooth/{script[0]}", *script[1:]])
end = time.time() + 20
while True:  # The way may lose the first packets.
    code = open("/share/code").read()
    done = subprocess.run([CLI, "pair", "127.0.0.1", "--name", "box"], input=code, text=True)
    if done.returncode == 0:
        break
    assert time.time() < end
    time.sleep(0.3)
subprocess.Popen([CLI, "launch", "box", "smooth"])
screen.wait_for(lambda windows: windows, "the game shows", 40)
time.sleep(2)
screen.click(960, 540)
lock = threading.Lock()


def move():
    """The player's hand."""
    step, begin = 0, time.monotonic()
    while MOUSE:
        while step < (time.monotonic() - begin) * MOUSE:
            with lock:
                screen.nudge(3 if step // 200 % 2 else -3, 0)
            step += 1
        time.sleep(min(1 / MOUSE, 0.001))


threading.Thread(target=move, daemon=True).start()
time.sleep(3)
with lock:
    screen.say("watch")
open("/share/begin", "w").close()
time.sleep(SECONDS)
with lock:
    seen = screen.say("watch")
open("/share/end", "w").close()
open("/share/seen", "wb").write(seen)
time.sleep(1)
if "SHOT" in os.environ:
    with lock:
        screen.shot("shown")
open("/share/net-stop", "w").close()
time.sleep(0.5)
os._exit(0)
