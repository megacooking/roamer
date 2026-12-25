"""The menu of a desktop: what GIO finds, which is the library behind the menus of GNOME and
Xfce and behind `gio launch`.

    python3 menu.py            prints the names
    python3 menu.py NAME       clicks on one
"""
import ctypes, json, sys
from ctypes import POINTER, Structure, byref, c_char_p, c_int, c_uint32, c_void_p


class List(Structure):
    pass


class Error(Structure):
    _fields_ = [("domain", c_uint32), ("code", c_int), ("message", c_char_p)]


List._fields_ = [("data", c_void_p), ("next", POINTER(List)), ("previous", c_void_p)]
gio = ctypes.CDLL("libgio-2.0.so.0")
gio.g_app_info_get_all.restype = POINTER(List)
gio.g_app_info_get_name.argtypes, gio.g_app_info_get_name.restype = [c_void_p], c_char_p
gio.g_app_info_launch.argtypes = [c_void_p, c_void_p, c_void_p, POINTER(POINTER(Error))]

entries, one = {}, gio.g_app_info_get_all()
while one:
    entries[gio.g_app_info_get_name(one.contents.data).decode()] = one.contents.data
    one = one.contents.next
if len(sys.argv) == 1:
    print(json.dumps(list(entries)))
else:
    error = POINTER(Error)()
    if not gio.g_app_info_launch(entries[sys.argv[1]], None, None, byref(error)):
        sys.exit(error.contents.message.decode())
