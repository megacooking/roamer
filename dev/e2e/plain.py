"""A desktop that draws no title bars, such as GNOME. Passes everything on between
apps and another Wayland desktop, but hides that this one can draw them.

    plain.py FROM TO
"""
import os, socket, struct, sys, threading

HIDDEN = b"zxdg_decoration_manager_v1\0"
folder = os.environ["XDG_RUNTIME_DIR"]


def without(data):
    """Drops the message that offers it. Returns what to send, and what is incomplete."""
    kept = b""
    while len(data) >= 8:
        size = struct.unpack_from("I", data, 4)[0] >> 16
        if len(data) < size:
            break
        if HIDDEN not in data[:size]:
            kept += data[:size]
        data = data[size:]
    return kept, data


def carry(source, target, change):
    rest = b""
    while True:
        data, files, _, _ = socket.recv_fds(source, 1 << 16, 28)
        if not data:
            break
        kept, rest = change(rest + data)
        # Files belong to the messages that come with them, and may not be late.
        if files and not kept:
            kept, rest = rest, b""
        if kept:
            sent = socket.send_fds(target, [kept], files)
            target.sendall(kept[sent:])
        for file in files:
            os.close(file)
    target.shutdown(socket.SHUT_WR)


server = socket.socket(socket.AF_UNIX)
server.bind(f"{folder}/{sys.argv[1]}")
server.listen()
while True:
    app, _ = server.accept()
    desktop = socket.socket(socket.AF_UNIX)
    desktop.connect(f"{folder}/{sys.argv[2]}")
    for one in ((app, desktop, lambda data: (data, b"")), (desktop, app, without)):
        threading.Thread(target=carry, args=one, daemon=True).start()
