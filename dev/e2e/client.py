"""Runs one part of the test in the client container, and looks at the result.

Everything goes through `roamer`, as it would for a user. With WINDOWS set, that
is roamer.exe in Wine.
"""
import faulthandler, fcntl, os, pty, re, signal, struct, subprocess, sys, termios, time

os.environ["DISPLAY"] = ":0"
# Says where it hangs before run.sh ends it.
faulthandler.dump_traceback_later(95, exit=True)
WINDOWS = "WINDOWS" in os.environ
CLI = ["wine", "/bin-win/roamer.exe"] if WINDOWS else ["/bin-debug/roamer"]
quiet = {"stdout": subprocess.DEVNULL, "stderr": subprocess.DEVNULL}


def run(*arguments, stdin="", ok=True):
    done = subprocess.run([*CLI, *arguments], input=stdin, capture_output=True, text=True, timeout=30)
    text = done.stdout + done.stderr
    print(f"$ roamer {' '.join(arguments)}\n{text}", end="", flush=True)
    assert (done.returncode == 0) == ok, f"exit status {done.returncode}"
    return text


class Shown:
    """A `roamer launch` or `connect` that is still running."""

    def __init__(self, *arguments):
        print(f"$ roamer {' '.join(arguments)} &", flush=True)
        self.start([*CLI, *arguments])
        line = self.process.stdout.readline()
        print(line, end="", flush=True)
        self.id = re.search(r"session (\S+)", line).group(1)

    def start(self, command):
        self.process = subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)

    def end(self, how=None, seconds=10):
        if how:
            self.process.send_signal(how)
        rest = self.process.communicate(timeout=seconds)[0]
        print(rest, end="", flush=True)
        return rest


class ShownInConsole(Shown):
    """The same with a console, which Windows needs for Ctrl+C."""

    def start(self, command):
        self.console, inside = pty.openpty()
        fcntl.ioctl(inside, termios.TIOCSWINSZ, struct.pack("4H", 50, 250, 0, 0))
        take = lambda: fcntl.ioctl(0, termios.TIOCSCTTY, 0)
        self.process = subprocess.Popen(
            command, stdin=inside, stdout=inside, stderr=inside, start_new_session=True, preexec_fn=take)
        os.close(inside)
        self.process.stdout = self
        self.text = ""

    def read(self):
        try:
            new = os.read(self.console, 4096)
        except OSError:  # Nobody is left on the other side.
            return False
        self.text += re.sub(r"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07]*\x07|\r", "", new.decode(errors="replace"))
        return True

    def readline(self):
        while not re.search(r"session \S+\s", self.text):
            assert self.read(), self.text
        return self.text

    def end(self, how=None, seconds=10):
        if how == signal.SIGINT:
            os.write(self.console, b"\x03")
        self.process.wait(timeout=seconds)
        while self.read():
            pass
        print(self.text, flush=True)
        return self.text


if WINDOWS:
    Shown = ShownInConsole


def passed(what):
    print(f"PASS {what}\n", flush=True)


def ask(name):
    open(f"/share/ask-{name}", "w").close()
    answer = f"/share/answer-{name}"
    end = time.time() + 40
    while not os.path.exists(answer):
        assert time.time() < end, f"no answer to {name}"
        time.sleep(0.1)
    text = open(answer).read()
    os.unlink(answer)
    assert text == "ok", text


def titled(part):
    return lambda windows: any(part in window[0] for window in windows)


subprocess.Popen(["Xvfb", ":0", "-screen", "0", "1400x900x24", "-nolisten", "tcp"], **quiet)
while subprocess.run(["xprop", "-root"], **quiet).returncode:
    time.sleep(0.1)
subprocess.Popen(["openbox"], **quiet)
subprocess.Popen([sys.executable, "/e2e/relay.py", "client"])
import ear
from ear import Heard
from screen import Screen

