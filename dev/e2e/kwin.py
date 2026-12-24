"""A real KWin with real input, for what depends on the window manager."""
import os, socket, struct, subprocess, time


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


def start(width, height):
    """Starts KWin without a screen, and returns its input. X11 programs that are
    started afterwards show their windows there."""
    script = "/tmp/in-kwin.sh"
    with open(script, "w") as file:
        file.write('#!/bin/sh\necho "$DISPLAY\n$XAUTHORITY" > /tmp/kwin.new\nmv /tmp/kwin.new /tmp/kwin\nexec sleep 1000\n')
    os.chmod(script, 0o755)
    os.environ.setdefault("XDG_RUNTIME_DIR", "/tmp")
    size = ["--width", str(width), "--height", str(height)]
    subprocess.Popen(
        ["dbus-run-session", "kwin_wayland", "--virtual", *size, "--xwayland", "--no-lockscreen", "--socket", "wayland-7", script],
        stdout=open("/share/kwin.log", "w"), stderr=subprocess.STDOUT,
        env={**os.environ, "KWIN_WAYLAND_NO_PERMISSION_CHECKS": "1"})
    end = time.time() + 20
    while not os.path.exists("/tmp/kwin"):
        assert time.time() < end, "KWin does not start"
        time.sleep(0.1)
    os.environ["DISPLAY"], os.environ["XAUTHORITY"] = open("/tmp/kwin").read().split("\n")[:2]
    return Input(os.environ["XDG_RUNTIME_DIR"] + "/wayland-7")
