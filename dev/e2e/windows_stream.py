"""Runs in the client container for windows.sh: apps of the agent in Wine with Roamer's
own viewer.

The host has the screen :5, with a desktop of Wine. The client is the one for Linux in
the desktop of desk.py, or with WINDOWS set, roamer.exe in a Wine of its own.
"""
import faulthandler, os, re, signal, subprocess, time

import wine_host
from wine_host import agent, passed, quiet, signed_in, until, who, wine

faulthandler.dump_traceback_later(170, exit=True)
WINDOWS = "WINDOWS" in os.environ
wine_host.wine_environment["DISPLAY"] = ":5"
subprocess.Popen(["Xvfb", ":5", "-screen", "0", "1200x800x24", "-nolisten", "tcp"], **quiet)
wine_host.start(desktop="1200x800")
os.environ.update(XDG_STATE_HOME="/tmp/state")
if WINDOWS:
    from screen import Screen

    os.environ.update(DISPLAY=":0", WINEPREFIX="/tmp/client", WINEDEBUG="-all", WINEDLLOVERRIDES="mscoree,mshtml=")
    subprocess.Popen(["Xvfb", ":0", "-screen", "0", "1400x900x24", "-nolisten", "tcp"], **quiet)
    until(":0", lambda: subprocess.run(["xprop", "-root"], **quiet).returncode == 0)
    subprocess.Popen(["openbox"], **quiet)
    screen = Screen(frames=True)
    subprocess.run(["wineboot", "--init"], timeout=60, **quiet)
    CLI = ["wine", "/bin-win/roamer.exe"]
else:
    from desk import Desk

    screen = Desk(1400, 900)
    os.environ["WAYLAND_DISPLAY"] = "wayland-7"
    os.environ.pop("DISPLAY", None)
    CLI = ["/bin-debug/roamer"]


def host_shot(name):
    subprocess.run(["import", "-window", "root", f"/share/{name}-host.png"],
                   env=os.environ | {"DISPLAY": ":5"}, check=True)


def shot(name):
    screen.shot(name)
    host_shot(name)


def roamer(*arguments, ok=True, stdin=""):
    with open("/tmp/said", "w+", errors="replace") as said:
        done = subprocess.run([*CLI, *arguments], input=stdin, stdout=said, stderr=said, text=True, timeout=40)
        said.seek(0)
        text = said.read()
    print(f"$ roamer {' '.join(arguments)}\n{text}", flush=True)
    assert (done.returncode == 0) == ok, f"exit status {done.returncode}"
    return text


class Shown:
    def __init__(self, *arguments):
        print(f"$ roamer {' '.join(arguments)} &", flush=True)
        self.log = open("/tmp/shown", "w+", errors="replace")
        self.process = subprocess.Popen([*CLI, *arguments], stdin=subprocess.DEVNULL, stdout=self.log, stderr=self.log)

    def text(self):
        return open("/tmp/shown", errors="replace").read()

    def end(self, how=None):
        if how:
            self.process.send_signal(how)
        self.process.wait(timeout=15)
        print(self.text(), flush=True)
        return self.text()


def session():
    found = re.search(r"^(\w+) +Notepad", roamer("sessions", "pc"), re.M)
    return found and found.group(1)


def titled(part):
    return lambda windows: any(part in window[0] for window in windows)


def copy(text):
    if WINDOWS:
        subprocess.run(["xclip", "-selection", "clipboard", "-i"], input=text.encode(), **quiet, timeout=10)
    else:
        subprocess.run(["wl-copy", text], **quiet, timeout=10)
    time.sleep(1)


def pasted():
    command = ["xclip", "-o", "-selection", "clipboard"] if WINDOWS else ["wl-paste", "-n"]
    return subprocess.run(command, capture_output=True, timeout=10).stdout.decode()


wine_host.shortcut("Notepad", r"C:\windows\notepad.exe")
about = agent("setup")
assert "Copies the programs to" in about and "no terminal" in about, about
assert not os.path.exists(wine_host.HOME + "/roamer.exe")
set_up = ["setup", "--yes", "--stream", "on", "--remote-desktop", "off", "--account", r"PC\me"]
for _ in range(2):
    assert "The agent runs" in agent(*set_up)
wine_host.wait_for_service()
passed("one command sets the agent up, and doing it again changes nothing")


