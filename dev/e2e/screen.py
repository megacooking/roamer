"""Real input events and screenshots for the client container's X server."""
import collections, subprocess, time

from Xlib import X, XK, display, error
from Xlib.ext import shape, xtest  # shape adds its requests to windows


def alike(data, color):
    """How many of these pixels have about this color. Video changes colors a little."""
    pixels = zip(data[2::4], data[1::4], data[0::4])
    near = lambda pixel: all(abs(a - b) < 12 for a, b in zip(pixel, color))
    return sum(number for pixel, number in collections.Counter(pixels).items() if near(pixel))


class Waiting:
    def wait_for(self, check, what, seconds=12):
        """Waits until `check` holds and no window moves any more."""
        start = time.time()
        windows = before = error = None
        seen = []
        while time.time() < start + seconds:
            try:
                before, windows, error = windows, self.windows(), None
            except Exception as problem:  # A window can vanish while it is being looked at.
                windows, error = None, problem
            if windows is not None and windows == before and check(windows):
                return windows
            state = repr(error or windows)
            if not seen or seen[-1][1] != state:
                seen.append((f"{time.time() - start:.1f}", state))
            time.sleep(0.4)
        history = "\n".join(f"  after {at} s: {state}" for at, state in seen[-12:])
        raise AssertionError(f"{what}, but there was\n{history}")


def again(look):
    """Looks once more if a window was closed in the meantime."""

    def patient(self):
        while True:
            try:
                return look(self)
            except error.XError:
                pass

    return patient


class Screen(Waiting):
    def __init__(self, frames=False, wine=False):
        self.d, self.wine = display.Display(), wine
        # Whether the window manager draws the title bars, and they count.
        self.frames = frames

    def key(self, code, down):
        xtest.fake_input(self.d, X.KeyPress if down else X.KeyRelease, code)
        self.d.sync()
        time.sleep(0.02)

    def code(self, keysym):
        code = self.d.keysym_to_keycode(keysym)
        return code, self.d.keycode_to_keysym(code, 0) != keysym

    def keys(self, combination):
        codes = [self.code(XK.string_to_keysym(name))[0] for name in combination.split("+")]
        for code in codes:
            self.key(code, True)
        for code in reversed(codes):
            self.key(code, False)
        time.sleep(0.3)

    def type(self, text):
        shift = self.code(XK.XK_Shift_L)[0]
        for character in text:
            code, shifted = self.code(ord(character))
            if shifted:
                self.key(shift, True)
            self.key(code, True)
            self.key(code, False)
            if shifted:
                self.key(shift, False)
        time.sleep(0.3)

    def point(self, x, y):
        xtest.fake_input(self.d, X.MotionNotify, x=x, y=y)
        self.d.sync()

    def arrive(self, x, y):
        """Ends a drag as slowly as a hand does. SDL ignores a mouse that is where it was
        in the window, and Wine does not say that the window has moved, as Windows does.
        So a step can get lost there."""
        width = self.d.screen().width_in_pixels
        x = min(max(x, 0), width - 1)
        inwards = 1 if x < width // 2 else -1
        for rest in (3, 2, 1, 0) if self.wine else ():
            self.point(x + rest * inwards, y)
            time.sleep(0.03)

    def button(self, down):
        xtest.fake_input(self.d, X.ButtonPress if down else X.ButtonRelease, 1)
        self.d.sync()

    def click(self, x, y):
        xtest.fake_input(self.d, X.MotionNotify, x=x, y=y)
        self.d.sync()
        time.sleep(0.1)
        for event in (X.ButtonPress, X.ButtonRelease):
            xtest.fake_input(self.d, event, 1)
            self.d.sync()
            time.sleep(0.05)
        time.sleep(0.3)

    def drag(self, x1, y1, x2, y2):
        xtest.fake_input(self.d, X.MotionNotify, x=x1, y=y1)
        self.d.sync()
        time.sleep(0.2)
        xtest.fake_input(self.d, X.ButtonPress, 1)
        for step in range(1, 21):
            x, y = x1 + (x2 - x1) * step // 20, y1 + (y2 - y1) * step // 20
            xtest.fake_input(self.d, X.MotionNotify, x=x, y=y)
            self.d.sync()
            time.sleep(0.02)
        self.arrive(x2, y2)
        time.sleep(0.2)
        xtest.fake_input(self.d, X.ButtonRelease, 1)
        self.d.sync()
        time.sleep(0.5)

    def push(self, x, y, times):
        """Moves the mouse itself, wherever the pointer is."""
        for _ in range(times):
            xtest.fake_input(self.d, X.MotionNotify, detail=1, x=x, y=y)
            self.d.sync()
            time.sleep(0.01)
        time.sleep(0.3)

    def count(self, color):
        root = self.d.screen().root
        size = root.get_geometry()
        data = root.get_image(0, 0, size.width, size.height, X.ZPixmap, 0xFFFFFF).data
        return alike(data, color)

    @again
    def icons(self):
        """For the title of each window: the red, green, blue and opacity of its icon in each size."""
        name, title, kind = map(self.d.get_atom, ("_NET_WM_ICON", "_NET_WM_NAME", "_NET_CLIENT_LIST"))
        listed = self.d.screen().root.get_full_property(kind, X.AnyPropertyType)
        found = {}
        for window in map(lambda number: self.d.create_resource_object("window", number), listed.value if listed else []):
            numbers = window.get_full_property(name, X.AnyPropertyType)
            numbers = list(numbers.value) if numbers else []
            sizes = {}
            while numbers:
                (width, height), numbers = numbers[:2], numbers[2:]
                pixels, numbers = numbers[:width * height], numbers[width * height:]
                sizes[width] = [(one >> 16 & 255, one >> 8 & 255, one & 255, one >> 24 & 255) for one in pixels]
            called = window.get_full_property(title, X.AnyPropertyType)
            found[(called.value if called else b"").decode()] = sizes
        return found

    @again
    def windows(self):
        """The visible app windows, as (title, x, y, width, height)."""
        found = []

        def walk(window, frame=None):
            for child in window.query_tree().children:
                size, name = child.get_geometry(), child.get_wm_class()
                if name and name[0] in ("RAIL", "sdl-freerdp.exe", "roamer-viewer.exe") and size.width > 1:
                    if child.get_attributes().map_state == X.IsViewable:
                        shown = frame if self.frames and frame else child
                        size = shown.get_geometry()
                        at = shown.translate_coords(self.d.screen().root, 0, 0)
                        name = child.get_full_property(self.d.intern_atom("_NET_WM_NAME"), 0)
                        title = name.value.decode() if name else child.get_wm_name()
                        # FreeRDP measures each monitor on Windows with one of these.
                        if not title.startswith("SdlWindow::query"):
                            found.append((title, -at.x, -at.y, size.width, size.height))
                walk(child, frame or child)

        walk(self.d.screen().root)
        return found

    @again
    def keyboard(self):
        """The title of the window that gets what is typed."""
        window = self.d.get_input_focus().focus
        return "" if isinstance(window, int) else window.get_wm_name() or ""

    @again
    def shape(self):
        """How much of the one app window xfreerdp3 shows."""
        found = []

        def walk(window):
            for child in window.query_tree().children:
                name = child.get_wm_class()
                if name and name[0] == "RAIL" and child.get_attributes().map_state == X.IsViewable:
                    area = child.shape_query_extents()
                    found.append((area.bounding_shape_extents_width, area.bounding_shape_extents_height))
                walk(child)

        walk(self.d.screen().root)
        return max(found, default=None)

    def shot(self, name):
        subprocess.run(["import", "-window", "root", f"/share/{name}.png"], check=True)