screen = Screen()
time.sleep(1)
if WINDOWS:
    os.environ.update(WINEPREFIX="/tmp/wine", WINEDEBUG="-all", WINEDLLOVERRIDES="mscoree,mshtml=")
    subprocess.run(["wineboot", "--init"], timeout=60, **quiet)
    data = "/tmp/wine/drive_c/users/root/AppData/Local/roamer/data"
    os.makedirs(data)
    os.symlink("/freerdp", f"{data}/freerdp")
code = open("/share/code").read()


def use():
    """Pairing, listing, using, reconnecting and closing."""
    assert "root" in open("/share/as-root").read()
    passed("the agent refuses to run as root")
    run("pair", "127.0.0.1", "--name", "box", stdin="0000-0000\n", ok=False)
    run("pair", "127.0.0.1", "--name", "box", stdin=code)
    passed("pairing: a wrong code is refused and the right one works")
    listed = run("apps", "box")
    assert "org.xfce.mousepad" in listed and "debian-uxterm" not in listed
    passed("only published apps are listed")
    editor = Shown("launch", "box", "org.xfce.mousepad")
    windows = screen.wait_for(titled("Mousepad"), "the editor shows")
    _, x, y, w, h = windows[0]
    screen.click(x + w // 2, y + h // 3)
    screen.type("kept text")
    screen.wait_for(titled("*Untitled"), "typing marks the document as changed")
    screen.keys("Alt_L+f")
    screen.wait_for(lambda w: len(w) == 2, "the File menu is a window of its own")
    screen.shot("0-menu")
    screen.keys("Escape")
    screen.wait_for(lambda w: len(w) == 1, "the menu is gone")
    screen.keys("Control_L+s")
    windows = screen.wait_for(titled("Save As"), "the dialog for saving")
    # GTK draws a shadow around it, which may be off the screen.
    assert next(w for w in windows if "Save As" in w[0])[2] >= -40, windows
    screen.shot("0-dialog")
    screen.keys("Escape")
    screen.wait_for(lambda w: len(w) == 1, "the dialog is gone")
    screen.keys("Control_L+a")
    screen.keys("Control_L+c")
    paste = ["xclip", "-o", "-selection", "clipboard"]
    end = time.time() + 3
    while (copied := subprocess.run(paste, capture_output=True, text=True, timeout=10)).stdout != "kept text":
        assert time.time() < end, copied
        time.sleep(0.1)
    passed("menus, dialogs and copying to this side work")
    terminal = Shown("launch", "box", "debian-xterm")
    windows = screen.wait_for(lambda w: len(w) == 2, "two windows")
    # Both are in the middle of the screen. Pull the upper one away by its title.
    _, x, y, w, h = next(w for w in windows if "Mousepad" not in w[0])
    screen.drag(x + w // 3, y + 15, x + w // 3 + 380, y + 15 + 200)
    windows = screen.wait_for(lambda w: len(w) == 2, "both windows after the move")
    screen.shot("1-two-apps")
    moved = next(w for w in windows if "Mousepad" not in w[0])
    assert abs(moved[1] - x - 380) < 20 and abs(moved[2] - y - 200) < 20, f"moved from {x, y} to {moved}"
    passed("a Wayland app and an X11 app show their own windows, and typing works")
    rest = editor.end(signal.SIGINT)
    assert "keeps running" in rest
    screen.wait_for(lambda w: not titled("Mousepad")(w) and len(w) == 1, "only the terminal is left")
    assert editor.id in run("sessions", "box")
    editor = Shown("connect", "box", editor.id)
    screen.wait_for(titled("*Untitled"), "the changed document is back")
    screen.shot("2-reconnected")
    passed("disconnecting keeps the app, and it comes back with its text")

    # A second connection to the same session takes it over from the first.
    first, editor = editor, Shown("connect", "box", editor.id)
    first.end()
    screen.wait_for(titled("*Untitled"), "the second connection shows the document")
    passed("a new connection replaces the old one")
    run("close", "box", editor.id, ok=False)
    assert editor.id in run("sessions", "box")
    run("close", "box", editor.id, "--yes")
    editor.end()
    left = run("sessions", "box")
    assert editor.id not in left and terminal.id in left
    passed("closing needs a yes, ends one app, and leaves the other")

    _, x, y, w, h = screen.wait_for(lambda w: len(w) == 1, "the terminal")[0]
    screen.drag(x + 100, y + 15, x - 300, y + 15)
    _, x, y, w, h = screen.windows()[0]
    screen.click(x + w - 76, y + 15)
    screen.wait_for(lambda w: len(w) == 0, "the terminal is minimized")
    terminal = Shown("connect", "box", terminal.id)
    windows = screen.wait_for(lambda w: len(w) == 1, "the terminal is back")
    assert screen.count((255, 255, 255)) > 100_000
    passed("connecting again shows a minimized window")
    _, x, y, w, h = windows[0]
    screen.click(x + w // 2, y + h // 2)
    screen.type("exit")
    screen.keys("Return")
    assert "has ended" in terminal.end()
    assert "Nothing is running" in run("sessions", "box")
    passed("an app that ends by itself ends its session")
    ask("nothing-left")
    passed("no process, socket or file of a session is left")


def cut():
    """A connection that goes silent."""
    run("pair", "127.0.0.1", "--name", "box", stdin=code)
    editor = Shown("launch", "box", "org.xfce.mousepad")
    _, x, y, w, h = screen.wait_for(titled("Mousepad"), "the editor shows")[0]
    screen.click(x + w // 2, y + h // 3)
    screen.type("kept text")
    screen.wait_for(titled("*Untitled"), "typing marks the document as changed")
    os.unlink("/share/cable")
    assert "lost the connection" in editor.end(seconds=30)
    screen.wait_for(lambda w: len(w) == 0, "nothing is shown without a connection")
    open("/share/cable", "w").close()
    editor = Shown("connect", "box", editor.id)
    screen.wait_for(titled("*Untitled"), "the document is back after the cut")
    passed("a cut connection is noticed, and the session survives it")
    # On Windows, this is what closing the terminal does.
    editor.process.kill()
    screen.wait_for(lambda w: len(w) == 0, "nothing is shown without roamer")
    assert editor.id in run("sessions", "box")
    Shown("connect", "box", editor.id)
    screen.wait_for(titled("*Untitled"), "the document is back after the kill")
    passed("the windows go away with roamer, and the session survives it")


def share():
    """Several sessions beside each other, and other users of the host."""
    run("pair", "127.0.0.1", "--name", "box", stdin=code)
    first, other = Shown("launch", "box", "org.gnome.TextEditor"), Shown("launch", "box", "org.gnome.TextEditor")
    assert first.id != other.id
    windows = screen.wait_for(lambda w: len(w) == 2, "two windows of the text editor")
    _, x, y, w, h = windows[0]
    screen.drag(x + w // 3, y + 20, x + w // 3 - 250, y + 20 + 150)
    screen.wait_for(lambda w: len({at[1:3] for at in w}) == 2, "one of them after the move")
    screen.shot("3-single-instance")
    ask("access")
    passed("nothing listens on the network, and another local user gets in nowhere")
    run("close", "box", first.id, "--yes")
    assert other.id in run("sessions", "box")
    passed("a single-instance app runs twice, once in each session")
    console = Shown("launch", "box", "org.gnome.Terminal")
    screen.wait_for(titled("Terminal"), "the window of a D-Bus service")
    time.sleep(4)
    screen.shot("4-dbus-service")
    assert console.id in run("sessions", "box")
    passed("an app that hands over to a D-Bus service keeps its session")
    ask("stop")
    passed("a stopped agent leaves nothing behind")


def hear(what, started):
    heard = Heard(5)
    delays = heard.delays(started)
    numbers = f"pitch {heard.pitch():.0f} Hz, peak {heard.peak()}, silent {heard.silence():.2f} s, delays {delays}"
    print(f"{what}: {numbers}", flush=True)
    assert abs(heard.pitch() - 440) < 5 and heard.silence() < 0.1, numbers
    # Neither quieter than the app plays it, nor distorted.
    assert 14000 < heard.peak() < 18000, numbers
    assert len(delays) >= 2 and max(delays) < 0.6, numbers


def sound():
    ear.start()
    run("pair", "127.0.0.1", "--name", "box", stdin=code)
    app = Shown("launch", "box", "tone")
    screen.wait_for(titled("Tone"), "the app that plays")
    time.sleep(2)
    started = float(open("/share/click-started").read())
    hear("at first", started)
    passed("sound arrives: right pitch, full volume, both sides, no gaps, little delay")
    app.end(signal.SIGINT)
    assert Heard(1).peak() == 0
    app = Shown("connect", "box", app.id)
    screen.wait_for(titled("Tone"), "the app is back")
    time.sleep(1)
    hear("after coming back", started)
    passed("sound stops when disconnecting and is back after connecting again")
    os.unlink("/share/cable")
    time.sleep(3)
    open("/share/cable", "w").close()
    time.sleep(3)
    hear("after the network stalled", started)
    passed("a stalled network does not leave the sound late")
    run("close", "box", app.id, "--yes")
    app.end()
    ask("nothing-left")
    passed("nothing of the sound is left when the session ends")


def turned(name, key):
    """Presses a key, and returns how far the game has turned by then."""
    path = f"/share/turned-{name}"
    if os.path.exists(path):
        os.unlink(path)
    screen.keys(key)
    end = time.time() + 5
    while not os.path.exists(path):
        assert time.time() < end, f"{name} did not get the key {key}"
        time.sleep(0.05)
    return int(open(path).read().split()[1])


def play():
    """Games that take the pointer."""
    run("pair", "127.0.0.1", "--name", "box", stdin=code)
    for name in ("wayland", "x11"):
        game = Shown("launch", "box", f"game-{name}")
        windows = screen.wait_for(titled(f"Game {name}"), "the game shows", 20)
        _, x, y, w, h = windows[0]
        screen.click(x + w // 2, y + h // 2)
        # The screen changes to the game once the mouse moves in it.
        screen.push(5, 0, 20)
        time.sleep(1.5)
        before = turned(name, "a")
        # Several times as far as the screen is wide, and then back.
        screen.push(20, 0, 200)
        far = turned(name, "a")
        screen.push(-20, 0, 100)
        back = turned(name, "a")
        there, half_back = far - before, far - back
        # On a slow computer, SDL can lose one step while it takes the pointer.
        lost = 20 if WINDOWS else 0
        assert 4000 - lost <= there <= 4000 and half_back == 2000, (before, far, back)
        screen.shot(f"5-{name}-turning")
        ask("gpu")
        ground, columns = screen.count((30, 60, 30)), screen.count((250, 220, 60))
        assert ground > 380_000 and columns > 45_000, (ground, columns)
        passed(f"{name}: a game turns with the mouse, past the edge of the screen")
        game.end(signal.SIGINT)
        game = Shown("connect", "box", game.id)
        time.sleep(3)
        screen.push(20, 0, 10)
        again = turned(name, "a")
        screen.push(20, 0, 100)
        assert 2000 - lost <= turned(name, "a") - again <= 2000
        passed(f"{name}: the game still has the pointer after connecting again")
        turned(name, "Escape")
        screen.wait_for(titled(f"Game {name}"), "the window is back")
        still = turned(name, "a")
        screen.push(3, 0, 20)
        assert turned(name, "a") == still
        passed(f"{name}: the game lets go, and its window is back")
        run("close", "box", game.id, "--yes")
        game.end()
        screen.wait_for(lambda w: len(w) == 0, "the game is gone")
    ask("nothing-left")


try:
    {"use": use, "cut": cut, "share": share, "sound": sound, "play": play}[sys.argv[1]]()
except BaseException:
    screen.shot("failed")
    ask("logs")
    raise
print("ALL PASSED")
