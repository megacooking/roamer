"""Windows that snap to the edges of the screen: the parts snap, corners and edges of client.py."""
import signal, subprocess, sys, time

from Xlib import X, Xatom, Xutil, display
from Xlib.protocol import event

WIDTH, HEIGHT = 1400, 900
LEFT, RIGHT, WHOLE = (0, 0, 700, 900), (700, 0, 700, 900), (0, 0, WIDTH, HEIGHT)
FRAME = (0x3D, 0xAE, 0xE9)
PANEL = 40


def panel():
    """Shows a panel at the top of the screen, which takes room from the windows."""
    d = display.Display()
    root = d.screen().root
    window = root.create_window(0, 0, WIDTH, PANEL, 0, X.CopyFromParent, background_pixel=0x202020)
    atom = lambda name: d.intern_atom(name)
    dock = [atom("_NET_WM_WINDOW_TYPE_DOCK")]
    window.change_property(atom("_NET_WM_WINDOW_TYPE"), Xatom.ATOM, 32, dock)
    strut = [0, 0, PANEL, 0, 0, 0, 0, 0, 0, WIDTH - 1, 0, 0]
    window.change_property(atom("_NET_WM_STRUT_PARTIAL"), Xatom.CARDINAL, 32, strut)
    window.set_wm_normal_hints(flags=Xutil.USPosition)
    window.map()
    d.sync()
    time.sleep(0.5)
    return d


class Snap:
    def __init__(self, screen):
        self.screen = screen

    def place(self):
        return self.screen.windows()[0][1:]

    def press(self, dx=100):
        """Takes the window by its title bar."""
        x, y, _, _ = self.place()
        self.at = (x + dx, y + 15)
        for near in (9, 0):
            self.screen.point(self.at[0] - near, self.at[1])
            time.sleep(0.1)
        self.screen.button(True)
        time.sleep(0.05)

    def pull(self, to, seconds):
        start, steps = self.at, max(2, round(seconds * 100))
        for step in range(1, steps + 1):
            x, y = (round(a + (b - a) * step / steps) for a, b in zip(start, to))
            self.screen.point(x, y)
            time.sleep(0.01)
        self.at = tuple(min(max(at, 0), end - 1) for at, end in zip(to, (WIDTH, HEIGHT)))

    def ask(self, area):
        """Asks the window manager to put it there."""
        d = self.screen.d
        root = d.screen().root
        [active] = root.get_full_property(d.intern_atom("_NET_ACTIVE_WINDOW"), Xatom.WINDOW).value
        kind = d.intern_atom("_NET_MOVERESIZE_WINDOW")
        # All four values count, and the corner stays where it is said to be.
        data = (32, [0xF << 8 | 2 << 12 | X.NorthWestGravity, *area])
        ask = event.ClientMessage(window=active, client_type=kind, data=data)
        root.send_event(ask, event_mask=X.SubstructureRedirectMask | X.SubstructureNotifyMask)
        d.sync()

    def becomes(self, what, area):
        """It gets this place, and stays there."""
        check = area if callable(area) else area.__eq__
        end = time.time() + 5
        while not check(self.place()):
            assert time.time() < end, f"{what}: {self.place()}"
            time.sleep(0.1)
        # A late order would come within this time.
        time.sleep(1.4)
        assert check(self.place()), f"{what}, and then {self.place()}"
        if hasattr(self.screen, "shape"):
            shape, (_, _, width, height) = self.screen.shape(), self.place()
            assert shape[0] >= width and shape[1] >= height, f"{what}: {shape} of {self.place()} shows"

    def let_go(self, what, area):
        self.screen.button(False)
        self.becomes(what, area)

    def drag(self, what, to, area, seconds=0.4):
        self.press()
        self.pull(to, seconds)
        self.let_go(what, area)


def is_free(size, pointer, exact=5):
    """The window has its size back and is still under the pointer."""

    def check(at):
        x, y, w, h = at
        return (w, h) == size and x <= pointer[0] < x + w and abs(y + 15 - pointer[1]) < exact

    return check