def old_version():
    """As the version before has left it. There the agent was a program of its own."""
    wine("sc", "stop", "RoamerAgent")
    until("the service to stop", lambda: "STOPPED" in wine("sc", "query", "RoamerAgent"))
    wine("sc", "delete", "RoamerAgent")
    os.rename(wine_host.HOME + "/roamer.exe", wine_host.HOME + "/roamer-agent.exe")
    wine("sc", "create", "RoamerAgent", "binPath=", '"C:\\Program Files\\Roamer\\roamer-agent.exe" service')
    assert "roamer-agent.exe" in started()


def started():
    return wine("reg", "query", r"HKLM\SYSTEM\CurrentControlSet\Services\RoamerAgent", "/v", "ImagePath")


def key():
    return open(wine_host.HOME + "/state/identity.json").read()


before = key()
old_version()
assert "This replaces the program roamer-agent" in agent("setup", "--yes")
wine_host.wait_for_service()
assert r'Roamer\roamer.exe" agent service' in started(), started()
assert not os.path.exists(wine_host.HOME + "/roamer-agent.exe") and key() == before
passed("an old version is replaced, and keeps its key")
assert "without the Windows password" in agent("stream")
agent("stream", "off")
again = agent("setup", "--yes")
assert "Turn on Remote Desktop" not in again and r"PC\me" in again, again
assert "Clients need" in agent("stream"), "the setup has turned it on again"
agent("publish", "notepad")
signed_in()
code = re.search(r"code: (\S+)", agent("pair")).group(1)
roamer("pair", "127.0.0.1", "--name", "pc", stdin=code + "\n")

assert "Remote Desktop is off" in roamer("launch", "pc", "notepad", "--backend", "stream", ok=False)
assert "need the Windows password" in agent("stream")
assert "without the Windows password" in agent("stream", "on")
assert "has to be signed in" in roamer("launch", "pc", "notepad", ok=False)
passed("without a yes of the owner, and with nobody signed in, no app is shown")

signed_in("me")
# Somebody at the PC has something else open.
mine = subprocess.Popen(["wine", "winemine"], env=wine_host.wine_environment, **quiet)
time.sleep(3)
host_shot("0-private")
app = Shown("launch", "pc", "notepad")
until("the session", lambda: "session" in app.text() or app.process.poll() is not None)
_, x, y, w, h = screen.wait_for(titled("Notepad"), "Notepad shows")[0]
shot("1-notepad")
assert len(screen.windows()) == 1, "something private shows"
passed("an app shows, and nothing else of the PC")

sizes = {16, 32} if WINDOWS else {16, 32, 48, 96}
# Until it comes, there is that of Roamer.
icon = until("the icon", lambda: next((icon for icon in screen.icons().values() if set(icon) == sizes), None))
for side, pixels in icon.items():
    seen = [pixel for pixel in pixels if pixel[3] > 200]
    # Notepad's has clear corners and many colors.
    assert side * side * 0.2 < len(seen) < side * side and len(set(seen)) > 8, (side, len(seen))
    subprocess.run(["convert", "-size", f"{side}x{side}", "-depth", "8", "rgba:-", f"/share/icon-{side}.png"],
                   input=bytes(sum(pixels, ())), check=True)
passed("the window has the icon of the app")

middle = x + w // 2, y + h // 2
screen.click(*middle)
screen.type("roamer types this")
screen.keys("Control_L+a")
screen.keys("Control_L+c")
time.sleep(1)
assert pasted() == "roamer types this", pasted()
shot("2-typed")
copy("and pastes that")
screen.keys("Control_L+v")
screen.keys("Control_L+a")
screen.keys("Control_L+c")
time.sleep(1)
assert pasted() == "and pastes that", pasted()
passed("keys and the pointer reach the app, and the clipboard works both ways")

# Below the title bar, which is not equally high in both desktops.
screen.click(x + 20, y + (30 if WINDOWS else 45))
menu = screen.wait_for(lambda one: len(one) == 2, "the File menu")
shot("3-menu")
menu = next(one for one in menu if one[1:] != (x, y, w, h))
assert abs(menu[1] - x) < 10 and 0 < menu[2] - y < 70, menu
screen.keys("Escape")
screen.keys("Escape")
screen.wait_for(lambda one: len(one) == 1, "the menu is gone")
passed("a menu is a window of its own, in the right place")

