"""Asks for what an X11 app asks for to minimize its window, or with "back", to show it again.
Runs in the terminal of runner.py, whose window it means."""
import ctypes, os, sys


class Message(ctypes.Structure):
    """XClientMessageEvent, with the padding of XEvent."""

    _fields_ = [
        ("type", ctypes.c_int),
        ("serial", ctypes.c_ulong),
        ("send_event", ctypes.c_int),
        ("display", ctypes.c_void_p),
        ("window", ctypes.c_ulong),
        ("message_type", ctypes.c_ulong),
        ("format", ctypes.c_int),
        ("data", ctypes.c_long * 5),
        ("padding", ctypes.c_long * 24),
    ]


CLIENT_MESSAGE, FOR_THE_DESKTOP = 33, 1 << 19 | 1 << 20
NORMAL, ICONIC = 1, 3
x11 = ctypes.CDLL("libX11.so.6")
x11.XOpenDisplay.restype = ctypes.c_void_p
x11.XDefaultRootWindow.restype = x11.XInternAtom.restype = ctypes.c_ulong
display = ctypes.c_void_p(x11.XOpenDisplay(None))
message = Message(type=CLIENT_MESSAGE, window=int(os.environ["WINDOWID"]), format=32)
message.message_type = x11.XInternAtom(display, b"WM_CHANGE_STATE", 0)
message.data[0] = NORMAL if "back" in sys.argv else ICONIC
root = ctypes.c_ulong(x11.XDefaultRootWindow(display))
x11.XSendEvent(display, root, 0, ctypes.c_long(FOR_THE_DESKTOP), ctypes.byref(message))
x11.XCloseDisplay(display)
