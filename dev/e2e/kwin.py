"""A real KWin with real input, for what depends on the window manager."""
import ctypes, glob, json, os, socket, struct, subprocess, time

from screen import Waiting, alike

LOG = "/share/kwin.log"


class Input:
    """KWin takes pointer and keys from the protocol org_kde_kwin_fake_input."""

    def __init__(self, path):
        self.s = socket.socket(socket.AF_UNIX)
        self.s.connect(path)
        self.send(1, 1, struct.pack("I", 2))  # get_registry
        self.send(1, 0, struct.pack("I", 3))  # sync
        data, names, messages = b"", {}, []
        while not any(at == 3 for at, _, _ in messages):
            data += self.s.recv(65536)
            messages = list(self.split(data))
        for at, code, body in messages:
            if (at, code) == (2, 0):
                number, length = struct.unpack_from("II", body)
                name = body[8 : 8 + length - 1].decode()
                names[name] = number, struct.unpack_from("I", body, 8 + (length + 3) // 4 * 4)[0]
        number, version = names["org_kde_kwin_fake_input"]
        name = self.string("org_kde_kwin_fake_input")
        self.send(2, 0, struct.pack("I", number) + name + struct.pack("II", min(version, 4), 4))
        self.send(4, 0, self.string("test") + self.string("test"))

    @staticmethod
    def string(text):
        raw = text.encode() + b"\0"
        return struct.pack("I", len(raw)) + raw.ljust((len(raw) + 3) // 4 * 4, b"\0")

    @staticmethod
    def split(data):
        while len(data) >= 8:
            at, size = struct.unpack_from("II", data)
            if len(data) < size >> 16:
                return
            yield at, size & 0xFFFF, data[8 : size >> 16]
            data = data[size >> 16 :]

    def send(self, at, code, body=b""):
        self.s.sendall(struct.pack("II", at, (len(body) + 8) << 16 | code) + body)

    def point(self, x, y):
        self.send(4, 9, struct.pack("ii", int(x * 256), int(y * 256)))

    def push(self, x, y):
        self.send(4, 1, struct.pack("ii", int(x * 256), int(y * 256)))

    def button(self, down, button=0x110):
        self.send(4, 2, struct.pack("II", button, down))

    def key(self, code, down):
        self.send(4, 10, struct.pack("II", code, down))


def hide_nvidia():
    """Its driver is not in the container, but KWin would take its GPU."""
    for vendor in glob.glob("/sys/class/drm/renderD*/device/vendor"):
        if open(vendor).read().strip() != "0x10de":
            continue
        os.makedirs("/tmp/none", exist_ok=True)
        device = os.path.realpath(os.path.dirname(vendor)) + "/drm"
        nodes = [("/dev/null", f"/dev/dri/{name}") for name in os.listdir(device)]
        for source, target in [("/tmp/none", device), *(node for node in nodes if os.path.exists(node[1]))]:
            bound = ctypes.CDLL(None, use_errno=True).mount(source.encode(), target.encode(), None, 4096, None)
            assert bound == 0, f"could not hide {target}"


def start(width, height):
    """Starts KWin without a screen, and returns its input. X11 programs that are
    started afterwards show their windows there."""
    hide_nvidia()
    script = "/tmp/in-kwin.sh"
    with open(script, "w") as file:
        file.write('#!/bin/sh\necho "$DISPLAY\n$XAUTHORITY" > /tmp/kwin.new\nmv /tmp/kwin.new /tmp/kwin\nexec sleep 1000\n')
    os.chmod(script, 0o755)
    os.environ.setdefault("XDG_RUNTIME_DIR", "/tmp")
    bus = subprocess.Popen(["dbus-daemon", "--session", "--nofork", "--print-address=1"], stdout=subprocess.PIPE, text=True)
    os.environ["DBUS_SESSION_BUS_ADDRESS"] = bus.stdout.readline().strip()
    size = ["--width", str(width), "--height", str(height)]
    subprocess.Popen(
        ["kwin_wayland", "--virtual", *size, "--xwayland", "--no-lockscreen", "--socket", "wayland-7", script],
        stdout=open(LOG, "w"), stderr=subprocess.STDOUT,
        env={
            **os.environ, "KWIN_WAYLAND_NO_PERMISSION_CHECKS": "1", "KWIN_SCREENSHOT_NO_PERMISSION_CHECKS": "1",
            "QT_LOGGING_RULES": "kwin_scripting.debug=true;js.debug=true;qml.debug=true", "QT_FORCE_STDERR_LOGGING": "1"})
    end = time.time() + 20
    while not os.path.exists("/tmp/kwin"):
        assert time.time() < end, "KWin does not start"
        time.sleep(0.1)
    os.environ["DISPLAY"], os.environ["XAUTHORITY"] = open("/tmp/kwin").read().split("\n")[:2]
    return Input(os.environ["XDG_RUNTIME_DIR"] + "/wayland-7")


# What a keyboard of the USA has, as in linux/input-event-codes.h.
ROWS = {2: "1234567890-=", 16: "qwertyuiop[]", 30: "asdfghjkl;'", 44: "zxcvbnm,./", 57: " "}
CODES = {character: first + at for first, row in ROWS.items() for at, character in enumerate(row)}
CODES |= {"Escape": 1, "Return": 28, "Control_L": 29, "Shift_L": 42, "Alt_L": 56}
LIST = """
var found = [];
for (const it of workspace.windowList()) {
    const frame = it.frameGeometry, inside = it.clientGeometry, picture = it.bufferGeometry;
    found.push([it.caption, it.resourceClass, it.minimized, it.active,
        frame.x, frame.y, frame.width, frame.height,
        picture.x, picture.y, picture.width, picture.height, inside.y - frame.y]);
}
print("WINDOWS " + JSON.stringify(found));
"""


class Plasma(Waiting):
    wine = False

    """Looks at Wayland windows, and uses them. Like Screen in screen.py."""

    def __init__(self, mouse):
        import dbus

        self.dbus, self.mouse, self.scripts = dbus, mouse, 0
        self.bus = dbus.SessionBus()

    def point(self, x, y):
        self.mouse.point(x, y)

    def arrive(self, x, y):
        pass

    def button(self, down):
        self.mouse.button(down)

    def script(self, code):
        """Runs it in KWin, and returns what it prints."""
        self.scripts += 1
        path = f"/tmp/script{self.scripts}.js"
        with open(path, "w") as file:
            file.write(code)
        start = os.path.getsize(LOG)
        kwin = self.dbus.Interface(self.bus.get_object("org.kde.KWin", "/Scripting"), "org.kde.kwin.Scripting")
        number = kwin.loadScript(path, path, signature="ss")
        script = self.bus.get_object("org.kde.KWin", f"/Scripting/Script{number}")
        self.dbus.Interface(script, "org.kde.kwin.Script").run()
        kwin.unloadScript(path)
        time.sleep(0.05)
        with open(LOG) as log:
            log.seek(start)
            return log.read()

    def all(self):
        """Every window, with its caption, class, whether it is minimized and active, its
        place with the frame, the place of the picture, and the height of the title bar."""
        lines = [line.split("WINDOWS ", 1)[1] for line in self.script(LIST).splitlines() if "WINDOWS " in line]
        return [one for one in json.loads(lines[-1]) if one[1] not in ("", "xwaylandvideobridge")]

    def windows(self):
        return [(one[0], *(round(it) for it in one[4:8])) for one in self.all() if not one[2]]

    def shape(self):
        """The picture and the title bar of the one app window."""
        [one] = [one for one in self.all() if not one[2]]
        return round(one[10]), round(one[11] + one[12])

    def key(self, code, down):
        self.mouse.key(code, down)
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
        self.mouse.point(x, y)
        time.sleep(0.1)
        for down in (True, False):
            self.mouse.button(down)
            time.sleep(0.05)
        time.sleep(0.3)

    def drag(self, x1, y1, x2, y2):
        self.mouse.point(x1, y1)
        time.sleep(0.2)
        self.mouse.button(True)
        for step in range(1, 21):
            time.sleep(0.02)
            self.mouse.point(x1 + (x2 - x1) * step / 20, y1 + (y2 - y1) * step / 20)
        time.sleep(0.2)
        self.mouse.button(False)
        time.sleep(0.5)

    def push(self, x, y, times):
        for _ in range(times):
            self.mouse.push(x, y)
            time.sleep(0.01)
        time.sleep(0.3)

    def picture(self):
        """The width of the screen, and its pixels as BGRA. Nothing without a GPU."""
        if not glob.glob("/dev/dri/renderD*"):
            return None
        name = "org.kde.KWin.ScreenShot2"
        shots = self.dbus.Interface(self.bus.get_object("org.kde.KWin", "/org/kde/KWin/ScreenShot2"), name)
        reader, writer = os.pipe()
        about = shots.CaptureWorkspace({}, self.dbus.types.UnixFd(writer))
        os.close(writer)
        with open(reader, "rb") as file:
            return int(about["stride"]) // 4, file.read()

    def count(self, color):
        picture = self.picture()
        return None if picture is None else alike(picture[1], color)

    def shot(self, name):
        if picture := self.picture():
            width, pixels = picture
            size = f"{width}x{len(pixels) // width // 4}"
            convert = ["convert", "-size", size, "-depth", "8", "bgra:-", "-alpha", "off", f"/share/{name}.png"]
            subprocess.run(convert, input=pixels, check=True)
