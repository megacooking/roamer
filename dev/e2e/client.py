"""Runs one part of the test in the client container, and looks at the result.

Everything goes through `roamer`, as it would for a user. With WINDOWS set, that
is roamer.exe in Wine. A part whose name begins with "stream-" does the same with
Roamer's own viewer, in the desktop of desk.py or in Wine. In one whose
name begins with "host-", also before "stream-", the host moves and snaps the windows.
"""
import collections, faulthandler, fcntl, json, os, pty, re, select, shutil, signal, struct, subprocess, sys, tempfile, termios, time

os.environ["DISPLAY"] = ":0"
# Says where it hangs before run.sh ends it.
faulthandler.dump_traceback_later(95, exit=True)
WINDOWS = "WINDOWS" in os.environ
NAME = sys.argv[1].removeprefix("host-").removeprefix("late-")
STREAM = NAME.startswith("stream-")
PART = NAME.removeprefix("stream-")
CLI = ["wine", "/bin-win/roamer.exe"] if WINDOWS else ["/bin-debug/roamer"]
quiet = {"stdout": subprocess.DEVNULL, "stderr": subprocess.DEVNULL}


def run(*arguments, stdin="", ok=True):
    # Not a pipe. Wine would keep it open for as long as an app is in the background.
    with tempfile.TemporaryFile("w+") as output:
        done = subprocess.run([*CLI, *arguments], input=stdin, stdout=output, stderr=output, text=True, timeout=30)
        output.seek(0)
        text = output.read()
    print(f"$ roamer {' '.join(arguments)}\n{text}", end="", flush=True)
    assert (done.returncode == 0) == ok, f"exit status {done.returncode}"
    if WINDOWS and not STREAM and arguments[0] == "pair" and ok:
        run("backend", arguments[-1], "rdp")
    return text


started = []


class Shown:
    """A `roamer launch` or `connect` that is still running."""

    id = None  # until it says one

    def __init__(self, *arguments):
        print(f"$ roamer {' '.join(arguments)} &", flush=True)
        self.start([*CLI, *arguments])
        started.append(self)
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

    closed = False  # It stands in for the output of the process.

    def start(self, command):
        self.console, inside = pty.openpty()
        fcntl.ioctl(inside, termios.TIOCSWINSZ, struct.pack("4H", 50, 250, 0, 0))

        def take():
            fcntl.ioctl(0, termios.TIOCSCTTY, 0)
            # The shell of run.sh lets its parts ignore Ctrl+C.
            signal.signal(signal.SIGINT, signal.SIG_DFL)

        self.process = subprocess.Popen(
            command, stdin=inside, stdout=inside, stderr=inside, start_new_session=True, preexec_fn=take)
        os.close(inside)
        self.process.stdout = self
        self.text = ""

    def read(self):
        if not select.select([self.console], [], [], 30)[0]:
            files = subprocess.run("ls -l /proc/[0-9]*/fd; ps -ef", shell=True, capture_output=True, text=True).stdout
            raise AssertionError(f"nothing from {os.ptsname(self.console)}. {self.text}\n{files}")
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


WAYLAND = STREAM and not WINDOWS
if WAYLAND:
    from desk import Desk

    screen = Desk(1400, 900)
else:
    subprocess.Popen(["Xvfb", ":0", "-screen", "0", "1400x900x24", "-nolisten", "tcp"], **quiet)
    while subprocess.run(["xprop", "-root"], **quiet).returncode:
        time.sleep(0.1)
    subprocess.Popen(["openbox"], **quiet)
subprocess.Popen([sys.executable, "/e2e/relay.py", "client"])
import ear
from ear import Heard
from gui import Gui
from screen import Screen
import snap as snapping

if not WAYLAND:
    screen = Screen(frames=STREAM, wine=WINDOWS)
dragged = snapping.Snap(screen, border=3 if WINDOWS and not STREAM else 0)
if WAYLAND:
    # Only now there is a desktop for the viewer.
    os.environ["WAYLAND_DISPLAY"] = "wayland-7"
    os.environ.pop("DISPLAY", None)
time.sleep(1)
if WINDOWS:
    os.environ.update(WINEPREFIX="/tmp/wine", WINEDEBUG="-all", WINEDLLOVERRIDES="mscoree,mshtml=")
    import wine_host

    wine_host.start()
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
    paste = ["wl-paste", "-n"] if WAYLAND else ["xclip", "-o", "-selection", "clipboard"]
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
    # Less than one of the steps that the pointer makes.
    assert abs(moved[1] - x - 380) < 10 and abs(moved[2] - y - 200) < 10, f"moved from {x, y} to {moved}"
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
    # Openbox draws smaller title bars than Roamer and dev/desk.
    screen.click(*((x + w - 43, y + 10) if STREAM and WINDOWS else (x + w - 76, y + 15)))
    screen.wait_for(lambda w: len(w) == 0, "the terminal is minimized")
    terminal = Shown("connect", "box", terminal.id)
    windows = screen.wait_for(lambda w: len(w) == 1, "the terminal is back")
    white = screen.count((255, 255, 255))
    assert white is None or white > 100_000, white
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


