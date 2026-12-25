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
    def __init__(self, screen, border=0):
        self.screen, self.border = screen, border

    def place(self):
        # The frame that shows where it will go has no title.
        windows = self.screen.windows()
        shown = [one for one in windows if one[0]]
        assert len(shown) == 1, f"not one window: {windows}"
        return self.inside(shown[0])

    def inside(self, window):
        """Its place without the border around it that Windows does not show."""
        _, x, y, width, height = window
        if (x, y, width, height) == WHOLE:  # It has none then.
            return WHOLE
        return x + self.border, y, width - 2 * self.border, height - self.border

    def press(self, dx=100):
        """Takes the window by its title bar."""
        x, y, _, _ = self.place()
        self.at = (x + dx, y + 15)
        for near in (9, 0):
            self.screen.point(self.at[0] - near, self.at[1])
            time.sleep(0.1)
        self.screen.button(True)
        time.sleep(0.05)

    def creep(self, steps=12):
        """Goes on as slowly as someone who takes care."""
        for _ in range(steps):
            self.at = (self.at[0], self.at[1] + 1)
            self.screen.point(*self.at)
            time.sleep(0.06)

    def pull(self, to, seconds):
        start, steps = self.at, max(2, round(seconds * 100))
        for step in range(1, steps + 1):
            x, y = (round(a + (b - a) * step / steps) for a, b in zip(start, to))
            self.screen.point(x, y)
            time.sleep(0.01)
        self.screen.arrive(*to)
        self.at = tuple(min(max(at, 0), end - 1) for at, end in zip(to, (WIDTH, HEIGHT)))

    def ask(self, area):
        """Asks the window manager to put it there."""
        x, y, width, height = area
        area = x - self.border, y, width + 2 * self.border, height + self.border
        d = self.screen.d
        root = d.screen().root
        [active] = root.get_full_property(d.intern_atom("_NET_ACTIVE_WINDOW"), Xatom.WINDOW).value
        kind = d.intern_atom("_NET_MOVERESIZE_WINDOW")
        # All four values count, and the corner stays where it is said to be.
        data = (32, [0xF << 8 | 2 << 12 | X.NorthWestGravity, *(it & 0xFFFFFFFF for it in area)])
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
        if shape := self.screen.shape():
            _, _, width, height = self.place()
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


def snap(it, run, Shown, passed, code, ours):
    """`ours` says whether the host moves the windows, or the desktop does."""
    screen = it.screen
    run("pair", "127.0.0.1", "--name", "box", stdin=code)
    middle = (700, 300)
    for app in ("debian-xterm", "org.xfce.mousepad"):
        shown = Shown("launch", "box", app)
        screen.wait_for(lambda w: len(w) == 1, "the app shows")
        size = it.place()[2:]
        free = is_free(size, middle, 5 if ours else 20)
        time.sleep(1.5)
        it.drag("the left half", (-300, 450), LEFT)
        screen.shot(f"1-left-{app}")
        it.drag("off the left half", middle, free)
        screen.shot(f"2-off-{app}")
        it.drag("the right half", (1700, 450), RIGHT, 0.2)
        it.press()
        it.creep()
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
    menu = next(w for w in menu if it.inside(w) != LEFT)
    assert menu[1] < 40 and menu[2] < 90, menu
    screen.click(20, 50)
    screen.wait_for(lambda w: len(w) == 1, "the menu is gone")
    passed("a click in a snapped window arrives where it should")
    shown.end(signal.SIGINT)
    screen.wait_for(lambda w: len(w) == 0, "nothing is shown")
    shown = Shown("connect", "box", shown.id)
    if ours:
        # Openbox pushes a new window of Wine up by the border at its bottom.
        back = lambda at: at[:3] == LEFT[:3] and LEFT[3] - it.border <= at[3] <= LEFT[3]
        screen.wait_for(lambda w: [back(it.inside(at)) for at in w] == [True], "it is back on the left half")
        time.sleep(1.5)
        it.drag("off after connecting again", middle, free)
        passed("a snapped window comes back snapped")
    else:  # In Wayland no app may choose its place.
        screen.wait_for(lambda w: [it.inside(at)[2:] for at in w] == [size], "it is back with its old size")
        passed("a window that was snapped comes back with its old size")
    run("close", "box", shown.id, "--yes")
    shown.end()