# dev/desk has the grip outside of the window, and Openbox on its border.
edge = x + w - 1 if WINDOWS else x + w + 2
screen.drag(edge, y + h // 2, edge + 120, y + h // 2)
wide = screen.wait_for(lambda one: one[0][3] > w + 90, "Notepad is wider")[0]
time.sleep(1)
shot("4-wider")
passed("a window is resized at its edge")

if not WINDOWS:
    # The screen of the client is larger than that of the PC. The picture stays black here,
    # because Wine gives none of a window that leaves the screen.
    _, left, top, width, height = wide
    for time_of in ("first", "second"):
        screen.click(left + width - 48, top + 15)
        screen.wait_for(lambda one: screen.shape() == (1400, 900), f"Notepad is maximized for the {time_of} time")
        # This place would be below the end of the PC's screen.
        screen.click(1200, 850)
        screen.keys("Control_L+a")
        screen.type(f"for the {time_of} time")
        screen.keys("Control_L+a")
        screen.keys("Control_L+c")
        time.sleep(1)
        assert pasted() == f"for the {time_of} time", pasted()
        shot(f"4-maximized-{time_of}")
        screen.click(1400 - 48, 15)
        free = screen.wait_for(lambda one: one[0][3] < 1000, "Notepad has its size again")[0]
        assert free == wide, (free, wide)
        assert screen.shape() == (width, height), (screen.shape(), wide)
    passed("a maximized window is as large as the client's screen, and then as before")

    odd = height + 51 + height % 2
    screen.drag(left + 100, top + height + 2, left + 100, top + odd + 2)
    until("the picture with an odd height", lambda: screen.shape() == (width, odd))
    passed("a window can have an odd height")

    screen.click(left + width - 76, top + 15)
    screen.wait_for(lambda one: not one, "Notepad is minimized")

app.end(signal.SIGINT if not WINDOWS else signal.SIGKILL)
screen.wait_for(lambda one: not one, "nothing shows")
running = session()
assert running
told = agent("encoder", "--rate-control", "constant", "--bitrate", "9000", "--b-frames", "2", "--profile", "high")
assert re.search("--bitrate +9000 +changed from 20000", told) and "--options" not in told, told
assert "it is a number from 0 to 2" in agent("encoder", "--b-frames", "3")
app = Shown("connect", "pc", running)
again = screen.wait_for(titled("Notepad"), "Notepad is back")[0]
assert again[3] > w + 90, again
time.sleep(1)
shot("5-again")
passed("the app goes on without a client, and comes back as it was")
used = re.findall(r"settings=.*", open(wine_host.LOG).read())
assert '\\"bitrate\\":9000' in used[-1] and '\\"b-frames\\":2' in used[-1], used
assert '\\"b-frames\\":0' in used[0], used
passed("the owner's settings for video reach the encoder")

roamer("close", "pc", running, "--yes")
app.end()
assert not session()
assert who() == ["me"] and mine.poll() is None
until("the end of the app", lambda: subprocess.run(["pgrep", "-f", "notepad.exe"], **quiet).returncode == 1)
host_shot("6-closed")
passed("ending the session ends the app, but nothing else, and nobody is signed out")

app = Shown("launch", "pc", "notepad")
_, x, y, w, h = screen.wait_for(titled("Notepad"), "Notepad shows once more")[0]
time.sleep(1)
screen.click(x + w - 10, y + 10) if WINDOWS else screen.click(x + w - 20, y + 15)
app.end()
until("the end of the session", lambda: not session())
passed("a session ends when the user closes the app")

app = Shown("launch", "pc", "notepad")
screen.wait_for(titled("Notepad"), "Notepad shows for the last time")
agent("stream", "off")
app.end()
assert "Remote Desktop is off" in roamer("launch", "pc", "notepad", ok=False)
print(open(wine_host.LOG).read())
passed("turning it off counts at once, also for an app that is shown")

old_version()
assert "Done" in agent("setup", "--undo", "--yes")
assert not os.path.exists(wine_host.HOME), os.listdir(wine_host.HOME)
assert "RoamerAgent" not in wine("sc", "query", "RoamerAgent")
passed("the setup can be undone")
