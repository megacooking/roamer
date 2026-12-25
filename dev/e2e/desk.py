"""A Wayland desktop with real input: dev/desk, which was written for these tests."""
import json, os, subprocess, time

from screen import Waiting, alike

# What a keyboard of the USA has, as in linux/input-event-codes.h.
ROWS = {2: "1234567890-=", 16: "qwertyuiop[]", 30: "asdfghjkl;'", 44: "zxcvbnm,./", 57: " "}
CODES = {character: first + at for first, row in ROWS.items() for at, character in enumerate(row)}
CODES |= {"Escape": 1, "Return": 28, "Control_L": 29, "Shift_L": 42, "Alt_L": 56}


class Desk(Waiting):
    """Looks at Wayland windows, and uses them. Like Screen in screen.py."""

    wine = False

    def __init__(self, width, height, socket="wayland-7", refresh=60):
        os.environ.setdefault("XDG_RUNTIME_DIR", "/tmp")
        program = ["/bin-host/roamer-test-desk", socket, str(width), str(height)]
        self.process = subprocess.Popen(program, stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        assert self.process.stdout.readline() == b"ready\n", "the desktop does not start"
        self.do("refresh", refresh)

    def say(self, *words):
        self.process.stdin.write((" ".join(map(str, words)) + "\n").encode())
        self.process.stdin.flush()
        return self.process.stdout.readline()

    def do(self, *words):
        answer = self.say(*words)
        assert answer == b"done\n", answer

    def point(self, x, y):
        self.do("point", x, y)

    def arrive(self, x, y):
        pass

    def button(self, down):
        self.do("button", 0x110, int(down))

    def all(self):
        """Every window: its title and app, whether it is minimized and active, its place
        with the title bar, the size of its picture, and the height of the title bar."""
        return json.loads(self.say("windows"))

    def icons(self):
        """For the title of each window: the red, green, blue and opacity of its icon in each
        size, or the name of its icon."""
        def straight(pixels):
            for blue, green, red, opacity in zip(*[iter(pixels)] * 4):
                yield tuple(min(255, color * 255 // max(1, opacity)) for color in (red, green, blue)) + (opacity,)

        return {title: name or {side: list(straight(pixels)) for side, pixels in pictures}
                for title, name, pictures in json.loads(self.say("icons"))}

    def windows(self):
        return [(title, *place) for title, _, minimized, _, place, _, _ in self.all() if not minimized]

    def shape(self):
        """The picture and the title bar of the one app window."""
        [(*_, (width, height), bar)] = [one for one in self.all() if not one[2]]
        return width, height + bar

    def key(self, code, down):
        self.do("key", code, int(down))
        time.sleep(0.02)

    def keys(self, combination):
        codes = [CODES[name] for name in combination.split("+")]
        for code in codes:
            self.key(code, True)
        for code in reversed(codes):
            self.key(code, False)
        time.sleep(0.3)

    def type(self, text):
        for character in text:
            self.key(CODES[character], True)
            self.key(CODES[character], False)
        time.sleep(0.3)

    def click(self, x, y):
        self.point(x, y)
        time.sleep(0.1)
        for down in (True, False):
            self.button(down)
            time.sleep(0.05)
        time.sleep(0.3)

    def drag(self, x1, y1, x2, y2):
        self.point(x1, y1)
        time.sleep(0.2)
        self.button(True)
        for step in range(1, 21):
            time.sleep(0.02)
            self.point(x1 + (x2 - x1) * step / 20, y1 + (y2 - y1) * step / 20)
        time.sleep(0.2)
        self.button(False)
        time.sleep(0.5)

    def nudge(self, x, y):
        """Moves the mouse itself, wherever the pointer is."""
        self.do("push", x, y)

    def push(self, x, y, times):
        for _ in range(times):
            self.nudge(x, y)
            time.sleep(0.01)
        time.sleep(0.3)

    def picture(self):
        """The width of the screen, and its pixels as BGRX."""
        width, height = map(int, self.say("picture").split())
        return width, self.process.stdout.read(width * height * 4)

    def count(self, color):
        return alike(self.picture()[1], color)

    def shot(self, name):
        width, pixels = self.picture()
        size = f"{width}x{len(pixels) // width // 4}"
        convert = ["convert", "-size", size, "-depth", "8", "bgra:-", "-alpha", "off", f"/share/{name}.png"]
        subprocess.run(convert, input=pixels, check=True)