def corners(it, run, Shown, passed, code, rdp):
    screen = it.screen
    has_manager = not (rdp and screen.wine)
    if not has_manager:
        # The client for Windows makes a window 3 pixels higher for a moment with every
        # step. Then Openbox pushes it back onto the screen, which nothing does in Windows.
        subprocess.run(["pkill", "-x", "openbox"], check=True)
    run("pair", "127.0.0.1", "--name", "box", stdin=code)
    # Wine says that there is no panel.
    bar, top = (None, 0) if screen.wine else (panel(), PANEL)
    half = (HEIGHT - top) // 2
    room = (0, top, WIDTH, HEIGHT - top)
    left = (0, top, 700, HEIGHT - top)
    middle = (700, 300)
    shown = Shown("launch", "box", "org.xfce.mousepad")
    screen.wait_for(lambda w: len(w) == 1, "the app shows")
    size = it.place()[2:]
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

    it.drag("the top left quarter", (0, 0), (0, top, 700, half))
    screen.shot("2-quarter")
    it.drag("the bottom right quarter", (1399, 899), (700, top + half, 700, HEIGHT - top - half))
    if has_manager:  # Wine needs one to maximize a window.
        it.drag("the top edge under a panel", (700, 0), room)
        screen.shot("3-whole")
    it.drag("off the edges", middle, free)
    passed("windows snap to quarters, and leave room for the panel")

    keys = lambda name, area: (screen.keys(f"Super_L+{name}"), it.becomes(f"Super and {name}", area))
    keys("Left", left)
    keys("Up", (0, top, 700, half))
    keys("Down", left)
    keys("Right", (700, top, 700, HEIGHT - top))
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
    screen.wait_for(lambda w: [it.inside(at)[2:] for at in w] == [size], "it is back with its size")
    time.sleep(1.5)
    it.drag("the left half", (0, 450), left)
    passed("a session can end in the middle of a drag")
    if bar:
        # Somebody takes the panel away.
        bar.close()
        it.becomes("the left half without a panel", LEFT)
        passed("a snapped window follows the room that there is")
    run("close", "box", shown.id, "--yes")
    shown.end()
    screen.wait_for(lambda w: len(w) == 0, "the app is gone")

    # Windows of a fixed size do not snap.
    shown = Shown("launch", "box", "game-wayland")
    screen.wait_for(lambda w: len(w) == 1, "the game shows")
    size = it.place()[2:]
    time.sleep(1.5)
    it.press()
    it.pull((0, 450), 0.3)
    time.sleep(0.4)
    assert screen.count(FRAME) < 300, "there is a frame for a window that cannot snap"
    it.let_go("a fixed size", lambda at: at[2:] == size and abs(at[0] + 100) < 5)
    passed("a window of a fixed size only moves")


def edges(it, run, Shown, passed, code, rdp):
    """The client's window manager does the drag. Openbox never snaps a window, so the
    test asks it to put one at an edge, as another window manager would."""
    screen = it.screen
    run("pair", "127.0.0.1", "--name", "box", stdin=code)
    middle = (700, 300)
    shown = Shown("launch", "box", "org.xfce.mousepad")
    screen.wait_for(lambda w: len(w) == 1, "the app shows")
    size = it.place()[2:]
    free = is_free(size, middle)
    if screen.wine and not rdp:
        # The viewer keeps the pointer where it was in the window when the button went down.
        free = lambda at: is_free(size, middle)(at) and abs(at[0] + 100 - middle[0]) < 5

    def drag_back(what):
        if not rdp:
            return it.drag(what, middle, free)
        # FreeRDP for Windows takes hold of the window where the pointer is when it hears of the
        # drag. A pointer that is fast by then stays ahead of the window by a step or two.
        # xfreerdp3 has to know after a second that the drag goes on, or the window jumps back.
        it.press()
        it.creep()
        end = time.time() + 5
        while it.place()[2:] != size:
            assert time.time() < end, f"{what}: {it.place()} before it moves"
            it.creep(1)
        it.creep(8)
        it.pull(middle, 0.4)
        it.let_go(what, free)

    time.sleep(1.5)
    it.press()
    it.pull((0, 450), 0.4)
    time.sleep(0.6)
    assert screen.count(FRAME) < 300, "the host shows where it would snap"
    # Openbox keeps a part of it on the screen.
    it.let_go("the left edge", lambda at: at[2:] == size and at[0] < 0)
    screen.shot("1-edge")
    drag_back("back")
    screen.keys("Super_L+Left")
    it.becomes("Super and Left", free)
    passed("the host does not snap when the client is to do it")
    if screen.wine and not rdp:
        # Windows itself gives a window its size back, and does not see what Openbox does.
        run("close", "box", shown.id, "--yes")
        return shown.end()

    it.ask(LEFT)
    it.becomes("the left half", LEFT)
    screen.shot("2-half")
    drag_back("off the left half")
    passed("a window that the client's window manager has snapped gets its size back")

    if screen.wine:
        run("close", "box", shown.id, "--yes")
        return shown.end()
    # Openbox stops again and again, as on a busy computer.
    pid = subprocess.run(["pgrep", "-x", "openbox"], capture_output=True, text=True, check=True).stdout.strip()
    slow = subprocess.Popen(["sh", "-c", f"while sleep 0.05; do kill -STOP {pid}; sleep 0.15; kill -CONT {pid}; done"])
    try:
        for at, to in enumerate([(400, 200), (900, 500), (300, 400), (700, 300)]):
            # xfreerdp3 begins the drag where the window manager has the window by then. That
            # is as far behind the pointer as this goes in 0.16 s. Every drag is twice as long.
            near = lambda at, to=to: at[2:] == size and max(abs(at[0] + 100 - to[0]), abs(at[1] + 15 - to[1])) < 160
            it.drag(f"drag {at} with a slow window manager", to, near, 0.3)
    finally:
        slow.kill()
        subprocess.run(["kill", "-CONT", pid], check=True)
    passed("a drag goes on with a slow window manager")
    run("close", "box", shown.id, "--yes")
    shown.end()