def snap(screen, run, Shown, passed, code, ours):
    """`ours` says whether the host moves the windows, or the desktop does."""
    it = Snap(screen)
    run("pair", "127.0.0.1", "--name", "box", stdin=code)
    middle = (700, 300)
    for app in ("debian-xterm", "org.xfce.mousepad"):
        shown = Shown("launch", "box", app)
        size = screen.wait_for(lambda w: len(w) == 1, "the app shows")[0][3:]
        free = is_free(size, middle, 5 if ours else 20)
        time.sleep(1.5)
        it.drag("the left half", (-300, 450), LEFT)
        screen.shot(f"1-left-{app}")
        it.drag("off the left half", middle, free)
        screen.shot(f"2-off-{app}")
        it.drag("the right half", (1700, 450), RIGHT, 0.2)
        # As slowly as someone who takes care.
        it.press()
        for _ in range(12):
            it.at = (it.at[0], it.at[1] + 1)
            screen.point(*it.at)
            time.sleep(0.06)
        it.pull(middle, 0.3)
        it.let_go("off the right half, slowly", free)
        it.drag("the top edge", (700, -200), WHOLE)
        screen.shot(f"3-top-{app}")
        it.drag("off the top edge", middle, free)
        it.press()
        it.pull((-300, 450), 0.3)
        time.sleep(0.5)
        it.pull(middle, 0.3)
        it.let_go("to the edge and back in one go", free)
        passed(f"{app} snaps to the edges and gets its size back")
        if app == "org.xfce.mousepad":
            break
        run("close", "box", shown.id, "--yes")
        shown.end()
        screen.wait_for(lambda w: len(w) == 0, "the app is gone")
    it.drag("the left half again", (-300, 450), LEFT)
    screen.click(20, 50)
    menu = screen.wait_for(lambda w: len(w) == 2, "the File menu")
    menu = next(w for w in menu if w[1:] != LEFT)
    assert menu[1] < 40 and menu[2] < 90, menu
    screen.click(20, 50)
    screen.wait_for(lambda w: len(w) == 1, "the menu is gone")
    passed("a click in a snapped window arrives where it should")
    shown.end(signal.SIGINT)
    screen.wait_for(lambda w: len(w) == 0, "nothing is shown")
    shown = Shown("connect", "box", shown.id)
    if ours:
        screen.wait_for(lambda w: [at[1:] for at in w] == [LEFT], "it is back on the left half")
        time.sleep(1.5)
        it.drag("off after connecting again", middle, free)
        passed("a snapped window comes back snapped")
    else:  # In Wayland no app may choose its place.
        screen.wait_for(lambda w: [at[3:] for at in w] == [size], "it is back with its old size")
        passed("a window that was snapped comes back with its old size")
    run("close", "box", shown.id, "--yes")
    shown.end()


