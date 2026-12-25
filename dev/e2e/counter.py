"""Counts its pictures, as fast as the desktop asks for them. Runs in the host container, in a session.

The number is in the picture, as `number` in dev/desk/src/state.rs reads it. The window is so small that
every computer draws and encodes it in no time.
"""
import ctypes, os, sys

os.environ["SDL_VIDEODRIVER"] = "wayland"
from sdl2 import *
from OpenGL.GL import *

CELL, BITS = 16, 24
SDL_Init(SDL_INIT_VIDEO)
width, height = CELL * (2 + BITS), CELL * 4
window = SDL_CreateWindow(b"Counter", 0, 0, width, height, SDL_WINDOW_OPENGL)
assert SDL_GL_CreateContext(window), SDL_GetError()
# A renderer of SDL would count the time itself.
SDL_GL_SetSwapInterval(1)
event, number = SDL_Event(), 0
while True:
    while SDL_PollEvent(ctypes.byref(event)):
        if event.type == SDL_QUIT:
            sys.exit()
    glDisable(GL_SCISSOR_TEST)
    glClearColor(0, 0, 0, 1)
    glClear(GL_COLOR_BUFFER_BIT)
    glEnable(GL_SCISSOR_TEST)
    glClearColor(1, 1, 1, 1)
    for cell, on in enumerate([1, 0, *(number >> bit & 1 for bit in reversed(range(BITS)))]):
        if on:
            glScissor(cell * CELL, height - CELL, CELL, CELL)
            glClear(GL_COLOR_BUFFER_BIT)
    SDL_GL_SwapWindow(window)
    number += 1