def icons():
    """The icons of the windows, for the taskbar."""
    import icon

    def has(found, title, colors):
        sizes = next((sizes for name, sizes in found.items() if title in name), {})
        if not sizes or isinstance(sizes, str):
            return False
        for side, pixels in sizes.items():
            for at, wanted in enumerate(colors):
                x, y = side // 4 + at % 2 * side // 2, side // 4 + at // 2 * side // 2
                shown = pixels[y * side + x]
                # The colors of what nobody sees do not count.
                count = 4 if wanted[3] else 0
                if abs(shown[3] - wanted[3]) > 3 or any(abs(a - b) > 3 for a, b in zip(shown[:count], wanted)):
                    return False
        return True

    def wait(what, check):
        end = time.time() + 15
        while not check(found := screen.icons()):
            assert time.time() < end, (what, {title: sizes if isinstance(sizes, str) else {
                side: pixels[side // 4 * side + side // 4] for side, pixels in sizes.items()} for title, sizes in found.items()})
            time.sleep(0.2)
        for title, sizes in found.items():
            for side, pixels in {} if isinstance(sizes, str) else sizes.items():
                name = re.sub(r"\W+", "-", title)
                subprocess.run(["convert", "-size", f"{side}x{side}", "-depth", "8", "rgba:-", f"/share/{name}-{side}.png"],
                               input=bytes(sum(pixels, ())), check=True)
        return found

    run("pair", "127.0.0.1", "--name", "box", stdin=code)
    Shown("launch", "box", "icons")
    windows = screen.wait_for(lambda w: len(w) == 4, "four windows", seconds=20)
    screen.shot("1-windows")
    found = wait("the icons of all windows", lambda icons: all(has(icons, *one) for one in (
        ("Icon-wayland", icon.SQUARES), ("Icon-x11", icon.SQUARES), ("Icon-entry", icon.SQUARES),
        ("Icon-app", [icon.PURPLE] * 4))))
    print({title: sorted(sizes) for title, sizes in found.items()})
    if STREAM:
        entry = next(sizes for title, sizes in found.items() if "Icon-entry" in title)
        assert set(entry) == ({16, 32} if WINDOWS else {16, 32, 48, 96}), entry.keys()
    passed("windows have the icon that their app has set, that of its desktop entry, or that of the app that was started")
    open("/share/green", "w").close()
    wait("the new icons", lambda icons: all(has(icons, title, [icon.GREEN] * 4) for title in ("Icon-wayland", "Icon-x11")))
    passed("an icon changes when the app changes it")
    for one in started:
        run("close", "box", one.id, "--yes")
        one.end()
    Shown("launch", "box", "no-icon")
    own = lambda icons: next((sizes for title, sizes in icons.items() if "No-icon" in title), None)
    if WAYLAND:
        wait("the name of Roamer's icon", lambda icons: own(icons) == "roamer")
    elif STREAM:
        # Its corner is clear, and the rest is nearly black.
        dark = lambda pixels, side: pixels[side // 4 * side + side // 5] == (23, 23, 23, 255)
        wait("Roamer's icon", lambda icons: own(icons) and all(dark(pixels, side) for side, pixels in own(icons).items()))
    if STREAM:
        passed("an app without an icon has that of Roamer")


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


def draw_frames():
    """Wine itself draws the title bars of its windows from here on, as Windows does."""
    if WINDOWS and STREAM:
        key, value = r"HKCU\Software\Wine\X11 Driver", ["/v", "Decorated", "/d", "N", "/f"]
        subprocess.run(["wine", "reg", "add", key, *value], check=True, **quiet)


def snap():
    draw_frames()
    snapping.snap(dragged, run, Shown, passed, code, ours=WINDOWS or not STREAM)


def corners():
    draw_frames()
    snapping.corners(dragged, run, Shown, passed, code, rdp=not STREAM)


def edges():
    snapping.edges(dragged, run, Shown, passed, code, rdp=not STREAM)


def refresh():
    """A window gets as many pictures as the screen shows, and follows it to another rate."""
    run("pair", "127.0.0.1", "--name", "box", stdin=code)

    def until(what, right):
        """How many new pictures the screen shows in a second, and how many the app draws."""
        for _ in range(20):
            screen.say("watch")
            time.sleep(1)
            seen = [(when, number) for when, number in json.loads(screen.say("watch")) if number is not None]
            if len(seen) < 2:
                continue
            seconds = (seen[-1][0] - seen[0][0]) / 1e9
            shown, drawn = len({number for _, number in seen}) / seconds, (seen[-1][1] - seen[0][1]) / seconds
            print(f"{shown:.0f} new pictures in a second, {drawn:.0f} drawn", flush=True)
            if right(shown, drawn):
                return passed(what)
        raise AssertionError(f"never: {what}")

    screen.do("refresh", 120)
    app = Shown("launch", "box", "counter")
    screen.wait_for(titled("Counter"), "the counter shows")
    until("a screen with 120 Hz gets more than 60 pictures in a second", lambda shown, _: shown > 75)
    screen.do("refresh", 60)
    until("the app draws no more than a slower screen shows", lambda shown, drawn: shown > 45 and drawn < 70)
    screen.do("refresh", 144)
    until("a screen that is faster again gets more", lambda shown, _: shown > 75)
    screen.shot("refresh")
    run("close", "box", app.id, "--yes")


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
    # QUIC waits twice as long before every new try. So the first one that gets through can
    # be as much later as the network was away.
    back = time.time()
    while Heard(0.2).peak() < 8000:
        assert time.time() < back + 5, "no sound since the network is back"
    print(f"sound {time.time() - back:.1f} s after the network", flush=True)
    time.sleep(1)
    hear("after the network stalled", started)
    passed("a stalled network does not leave the sound late")
    run("close", "box", app.id, "--yes")
    app.end()
    ask("nothing-left")
    passed("nothing of the sound is left when the session ends")


def there(command):
    """Runs it in the app runner, and returns what it prints."""
    with open("/tmp/to-run", "w") as file:
        file.write(command)
    shutil.copy("/tmp/to-run", "/share/to-run.new")
    os.rename("/share/to-run.new", "/share/to-run")
    end = time.time() + 15
    while not os.path.exists("/share/ran"):
        assert time.time() < end, f"{command} takes too long"
        time.sleep(0.05)
    data = open("/share/ran", "rb").read()
    os.unlink("/share/ran")
    return data


def desk():
    """What only Roamer's own viewer does, and what depends on the desktop."""
    run("pair", "127.0.0.1", "--name", "box", stdin=code)
    app = Shown("launch", "box", "runner")
    _, x, y, w, h = screen.wait_for(titled("Runner"), "the terminal shows")[0]
    screen.click(x + w // 2, y + h // 2)

    subprocess.run(["convert", "-size", "640x480", "plasma:red-blue", "-depth", "8", "/tmp/picture.png"], check=True)
    pixels = lambda png: subprocess.run(["convert", "png:-", "-depth", "8", "rgb:-"], input=png, capture_output=True, check=True).stdout
    same = lambda one, other: one == other
    subprocess.run(["convert", "/tmp/picture.png", "-flop", "/tmp/other.png"], check=True)
    pictures = [open(f"/tmp/{name}.png", "rb").read() for name in ("picture", "other")]
    texts = ["Grüße, 你好 €\n".encode(), "Ça va? さようなら\n".encode()]
    pages = [b"<p>Some <b>bold</b> text</p>", b"<p>An <i>answer</i></p>"]
    for name, kind, target, (data, back), equal in (
        ("text", "text/plain;charset=utf-8", "UTF8_STRING", texts, same),
        ("a long text", "text/plain;charset=utf-8", "UTF8_STRING", [text * 200_000 for text in texts], same),
        ("HTML", "text/html", "text/html", pages, same),
        ("a picture", "image/png", "image/png", pictures, lambda one, other: pixels(one) == pixels(other)),
    ):
        subprocess.run(["wl-copy", "-t", kind], input=data, timeout=10, check=True)
        time.sleep(0.5)
        got = there(f"timeout 10 xclip -o -selection clipboard -t {target}")
        assert equal(got, data), f"{name} to the host: {len(got)} of {len(data)} bytes, {got[:60]}"
        with open("/share/data", "wb") as file:
            file.write(back)
        # Wayland gives the clipboard only to who has had a click or a key since then.
        screen.keys("Shift_L")
        if equal is same and "text" in name:
            there(f"xclip -selection clipboard -t {target} -i /share/data > /dev/null 2>&1")
        else:  # Smithay 0.7.1 never gets these from X11 apps. docs/architecture.md says so.
            there(f"wl-copy -t {kind} < /share/data > /dev/null 2>&1")
        time.sleep(0.5)
        got = subprocess.run(["wl-paste", "-n", "-t", kind], capture_output=True, timeout=10).stdout
        assert equal(got, back), f"{name} from the host: {len(got)} bytes, {got[:60]}"
        passed(f"{name} can be copied both ways")

    # The grip of dev/desk is just outside of the window.
    screen.drag(x + w + 2, y + h // 2, x + w + 122, y + h // 2)
    wide = screen.wait_for(lambda one: one[0][3] > w + 90, "the terminal is wider")[0]
    time.sleep(1)
    assert screen.shape()[0] >= wide[3] - 2, f"{screen.shape()} of {wide} shows"
    passed("a window is resized at its edge")

    there("python3 /e2e/minimize.py")
    screen.wait_for(lambda one: not one, "the app has minimized its window")
    there("python3 /e2e/minimize.py back")
    screen.wait_for(titled("Runner"), "the app has brought its window back")
    white = screen.count((255, 255, 255))
    assert white is None or white > 100_000, white
    passed("an app can minimize its window and bring it back")
    run("close", "box", app.id, "--yes")
    app.end()

    app = Shown("launch", "box", "org.gnome.TextEditor")
    _, x, y, w, h = screen.wait_for(lambda one: len(one) == 1, "the text editor shows")[0]
    time.sleep(1)
    screen.drag(x + w // 4, y + 24, x + w // 4 + 150, y + 24 + 90)
    moved = screen.windows()[0]
    # A drag starts one way to the host and back late.
    assert abs(moved[1] - x - 150) < 35 and abs(moved[2] - y - 90) < 35, f"moved from {x, y} to {moved}"
    screen.shot("0-moved")
    screen.drag(moved[1] + w // 4, moved[2] + 24, 0, 450)
    screen.wait_for(lambda one: one[0][1:] == (0, 0, 700, 900), "the text editor is on the left half")
    screen.shot("1-snapped")
    passed("a window is dragged and snapped by the header bar of its app")
    run("close", "box", app.id, "--yes")
    app.end()

    app = Shown("launch", "box", "game-wayland")
    _, x, y, w, h = screen.wait_for(titled("Game"), "the game shows")[0]
    screen.click(x + w // 2, y + h // 2)
    for step in range(200):
        screen.nudge(6 if step < 190 else 0, 0)
        time.sleep(0.01)
    screen.shot("2-moving")
    screen.keys("p")
    time.sleep(1.5)
    screen.shot("3-resting")
    if picture := screen.picture():
        width, data = picture
        top, bottom = y + h // 2 - 100, y + h // 2 + 100
        colors = collections.Counter()
        for row in range(top, bottom):
            line = data[(row * width + x + 20) * 4 : (row * width + x + w - 20) * 4]
            colors.update(zip(line[2::4], line[1::4], line[0::4]))
        close = lambda one, other: all(abs(a - b) < 8 for a, b in zip(one, other))
        right = sum(count for color, count in colors.items() if close(color, (30, 60, 30)) or close(color, (250, 220, 60)))
        # Where the two meet, video mixes them.
        assert right > 0.97 * colors.total(), (right, colors.most_common(8))
        passed("the last picture of a game stays, and has its colors")
    run("close", "box", app.id, "--yes")
    app.end()

    subprocess.Popen([sys.executable, "/e2e/plain.py", "wayland-plain", "wayland-7"])
    while not os.path.exists(os.environ["XDG_RUNTIME_DIR"] + "/wayland-plain"):
        time.sleep(0.05)
    os.environ["WAYLAND_DISPLAY"] = "wayland-plain"
    app = Shown("launch", "box", "debian-xterm")
    _, x, y, w, h = screen.wait_for(lambda one: len(one) == 1, "the terminal shows")[0]
    time.sleep(1)
    screen.shot("4-own-title-bar")
    screen.drag(x + w // 3, y + 15, x + w // 3 + 150, y + 15 + 90)
    moved = screen.windows()[0]
    # A drag starts one way to the host and back late.
    assert abs(moved[1] - x - 150) < 35 and abs(moved[2] - y - 90) < 35, f"moved from {x, y} to {moved}"
    screen.drag(moved[1] + w // 3, moved[2] + 15, 0, 450)
    screen.wait_for(lambda one: one[0][1:] == (0, 0, 700, 900), "the terminal is on the left half")
    screen.shot("5-own-title-bar-snapped")
    passed("without title bars of the desktop, those of Roamer work")
    screen.click(700 - 20, 15)
    assert "has ended" in app.end()
    passed("the button of such a title bar closes the window")


def turned(name, key):
    """Presses a key, and returns how far the game has turned by then."""
    path = f"/share/turned-{name}"
    if os.path.exists(path):
        os.unlink(path)
    screen.keys(key)
    # A slow client may still be busy with what came before.
    end = time.time() + 20
    while not os.path.exists(path):
        assert time.time() < end, f"{name} did not get the key {key}"
        time.sleep(0.05)
    return int(open(path).read().split()[1])


def has_mouse(name):
    """Waits until the client reports every step of the mouse to the game."""
    if STREAM:  # There it locks the pointer in its window.
        time.sleep(1.5)
    else:
        has_screen(name)
    # Wine can drop what comes while SDL takes the pointer.
    screen.push(20, 0, 50)


def has_screen(name):
    """Waits until the game has the whole screen. Before that, the mouse stops at the edge."""
    is_window, is_desktop = titled(f"Game {name}"), titled("FreeRDP")

    def check(windows):
        screen.push(1, 0, 1)
        # The client for Windows may keep the game's window under its own large one.
        is_ready = is_desktop(windows) if WINDOWS else not is_window(windows)
        return is_ready and screen.count((30, 60, 30)) >= 380_000

    screen.wait_for(check, f"{name} has the screen", 20)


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
        has_mouse(name)
        before = turned(name, "a")
        # Several times as far as the screen is wide, and then back.
        screen.push(20, 0, 200)
        far = turned(name, "a")
        screen.push(-20, 0, 100)
        back = turned(name, "a")
        there, half_back = far - before, far - back
        # On a slow computer, Wine loses a few steps before Roamer hears of them.
        lost = 60 if WINDOWS else 0
        assert 4000 - lost <= there <= 4000 and 2000 - lost <= half_back <= 2000, (before, far, back)
        screen.shot(f"5-{name}-turning")
        ask("gpu")
        ask("encoder")
        ground, columns = screen.count((30, 60, 30)), screen.count((250, 220, 60))
        assert ground is None or ground > 380_000 and columns > 45_000, (ground, columns)
        passed(f"{name}: a game turns with the mouse, past the edge of the screen")
        game.end(signal.SIGINT)
        game = Shown("connect", "box", game.id)
        has_mouse(name)
        again = turned(name, "a")
        screen.push(20, 0, 100)
        way = turned(name, "a") - again
        assert 2000 - lost <= way <= 2000, way
        passed(f"{name}: the game still has the pointer after connecting again")
        turned(name, "Escape")
        is_window = titled(f"Game {name}")
        # FreeRDP for Windows loses what is typed while it changes its windows. The game's one
        # may be there all the time, but gets the keyboard only at the end.
        is_back = lambda windows: is_window(windows) and (not WINDOWS or f"Game {name}" in screen.keyboard())
        screen.wait_for(is_back, "the window is back")
        still = turned(name, "a")
        screen.push(3, 0, 20)
        assert turned(name, "a") == still
        passed(f"{name}: the game lets go, and its window is back")
        run("close", "box", game.id, "--yes")
        game.end()
        screen.wait_for(lambda w: len(w) == 0, "the game is gone")
    ask("nothing-left")


RUINED, GREEN, BLUE, YELLOW = (255, 0, 128), (16, 192, 16), (16, 16, 192), (192, 192, 16)


def sync():
    """Apps that say themselves when their buffers are finished and free."""
    run("pair", "127.0.0.1", "--name", "box", stdin=code)

    def told(name, seconds=20):
        path = f"/share/sync-{name}"
        end = time.time() + seconds
        while not os.path.exists(path):
            assert time.time() < end, f"the app does not get as far as {name}"
            time.sleep(0.02)
        assert (text := open(path).read()) == "ok", text

    def shows(color, part=0.9):
        """Whether this part of a window has this color."""
        assert (ruined := screen.count(RUINED)) < 100, f"{ruined} pixels that nobody may see"
        return screen.count(color) > 640 * 480 * part

    app = Shown("launch", "box", "sync-late")
    screen.wait_for(titled("Sync late"), "the app shows")
    told("waiting")
    while not os.path.exists("/share/sync-finished"):
        assert shows(GREEN) or os.path.exists("/share/sync-finished")
        time.sleep(0.02)
    screen.wait_for(lambda _: shows(BLUE), "the picture that was late", 1)
    told("finished")
    told("implicit")
    screen.wait_for(lambda _: shows(YELLOW), "a picture without explicit sync", 2)
    run("close", "box", app.id, "--yes")
    app.end()
    passed("a picture shows as soon as it is finished, and not before")

    app = Shown("launch", "box", "sync-never")
    screen.wait_for(titled("Sync other"), "the app shows")
    told("stuck")
    # The other one covers most of it.
    assert shows(GREEN, 0.08), screen.count(GREEN)
    ask("events")
    open("/share/sync-go", "w").close()
    told("closed")
    screen.wait_for(lambda windows: len(windows) == 1, "one window is closed")
    told("again")
    ask("events")
    run("close", "box", app.id, "--yes")
    app.end()
    passed("a picture that is never finished holds back only its window, and leaves nothing behind")

    app = Shown("launch", "box", "sync-release")
    screen.wait_for(titled("Sync release"), "the app shows")
    looks = 0
    while not os.path.exists("/share/sync-release"):
        shows(GREEN)
        looks += 1
    told("release")
    assert looks > 20, looks
    app.end()
    passed("nobody reads a buffer that was given back, and every buffer is given back")

    for name in ("wayland", "x11"):
        app = Shown("launch", "box", f"cube-{name}")
        screen.wait_for(lambda windows: windows, "the cube shows")
        first = screen.count((51, 51, 51))
        time.sleep(1)
        screen.shot(f"9-{name}")
        assert first > 50_000, first
        ask("explicit")
        run("close", "box", app.id, "--yes")
        app.end()
    passed("Vulkan and Xwayland sync explicitly")
    ask("nothing-left")


def background():
    """Several apps from one terminal, which is then closed."""
    run("pair", "127.0.0.1", "--name", "box", stdin=code)
    apps = ["org.xfce.mousepad", "debian-xterm", "org.gnome.TextEditor"]
    roamer = r"Z:\bin-win\roamer.exe" if WINDOWS else CLI[0]
    lines = [f"{roamer} launch -b box {app}" for app in apps]
    # In the end it waits, as a shell would.
    typed = ["wine", "cmd", "/c", " & ".join([*lines, "pause"])] if WINDOWS else ["sh", "-c", "; ".join([*lines, "cat"])]
    started = time.time()
    terminal = ShownInConsole.__new__(ShownInConsole)
    terminal.start(typed)
    while terminal.text.count("in the background") < 3:
        assert terminal.read(), terminal.text
    print(f"three apps after {time.time() - started:.1f} s", flush=True)
    ids = re.findall(r"runs in session (\w+)", terminal.text)
    assert len(ids) == 3, terminal.text
    screen.wait_for(lambda w: len(w) == 3, "three windows")
    os.write(terminal.console, b"\x03")
    terminal.process.wait(timeout=10)
    os.close(terminal.console)
    time.sleep(2)
    screen.wait_for(lambda w: len(w) == 3, "three windows without the terminal")
    screen.shot("6-background")
    passed("three apps start from one terminal, and stay when it is closed")

    def behind(what):
        return subprocess.run(["pgrep", "-af", what], capture_output=True, text=True).stdout

    def processes():
        columns = "pid,ppid,etimes,stat,wchan:24,args"
        return subprocess.run(["ps", "-ww", "-eo", columns], capture_output=True, text=True).stdout

    front = Shown("connect", "box", ids[0])
    end = time.time() + 10
    while behind(f"show-detached.*{ids[0]}"):
        assert time.time() < end, f"the first app is still in the background\n{processes()}"
        time.sleep(0.1)
    screen.wait_for(lambda w: len(w) == 3, "the first app, now shown by a terminal")
    front.end(signal.SIGINT)
    screen.wait_for(lambda w: len(w) == 2 and not titled("Mousepad")(w), "the other two")
    assert "in the background" in run("connect", "--background", "box", ids[0])
    screen.wait_for(titled("Mousepad"), "the first app again")
    passed("an app can come back to a terminal, and go to the background again")

    if WINDOWS:
        with open("/tmp/read.bat", "w") as script:
            script.write(f"@for /f \"delims=\" %%a in ('{roamer} connect -b box {ids[1]}') do @echo read %%a\n")
        subprocess.run(["wine", "cmd", "/c", r"Z:\tmp\read.bat"], stdin=subprocess.DEVNULL, timeout=20, **quiet)
        assert behind(f"show-detached.*{ids[1]}")
        passed("a script that reads the output does not wait for the app")
    else:
        desktop = "WAYLAND_DISPLAY" if STREAM else "DISPLAY"
        display = os.environ.pop(desktop)
        assert "could not show" in run("connect", "-b", "box", ids[1], ok=False)
        os.environ[desktop] = display
        passed("what goes wrong at the start is said in the terminal")
    for id in ids:
        run("close", "box", id, "--yes")
    screen.wait_for(lambda w: len(w) == 0, "nothing is shown")
    time.sleep(1)
    assert not behind("show-detached|args-from"), processes()
    passed("nothing stays in the background when the apps end")


def window():
    """The window of Roamer, for the apps of another computer."""
    gui = Gui()
    gui.click('role:button label:"Pair with a computer" id:pair-first')
    gui.wait("label:Address")
    gui.shot("7-pair")
    gui.fill("id:address", "127.0.0.1")
    gui.fill("id:code", "0000-0000")
    gui.click("label:Pair")
    gui.do("wait 1500")
    gui.shot("7-wrong-code")
    gui.fill("id:code", code)
    gui.do("key enter")
    gui.wait('label:"Launch Mousepad"')
    gui.shot("7-apps")
    passed("a computer is paired in the window, and its apps are listed")
    gui.click('label:"Launch Mousepad"')
    _, x, y, w, h = screen.wait_for(titled("Mousepad"), "the editor shows")[0]
    screen.click(x + w // 2, y + h // 3)
    screen.type("kept text")
    screen.wait_for(titled("*Untitled"), "typing marks the document as changed")
    gui.wait('label:"Disconnect Mousepad"')
    gui.shot("7-running")
    gui.click('label:"Disconnect Mousepad"')
    screen.wait_for(lambda w: len(w) == 0, "nothing is shown after disconnecting")
    gui.click('label:"Show Mousepad"')
    screen.wait_for(titled("*Untitled"), "the changed document is back")
    passed("an app starts, disconnects and comes back with its text")
    gui.fill("id:search", "xt")
    gui.wait('label:"Launch Tone"', gone=True)
    gui.click('label:"Launch XTerm"')
    screen.wait_for(lambda w: len(w) == 2, "two apps are shown")
    gui.shot("7-two-apps")
    gui.click('label:"End Mousepad"')
    gui.shot("7-end")
    gui.click("label:End within=dialog")
    screen.wait_for(lambda w: len(w) == 1, "the editor has ended")
    gui.wait('label:"End Mousepad"', gone=True)
    passed("the search finds an app, and ending another one asks first")
    gui.close()
    time.sleep(2)
    _, x, y, w, h = screen.wait_for(lambda w: len(w) == 1, "the terminal without the window of Roamer")[0]
    screen.shot("7-closed")
    assert gui.process.poll() is None
    passed("apps stay when the window is closed")
    first, gui = gui, Gui()
    gui.click('label:"Show XTerm"')
    assert first.process.wait(timeout=10) == 0
    gui.wait('label:"Disconnect XTerm"')
    _, x, y, w, h = screen.wait_for(lambda w: len(w) == 1, "the terminal again")[0]
    passed("another window takes them over, and the first program ends")
    gui.close()
    time.sleep(1)
    screen.click(x + w // 2, y + h // 2)
    screen.type("exit")
    screen.keys("Return")
    assert gui.process.wait(timeout=10) == 0
    passed("the program ends with the last app")
    gui = Gui()
    gui.wait('label:"Launch XTerm"')
    ask("stop")
    gui.wait('label:"Try again"', seconds=30)
    gui.shot("7-unreachable")
    gui.click("id:more")
    gui.click("label:FreeRDP")
    name = run("hosts").split()[0]
    assert run("backend", name).startswith("rdp:")
    gui.click("id:more")
    gui.shot("7-menu")
    gui.click('label:"Forget this computer…"')
    gui.click("label:Forget within=dialog")
    gui.wait("id:pair-first")
    assert "No host is paired" in run("hosts")
    passed("a host that is gone is reported, and can be forgotten")


# Stands in for systemd, which the container does not have.
SYSTEMCTL = """#!/bin/sh
agent="/bin-debug/roamer agent --state /tmp/own"
case $2 in
show)
	echo LoadState=loaded
	pgrep -f "$agent serve" >/dev/null && echo ActiveState=active || echo ActiveState=inactive ;;
start) $agent serve --listen 127.0.0.1:47601 >/tmp/own.log 2>&1 & sleep 1 ;;
stop) pkill -f "$agent serve"; sleep 1 ;;
esac
"""


# The same, but it does what the unit says, apart from the port.
SYSTEMCTL_WITH_UNITS = """#!/bin/sh
unit=$HOME/.config/systemd/user/roamer-agent.service
state=/tmp/systemd
mkdir -p $state
start() { $(cat $unit $unit.d/*.conf 2>/dev/null | sed -n "s|^ExecStart=%h|$HOME|p" | tail -n 1) --listen 127.0.0.1:47601 >/tmp/own.log 2>&1 & sleep 1; }
case $2 in
daemon-reload) if [ -e $unit ]; then touch $state/loaded; else rm -f $state/*; fi ;;
show)
	[ -e $state/loaded ] && echo LoadState=loaded || echo LoadState=not-found
	[ -e $state/enabled ] && echo UnitFileState=enabled || echo UnitFileState=disabled
	pgrep -f "roamer agent serve" >/dev/null && echo ActiveState=active || echo ActiveState=inactive ;;
enable) [ -e $state/loaded ] || { echo "no such unit" >&2; exit 1; }; touch $state/enabled; pgrep -f "roamer agent serve" >/dev/null || start ;;
disable) rm -f $state/enabled; pkill -f "roamer agent serve"; sleep 1 ;;
*) echo "unexpected: $*" >&2; exit 1 ;;
esac
"""


def unpack():
    """Puts a download into /tmp/download."""
    os.makedirs("/tmp/download/licenses")
    names = ["roamer", "roamer-compositor", "roamer-gui", "roamer-viewer"]
    for name in names:
        shutil.copy(f"/{'bin-host' if name == 'roamer-compositor' else 'bin-debug'}/{name}", "/tmp/download")
    with open("/tmp/download/licenses/ROAMER.txt", "w") as file:
        file.write("text")
    with open("/tmp/download/private", "w") as file:
        file.write("not a part of Roamer")
    return names


def setup():
    """The download sets itself up, for both roles, and removes itself again."""
    # The image keeps the real one for the other parts.
    home = os.environ["HOME"] = "/tmp/home"
    os.makedirs("/tmp/bin")
    with open("/tmp/bin/systemctl", "w") as file:
        file.write(SYSTEMCTL_WITH_UNITS)
    os.chmod("/tmp/bin/systemctl", 0o755)
    os.environ["PATH"] = f"/tmp/bin:{os.environ['PATH']}"
    names = unpack()
    bin, entry = f"{home}/.local/bin", f"{home}/.local/share/applications/roamer.desktop"
    unit = f"{home}/.config/systemd/user/roamer-agent.service"

    gui = Gui(program="/tmp/download/roamer-gui")
    gui.wait('role:button label:"Use apps from another computer"')
    gui.shot("9-first")
    gui.click('role:button label:"Use apps from another computer"')
    gui.wait("id:set-up-now")
    gui.shot("9-client")
    assert not os.path.exists(bin), "something changed without a click"
    gui.click("id:set-up-now")
    gui.wait("id:next")
    gui.shot("9-client-done")
    assert sorted(os.listdir(bin)) == names
    assert os.listdir(f"{home}/.local/share/doc/roamer") == ["ROAMER.txt"]
    assert f'Exec="{bin}/roamer-gui"' in open(entry).read()
    gui.click("id:next")
    gui.wait("id:address")
    gui.do("key escape")
    gui.wait("id:address", gone=True)
    passed("a download installs itself for the user after one click")

    # As after somebody has tidied up, or an interrupted update.
    os.unlink(f"{bin}/roamer-viewer")
    with open(f"{bin}/roamer", "w") as file:
        file.write("half")
    gui.wait("id:set-up-now")
    gui.click("id:set-up-now")
    gui.wait("id:next")
    assert open(f"{bin}/roamer", "rb").read() == open("/tmp/download/roamer", "rb").read()
    passed("doing it again repairs it")

    gui.click('label:"Set up Roamer"')
    gui.click('role:button label:"Let others use apps of this computer"')
    gui.wait("id:set-up-now")
    gui.shot("9-host")
    assert not os.path.exists(unit)
    gui.click("id:set-up-now")
    gui.wait("id:next")
    gui.shot("9-host-done")
    gui.click("id:next")
    gui.wait("label:Stop…")
    gui.shot("9-this-computer")
    listed = subprocess.run([f"{bin}/roamer", "agent", "apps"], capture_output=True, text=True, check=True).stdout
    assert "Roamer" in listed, listed
    passed("the agent runs as a service after one more click")

    setup = lambda role, *more: subprocess.run(["/tmp/download/roamer", *role, "setup", *more], capture_output=True, text=True)
    refused = setup([], "--undo", "--yes")
    assert refused.returncode and "Undo that first" in refused.stderr, refused
    assert "no terminal" in setup(["agent"], "--undo").stderr
    gui.click('label:"Set up Roamer"')
    gui.click('role:button label:"Let others use apps of this computer"')
    gui.click("id:undo")
    gui.shot("9-undo")
    gui.click('label:"Stop sharing" within=dialog')
    gui.wait("id:set-up-now")
    assert not os.path.exists(unit) and os.path.exists(f"{bin}/roamer")
    assert not os.path.exists("/tmp/state/roamer/agent")
    assert subprocess.run(["pgrep", "-f", "roamer agent serve"], **quiet).returncode == 1
    gui.click("label:Back")
    gui.click('role:button label:"Use apps from another computer"')
    gui.click("id:undo")
    gui.click("label:Remove within=dialog")
    gui.wait("id:set-up-now")
    assert not os.path.exists(entry) and not os.listdir(bin), os.listdir(bin)
    assert not os.path.exists(f"{home}/.local/share/doc/roamer")
    passed("both can be undone, and nothing is left but the paired computers")
    gui.close()

    for _ in range(2):
        done = setup(["agent"], "--yes")
        print(done.stdout, done.stderr, flush=True)
        assert done.returncode == 0 and os.path.exists(unit)
    with open(unit) as file:
        new_unit = file.read()
    done = setup(["agent"], "--undo", "--yes")
    assert done.returncode == 0 and not os.path.exists(unit), done
    done = setup([], "--undo", "--yes")
    assert done.returncode == 0 and not os.path.exists(entry), done
    passed("the commands do the same")

    old_agent, edited, state = f"{bin}/roamer-agent", f"{unit}.d/override.conf", "/tmp/state/roamer/agent"
    systemctl = lambda *what: subprocess.run(["systemctl", "--user", *what], check=True)

    def old_version():
        """As the version before has left it. There the agent was a program of its own."""
        for path, text in (
            (old_agent, '#!/bin/sh\nexec /tmp/download/roamer agent "$@"\n'),
            (unit, new_unit.replace("roamer agent serve", "roamer-agent serve")),
            (edited, "[Service]\nExecStart=\nExecStart=%h/.local/bin/roamer-agent serve --scale 150\n"),
        ):
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "w") as file:
                file.write(text)
        os.chmod(old_agent, 0o755)
        systemctl("daemon-reload")
        systemctl("enable", "--now", "roamer-agent.service")
        subprocess.run([old_agent, "publish", "roamer"], check=True)

    def kept():
        return [open(f"{state}/{name}").read() for name in ("identity.json", "published.json")]

    shutil.copy("/tmp/download/roamer", "/tmp/download/roamer-agent")
    # With its licences, as a setup leaves it.
    assert setup([], "--yes").returncode == 0
    old_version()
    before = kept()
    assert setup([], "--yes").returncode == 0
    assert os.path.exists(old_agent), "the service still needs it"
    done = setup(["agent"], "--yes")
    assert done.returncode == 0 and "This replaces the program roamer-agent" in done.stdout, done
    assert open(unit).read() == new_unit
    assert "ExecStart=%h/.local/bin/roamer agent serve --scale 150\n" in open(edited).read()
    assert not os.path.exists(old_agent) and os.path.exists("/tmp/download/roamer-agent")
    assert kept() == before
    systemctl("disable", "--now", "roamer-agent.service")
    systemctl("enable", "--now", "roamer-agent.service")
    running = subprocess.run(["pgrep", "-af", "agent serve"], capture_output=True, text=True).stdout
    assert f"{bin}/roamer agent serve --scale 150" in running, running
    assert "This replaces" not in setup(["agent"], "--yes").stdout
    passed("an old version is replaced, and keeps its key, its apps and its options")

    old_version()
    done = setup(["agent"], "--undo", "--yes")
    assert done.returncode == 0 and not os.path.exists(state), done
    assert not os.path.exists(unit) and not os.path.exists(old_agent)
    assert subprocess.run(["pgrep", "-f", "agent serve"], **quiet).returncode == 1
    shutil.copy("/tmp/download/roamer", old_agent)
    assert setup([], "--yes").returncode == 0
    assert not os.path.exists(old_agent), "nothing needs it on a client"
    passed("an old version can be undone, and a client loses it at the next setup")


def shortcut():
    """Apps of the host in the menu of the desktop, clicked there."""
    home = os.environ["HOME"] = "/tmp/home"
    unpack()
    entries = f"{home}/.local/share/applications"
    # What a desktop, a shell and a file of the menu could take for something else.
    box = r'''my "box" $HOME `id` %f \ 'x' --state=/evil'''
    editor, terminal = f"Mousepad ({box})", f"XTerm ({box})"
    run("pair", "127.0.0.1", "--name", box, stdin=code)

    def menu():
        done = subprocess.run([sys.executable, "/e2e/menu.py"], capture_output=True, text=True, check=True)
        return [name for name in json.loads(done.stdout) if box in name]

    def click(name):
        subprocess.run([sys.executable, "/e2e/menu.py", name], check=True)

    def windows_of_roamer():
        if WAYLAND:
            return [window for window in screen.windows() if window[0] == "Roamer"]
        found = subprocess.run(["xdotool", "search", "--onlyvisible", "--name", "^Roamer$"], capture_output=True, text=True)
        return found.stdout.split()

    def launched():
        found = subprocess.run(["pgrep", "-f", "roamer-gui launch"], capture_output=True, text=True)
        return found.stdout.split()

    def until(what, check, seconds=10):
        end = time.time() + seconds
        while not check():
            assert time.time() < end, what
            time.sleep(0.1)

    def only_apps():
        # If an app is slow, there was a small window until now.
        until("no window of Roamer", lambda: not windows_of_roamer())

    assert "set up" in run("shortcut", box, "org.xfce.mousepad", ok=False)
    subprocess.run(["/tmp/download/roamer", "setup", "--yes"], check=True)
    assert "does not publish" in run("shortcut", box, "debian-uxterm", ok=False)
    assert "--state" in run("--state", "/tmp/other", "shortcut", box, "org.xfce.mousepad", ok=False)
    assert menu() == []
    for _ in range(2):
        run("shortcut", box, "org.xfce.mousepad")
    assert menu() == [editor], menu()
    passed("an app is in the menu once, under its name and that of the host")

    click(editor)
    _, x, y, w, h = screen.wait_for(titled("Mousepad"), "the editor shows")[0]
    only_apps()
    screen.click(x + w // 2, y + h // 3)
    screen.type("kept text")
    screen.wait_for(titled("*Untitled"), "typing marks the document as changed")
    screen.shot("5-clicked")
    passed("a click on it shows the app and nothing else")
    [first] = launched()
    click(editor)
    until("the second one takes over", lambda: launched() and first not in launched())
    windows = screen.wait_for(titled("*Untitled"), "the changed document again")
    assert len(windows) == 1, windows
    only_apps()
    subprocess.run(["pkill", "-f", "roamer-gui launch"], check=True)
    screen.wait_for(lambda w: len(w) == 0, "nothing shows without the program")
    click(editor)
    screen.wait_for(titled("*Untitled"), "the changed document once more")
    passed("a click brings an app back that already runs, with its text")
    [id] = re.findall(r"^(\S+) +Mousepad", run("sessions", box), re.M)
    run("close", box, id, "--yes")
    until("the program ends with its app", lambda: not launched())
    passed("the program ends with the app")
    run("shortcut", box, "debian-xterm")
    click(terminal)
    click(terminal)
    screen.wait_for(lambda w: len(w) == 1, "the terminal")
    until("only one program is left", lambda: len(launched()) == 1)
    windows = screen.wait_for(lambda w: len(w) == 1, "the terminal after two clicks")
    only_apps()
    ids = re.findall(r"^(\S+) +XTerm", run("sessions", box), re.M)
    assert len(ids) == 1, ids
    run("close", box, ids[0], "--yes")
    until("the program ends", lambda: not launched())
    run("shortcut", "--remove", box, "debian-xterm")
    assert menu() == [editor]
    passed("two clicks at once show the app once")
    if WAYLAND:
        return  # The rest is about the window of Roamer, and the same with each viewer.

    gui = Gui()
    gui.wait('label:"Launch XTerm"')
    gui.shot("5-apps")
    gui.click('label:"More for XTerm"')
    gui.shot("5-add")
    gui.click('label:"Add to your menu"')
    until("it is in the menu", lambda: sorted(menu()) == [editor, terminal])
    gui.shot("5-added")
    gui.do("appearance dark")
    gui.click('label:"More for Mousepad"')
    gui.shot("5-dark")
    gui.click('label:"Remove from your menu"')
    gui.do("appearance light")
    until("it is not in the menu", lambda: menu() == [terminal])
    run("shortcut", "--remove", box, "org.xfce.mousepad")
    [file] = [name for name in os.listdir(entries) if name.startswith("roamer-app-")]
    with open(f"{entries}/{file}") as entry:
        kept = entry.read()
    print(kept, flush=True)
    os.unlink(f"{entries}/{file}")
    run("shortcut", "--remove", box, "debian-xterm")
    gui.close()
    assert gui.process.wait(timeout=10) == 0
    passed("the window adds and removes one, and one that is gone already is no error")

    launch = lambda app="debian-xterm": Gui("launch", "--", box, app)
    gui = launch("org.example.gone")
    gui.wait('label:Remove within=dialog')
    gui.shot("5-not-shared")
    gui.click("label:Remove within=dialog")
    gui.wait("label:Remove within=dialog", gone=True)
    gui.close()
    assert gui.process.wait(timeout=10) == 0
    passed("an app that the host does not share any more is explained")
    ask("stop")
    gui = launch()
    until("something says that it takes time", windows_of_roamer)
    gui.shot("5-waiting")
    # It ends before it could answer.
    gui.process.stdin.write("click label:Cancel\n")
    gui.process.stdin.flush()
    assert gui.process.wait(timeout=5) == 0
    gui = launch()
    # The connection gives up after 20 seconds. The small window has no such button.
    gui.wait("label:Cancel")
    gui.wait("label:Cancel", seconds=30, gone=True)
    gui.wait('label:"Try again"')
    gui.shot("5-unreachable")
    assert len(windows_of_roamer()) == 1
    gui.close()
    assert gui.process.wait(timeout=10) == 0
    passed("a host that is off is explained, and nobody has to wait for that")

    def restore():
        for name in (file, "other.desktop"):
            with open(f"{entries}/{name}", "w") as entry:
                entry.write(kept if name == file else "[Desktop Entry]\nType=Application\nName=Other\nExec=xterm\n")

    restore()
    assert menu() == [terminal]
    run("forget", box)
    assert menu() == []
    restore()
    gui = launch()
    gui.wait("label:Remove within=dialog")
    gui.shot("5-not-paired")
    gui.click("label:Remove within=dialog")
    until("it is not in the menu", lambda: menu() == [])
    gui.close()
    assert gui.process.wait(timeout=10) == 0
    passed("a host that is forgotten takes its apps along")
    restore()
    assert "of other computers" in subprocess.run(["/tmp/download/roamer", "setup", "--undo", "--yes"], capture_output=True, text=True, check=True).stdout
    assert os.listdir(entries) == ["other.desktop"], os.listdir(entries)
    passed("undoing the setup removes them, and nothing of others")


def shortcut_on_windows():
    """The same in the Start menu, for as long as Wine need not draw the window of Roamer."""
    home = "/tmp/wine/drive_c/users/root/AppData"
    menu = f"{home}/Roaming/Microsoft/Windows/Start Menu/Programs/Roamer Apps"
    os.makedirs("/tmp/download")
    for name in ("roamer", "roamer-gui", "roamer-viewer"):
        shutil.copy(f"/bin-win/{name}.exe", "/tmp/download")
    subprocess.run(["wine", "/tmp/download/roamer.exe", "setup", "--yes"], check=True, timeout=30, **quiet)
    assert os.path.exists(f"{home}/Local/Programs/Roamer/roamer-gui.exe")
    # Everything that a file and Windows allow in a name.
    box = "my box 'x' & --state=evil ^!"
    run("pair", "127.0.0.1", "--name", box, stdin=code)
    for _ in range(2):
        run("shortcut", box, "org.xfce.mousepad")
    assert os.listdir(menu) == [f"Mousepad ({box}).lnk"], os.listdir(menu)
    with open("/tmp/read.vbs", "w") as script:
        script.write(f'''Set s = CreateObject("WScript.Shell").CreateShortcut("Z:{menu}/Mousepad ({box}).lnk")
WScript.Echo s.TargetPath & "|" & s.Arguments
'''.replace("/", "\\"))
    said = wine_host.wine("cscript", "//nologo", "Z:\\tmp\\read.vbs")
    print(said, flush=True)
    assert f'''\\Programs\\Roamer\\roamer-gui.exe|launch -- "{box}" "org.xfce.mousepad"''' in said
    passed("an app is in the Start menu once, and the shortcut names only the host and the app")

    def click():
        subprocess.Popen(["wine", "start", "/unix", f"{menu}/Mousepad ({box}).lnk"], **quiet)

    click()
    _, x, y, w, h = screen.wait_for(titled("Mousepad"), "the editor shows", seconds=25)[0]
    screen.click(x + w // 2, y + h // 3)
    screen.type("kept text")
    screen.wait_for(titled("*Untitled"), "typing marks the document as changed")
    screen.shot("5-clicked")
    passed("a click on it shows the app")


def owner():
    """The window of Roamer, for this computer as a host."""
    os.makedirs("/tmp/bin")
    with open("/tmp/bin/systemctl", "w") as file:
        file.write(SYSTEMCTL)
    # The real one needs the libraries of the host.
    with open("/tmp/bin/roamer-compositor", "w") as file:
        file.write(r"""#!/bin/sh
case "$*" in *no-such*) wrong="no such option\tsettings" ;; esac
printf "vaapi\tIntel and AMD GPUs\t$wrong\nnvenc\tNVIDIA GPUs\tno driver\nx264\tThe CPU\t$wrong\n"
""")
    for name in ("systemctl", "roamer-compositor"):
        os.chmod(f"/tmp/bin/{name}", 0o755)
    apps = os.path.expanduser("~/.local/share/applications")
    os.makedirs(apps, exist_ok=True)
    for number in range(80):
        with open(f"{apps}/test{number}.desktop", "w") as file:
            file.write(f"[Desktop Entry]\nType=Application\nName=Test app {number}\nExec=xterm\n")
    me = open("/etc/hostname").read().strip()

    def published():
        listed = subprocess.run(["/bin-debug/roamer", "agent", "--state", "/tmp/own", "apps"], capture_output=True, text=True)
        return re.findall(r"^\* (\S+)  ", listed.stdout, re.M)

    # A computer without a single font. The window brings its own.
    with open("/tmp/fonts.conf", "w") as file:
        file.write("<fontconfig><dir>/tmp/no-fonts</dir></fontconfig>")

    gui = Gui("--this-computer", "--agent-state", "/tmp/own", PATH=f"/tmp/bin:{os.environ['PATH']}", FONTCONFIG_FILE="/tmp/fonts.conf")
    gui.click("label:Start")
    gui.wait("label:Stop…")
    first = gui.wait("role:switch")[0]
    name = first["label"]
    gui.click(f'label:"{name}"')
    gui.wait(f'label:"{name}"')
    end = time.time() + 5
    while len(published()) != 1:
        assert time.time() < end, published()
        time.sleep(0.1)
    gui.shot("8-published")
    passed("the agent starts, and an app is published")

    def encoder():
        return json.load(open("/tmp/own/encoder.json"))

    gui.wait('id:encoder label:"Automatic (VAAPI)"')
    gui.click("id:encoder")
    gui.shot("8-encoders")
    gui.click('label:"x264: The CPU"')
    gui.wait("id:encoder label:x264")
    assert encoder() == "x264"
    gui.click("id:encoder")
    gui.click('label:"Automatic (VAAPI)" role:menuitem')
    gui.wait('id:encoder label:"Automatic (VAAPI)"')
    assert encoder() is None

    def settings():
        return json.load(open("/tmp/own/encoder-settings.json"))

    gui.click("id:encoder-settings")
    gui.wait("id:qp")
    gui.wait("id:bitrate", gone=True)
    gui.shot("8-encoder-settings")
    gui.click("id:rate-control")
    gui.click('label:"Constant bitrate"')
    gui.wait("id:qp", gone=True)
    gui.fill("id:bitrate", "8000")
    gui.do("scroll 700 400 0 -400")
    gui.click("id:preset")
    gui.click("label:Slow")
    gui.fill("id:b-frames", "9")
    gui.wait('label:"it is a number from 0 to 4"')
    gui.shot("8-encoder-settings-wrong")
    assert settings()["b-frames"] == 0, settings()
    gui.fill("id:b-frames", "2")

    def stored(**wanted):
        end = time.time() + 5
        while (now := {name: settings()[name.replace("_", "-")] for name in wanted}) != wanted:
            assert time.time() < end, now
            time.sleep(0.1)

    stored(rate_control="constant", bitrate=8000, preset="slow", b_frames=2)
    told = run("agent", "--state", "/tmp/own", "--compositor", "/tmp/bin/roamer-compositor", "encoder", "--bitrate", "9000")
    assert re.search("--bitrate +9000 +changed from 20000", told) and re.search("--b-frames +2", told), told
    # The window looks every three seconds. Then its own change must keep that of the command.
    gui.do("wait 4000")
    gui.fill("id:b-frames", "1")
    stored(bitrate=9000, b_frames=1)
    told = run("agent", "--state", "/tmp/own", "--compositor", "/tmp/bin/roamer-compositor", "encoder", "--options", "no-such=1")
    assert "Not all settings work" in told, told
    gui.do("scroll 700 400 0 4000")
    gui.do("wait 4000")
    gui.shot("8-encoder-settings-refused")
    while not gui.all("id:reset-encoder"):
        gui.do("scroll 700 400 0 -200")
    gui.shot("8-encoder-settings-end")
    gui.click("id:reset-encoder")
    stored(options="", rate_control="quality", b_frames=0)
    gui.do("scroll 700 400 0 4000")
    gui.wait('id:encoder label:"Automatic (VAAPI)"')
    gui.click("id:encoder-settings")
    gui.wait("id:qp", gone=True)
    passed("the window and the command change how the encoder works")
    # As after a GPU was taken out.
    with open("/tmp/own/encoder.json", "w") as file:
        file.write('"nvenc"')
    gui.wait("id:encoder label:NVENC")
    gui.shot("8-encoder-missing")
    gui.click("id:encoder")
    gui.click('label:"VAAPI: Intel and AMD GPUs"')
    gui.wait("id:encoder label:VAAPI")
    passed("another encoder is chosen, and one that does not work is reported")

    gui.wait('id:snapping label:"The other computer\'s desktop"')
    gui.click("id:snapping")
    gui.shot("8-snapping")
    gui.click("label:Roamer")
    gui.wait("id:snapping label:Roamer")
    assert json.load(open("/tmp/own/snapping.json")) == "host"
    run("agent", "--state", "/tmp/own", "snapping", "client")
    gui.wait('id:snapping label:"The other computer\'s desktop"')
    passed("the window and the command choose who snaps windows")
    gui.click('label:"Get a pairing code"')
    shown = gui.wait("id:pairing-code")[0]["label"]
    gui.shot("8-code")
    run("pair", "127.0.0.1:47601", "--name", "own", stdin="0000-0000\n", ok=False)
    run("pair", "127.0.0.1:47601", "--name", "own", stdin=shown)
    gui.wait("id:pairing-code", gone=True)
    gui.shot("8-paired")
    gui.click("label:Done")
    assert published()[0] in run("apps", "own")
    gui.wait(f'label:"Remove {me}"')
    gui.shot("8-client")
    passed("another computer pairs with the code that the window shows")
    gui.click('label:"Get a pairing code"')
    gui.wait("id:pairing-code")
    for _ in range(3):
        run("pair", "127.0.0.1:47601", "--name", "other", stdin="0000-0000\n", ok=False)
    gui.wait('label:"New code"')
    gui.shot("8-over")
    gui.click('label:"New code"')
    gui.wait("id:pairing-code")
    gui.click("label:Done")
    passed("a code that was tried too often is replaced")
    gui.do("appearance dark")
    gui.shot("8-dark")
    gui.do("appearance light")
    gui.click(f'role:button label:"Remove {me}"')
    gui.click("label:Remove within=dialog")
    gui.wait(f'label:"Remove {me}"', gone=True)
    assert "not paired" in run("apps", "own", ok=False)
    gui.click('label:"This computer"')
    gui.click("role:button label:own")
    gui.wait('label:"Try again"')
    gui.shot("8-removed")
    gui.click('label:"This computer"')
    gui.click(f'label:"{name}"')
    end = time.time() + 5
    while published():
        assert time.time() < end, published()
        time.sleep(0.1)
    passed("a client is removed, and an app is unpublished")
    gui.click("label:Stop…")
    gui.click("label:Stop within=dialog")
    gui.wait("label:Start")
    gui.do("resize 680 420")
    gui.shot("8-small")
    passed("the agent stops")
    gui.close()
    assert gui.process.wait(timeout=10) == 0


try:
    {"background": background, "window": window, "owner": owner, "setup": setup, "shortcut": shortcut_on_windows if WINDOWS else shortcut, "use": use, "cut": cut, "share": share, "sound": sound, "play": play, "snap": snap, "corners": corners, "edges": edges, "icons": icons, "desk": desk, "refresh": refresh, "sync": sync}[PART]()
except BaseException:
    screen.shot("failed")
    ask("logs")
    for one in started:
        if WINDOWS:
            while select.select([one.console], [], [], 0)[0] and one.read():
                pass
            print(f"{one.id} has the exit status {one.process.poll()} and has said: {one.text}", flush=True)
        elif one.process.poll() not in (None, 0) and not one.process.stdout.closed:
            print(f"{one.id} ended with {one.process.returncode}: {one.end()}", flush=True)
    raise
print("ALL PASSED")
