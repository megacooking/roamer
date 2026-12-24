"""A game that turns with the mouse. Runs in the host container, in a session.

    game.py wayland|x11

A click takes the pointer, Escape lets go of it, and P stops the pictures. Every key writes how far
the game has turned to /share/turned-NAME.
"""
import ctypes, os, sys, time

name = os.environ["SDL_VIDEODRIVER"] = sys.argv[1]
from sdl2 import *

SDL_Init(SDL_INIT_VIDEO)
window = SDL_CreateWindow(f"Game {name}".encode(), 0, 0, 800, 600, SDL_WINDOW_SHOWN)
renderer = SDL_CreateRenderer(window, -1, 0)
event = SDL_Event()
turned = keys = 0
paused = False
while True:
    while SDL_PollEvent(ctypes.byref(event)):
        if event.type == SDL_QUIT:
            sys.exit()
        if event.type == SDL_MOUSEMOTION and SDL_GetRelativeMouseMode():
            turned += event.motion.xrel
        if event.type == SDL_MOUSEBUTTONDOWN:
            SDL_SetRelativeMouseMode(1)
        if event.type == SDL_KEYDOWN:
            if event.key.keysym.sym == SDLK_ESCAPE:
                SDL_SetRelativeMouseMode(0)
            paused |= event.key.keysym.sym == SDLK_p
            keys += 1
            with open("/share/turned.new", "w") as file:
                file.write(f"{keys} {turned}")
            os.rename("/share/turned.new", f"/share/turned-{name}")
    if paused:
        time.sleep(0.005)
        continue
    SDL_SetRenderDrawColor(renderer, 30, 60, 30, 255)
    SDL_RenderClear(renderer)
    SDL_SetRenderDrawColor(renderer, 250, 220, 60, 255)
    for column in range(40):
        SDL_RenderFillRect(renderer, SDL_Rect((column * 120 - turned) % 4800 - 60, 200, 40, 200))
    SDL_RenderPresent(renderer)
    time.sleep(0.005)