def corners(screen, run, Shown, passed, code):
    it = Snap(screen)
    run("pair", "127.0.0.1", "--name", "box", stdin=code)
    bar = panel()
    half = (HEIGHT - PANEL) // 2
    room = (0, PANEL, WIDTH, HEIGHT - PANEL)
    left = (0, PANEL, 700, HEIGHT - PANEL)
    middle = (700, 300)
    shown = Shown("launch", "box", "org.xfce.mousepad")
    size = screen.wait_for(lambda w: len(w) == 1, "the app shows")[0][3:]
    free = is_free(size, middle)
    time.sleep(1.5)

    # The frame that shows what will happen.
    it.press()
    it.pull((0, 450), 0.4)
    time.sleep(0.6)
    screen.shot("1-preview")
    pixels = screen.count(FRAME)
    expected = 5 * 2 * (left[2] + left[3])
    # The window lies in front of a part of it.
    assert expected // 2 < pixels < expected * 1.3, f"{pixels} pixels of a frame with {expected}"
    it.pull(middle, 0.3)
    time.sleep(0.4)
    assert screen.count(FRAME) < 300, "the frame is still there"
    it.let_go("away from the edge", free)
    passed("a frame shows where the window will go")

    it.drag("the top left quarter", (0, 0), (0, PANEL, 700, half))
    screen.shot("2-quarter")
    it.drag("the bottom right quarter", (1399, 899), (700, PANEL + half, 700, HEIGHT - PANEL - half))
    it.drag("the top edge under a panel", (700, 0), room)
    screen.shot("3-whole")
    it.drag("off the top edge", middle, free)
    passed("windows snap to quarters, and leave room for the panel")

    keys = lambda name, area: (screen.keys(f"Super_L+{name}"), it.becomes(f"Super and {name}", area))
    keys("Left", left)
    keys("Up", (0, PANEL, 700, half))
    keys("Down", left)
    keys("Right", (700, PANEL, 700, HEIGHT - PANEL))
    keys("Right", free)
    passed("the keyboard snaps a window")

    # The connection ends while the user holds the window at the edge.
    it.press()
    it.pull((0, 450), 0.3)
    time.sleep(0.3)
    shown.process.kill()
    screen.wait_for(lambda w: len(w) == 0, "nothing is shown")
    screen.button(False)
    assert screen.count(FRAME) < 300, "the frame is still there"
    shown = Shown("connect", "box", shown.id)
    screen.wait_for(lambda w: [at[3:] for at in w] == [size], "it is back with its size")
    time.sleep(1.5)
    it.drag("the left half", (0, 450), left)
    passed("a session can end in the middle of a drag")
    # Somebody takes the panel away.
    bar.close()
    it.becomes("the left half without a panel", LEFT)
    passed("a snapped window follows the room that there is")
    run("close", "box", shown.id, "--yes")
    shown.end()
    screen.wait_for(lambda w: len(w) == 0, "the app is gone")

    # Windows of a fixed size do not snap.
    shown = Shown("launch", "box", "game-wayland")
    size = screen.wait_for(lambda w: len(w) == 1, "the game shows")[0][3:]
    time.sleep(1.5)
    it.press()
    it.pull((0, 450), 0.3)
    time.sleep(0.4)
    assert screen.count(FRAME) < 300, "there is a frame for a window that cannot snap"
    it.let_go("a fixed size", lambda at: at[2:] == size and abs(at[0] + 100) < 5)
    passed("a window of a fixed size only moves")


def edges(screen, run, Shown, passed, code):
    """The client's window manager does the drag. Openbox never snaps a window, so the
    test asks it to put one at an edge, as another window manager would."""
    it = Snap(screen)
    run("pair", "127.0.0.1", "--name", "box", stdin=code)
    middle = (700, 300)
    shown = Shown("launch", "box", "org.xfce.mousepad")
    x, y, *size = screen.wait_for(lambda w: len(w) == 1, "the app shows")[0][1:]
    size, free = tuple(size), is_free(tuple(size), middle)
    time.sleep(1.5)
    it.press()
    it.pull((0, 450), 0.4)
    time.sleep(0.6)
    assert screen.count(FRAME) < 300, "the host shows where it would snap"
    # Openbox keeps a part of it on the screen.
    it.let_go("the left edge", lambda at: at[2:] == size and at[0] < 0)
    screen.shot("1-edge")
    it.drag("back", middle, free)
    screen.keys("Super_L+Left")
    it.becomes("Super and Left", free)
    passed("the host does not snap when the client is to do it")

    it.ask(LEFT)
    it.becomes("the left half", LEFT)
    screen.shot("2-half")
    it.drag("off the left half", middle, free)
    passed("a window that the client's window manager has snapped gets its size back")

    # Openbox stops again and again, as on a busy computer.
    pid = subprocess.run(["pgrep", "-x", "openbox"], capture_output=True, text=True, check=True).stdout.strip()
    slow = subprocess.Popen(["sh", "-c", f"while sleep 0.05; do kill -STOP {pid}; sleep 0.15; kill -CONT {pid}; done"])
    try:
        for at, to in enumerate([(400, 200), (900, 500), (300, 400), (700, 300)]):
            # xfreerdp3 begins the drag where the window manager has the window by then,
            # which can be some steps behind the pointer.
            it.drag(f"drag {at} with a slow window manager", to, is_free(size, to, 40), 0.3)
    finally:
        slow.kill()
        subprocess.run(["kill", "-CONT", pid], check=True)
    passed("a drag goes on with a slow window manager")
    run("close", "box", shown.id, "--yes")
    shown.end()
