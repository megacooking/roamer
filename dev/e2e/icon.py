"""Windows with icons. Runs in the host container.

    icon.py files                 makes the entries and pictures for the part icons, in ~/.local/share
    icon.py all                   opens a window for each place that an icon can be from
    icon.py wayland|x11           a window that sets its icon itself, and a green one once /share/green exists
"""
import ctypes, os, struct, subprocess, sys, time, zlib

# The upper half is clear and red, and the lower half is blue that half shines through, and green.
CLEAR, RED, BLUE, GREEN, PURPLE = (0, 0, 0, 0), (255, 0, 0, 255), (0, 0, 255, 128), (0, 255, 0, 255), (128, 0, 128, 255)
SQUARES = CLEAR, RED, BLUE, GREEN


def picture(side, colors):
    """Rows of red, green, blue and opacity, with a color for each quarter."""
    half = side // 2
    return [b"".join(bytes(colors[(y >= half) * 2 + (x >= half)]) for x in range(side)) for y in range(side)]


def png(side, colors):
    chunk = lambda name, data: struct.pack(">I", len(data)) + name + data + struct.pack(">I", zlib.crc32(name + data))
    rows = b"".join(b"\0" + row for row in picture(side, colors))
    header = struct.pack(">IIBBBBB", side, side, 8, 6, 0, 0, 0)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header) + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b"")


def files():
    data = os.path.expanduser("~/.local/share")
    drawings = data + "/icons/hicolor/scalable/apps"
    os.makedirs(drawings)
    with open(drawings + "/drawn.svg", "w") as file:
        file.write("""<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 8 8"><path fill="#f00" d="M4 0h4v4H4z"/>
            <path fill="#00f" fill-opacity=".5" d="M0 4h4v4H0z"/><path fill="#0f0" d="M4 4h4v4H4z"/></svg>""")
    with open(data + "/purple.png", "wb") as file:
        file.write(png(128, [PURPLE] * 4))
    entry = lambda name, *lines: open(f"{data}/applications/{name}.desktop", "w").write(
        "\n".join(["[Desktop Entry]", "Type=Application", f"Name={name}", *lines, ""]))
    entry("drawn", "Exec=xterm", "Icon=drawn", "StartupWMClass=Drawn")
    entry("icons", "Exec=python3 /e2e/icon.py all", f"Icon={data}/purple.png")
    entry("no-icon", "Exec=xterm -class Nobody -T No-icon")


def app(kind):
    os.environ["SDL_VIDEODRIVER"] = kind
    from sdl2 import (SDL_INIT_VIDEO, SDL_PIXELFORMAT_RGBA32, SDL_QUIT, SDL_CreateRenderer,
                      SDL_CreateRGBSurfaceWithFormatFrom, SDL_CreateWindow, SDL_Event, SDL_Init, SDL_PollEvent,
                      SDL_RenderClear, SDL_RenderPresent, SDL_SetWindowIcon)

    def set_icon(colors):
        pixels = b"".join(picture(64, colors))
        SDL_SetWindowIcon(window, SDL_CreateRGBSurfaceWithFormatFrom(pixels, 64, 64, 32, 256, SDL_PIXELFORMAT_RGBA32))

    SDL_Init(SDL_INIT_VIDEO)
    window = SDL_CreateWindow(f"Icon-{kind}".encode(), 0, 0, 300, 200, 0)
    renderer = SDL_CreateRenderer(window, -1, 0)
    set_icon(SQUARES)
    event, is_green = SDL_Event(), False
    while True:
        while SDL_PollEvent(ctypes.byref(event)):
            if event.type == SDL_QUIT:
                sys.exit()
        if not is_green and os.path.exists("/share/green"):
            is_green = True
            set_icon([GREEN] * 4)
        SDL_RenderClear(renderer)
        SDL_RenderPresent(renderer)
        time.sleep(0.02)


if __name__ == "__main__":
    if sys.argv[1] == "files":
        files()
    elif sys.argv[1] == "all":
        small = ["-geometry", "30x8"]
        everything = [[sys.executable, __file__, "wayland"], [sys.executable, __file__, "x11"],
                      ["xterm", *small, "-class", "Drawn", "-T", "Icon-entry"],
                      ["xterm", *small, "-class", "Nobody", "-T", "Icon-app"]]
        for one in [subprocess.Popen(command) for command in everything]:
            one.wait()
    else:
        app(sys.argv[1])
