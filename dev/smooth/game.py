"""A game to measure with: grass, flowers and trees made of small squares, and a player who runs and looks around.

    game.py x11|wayland

Every picture has its number in the upper left corner, see `number` in dev/desk/src/state.rs. When each
was begun and given to the desktop goes to /share/drawn: number, both times in nanoseconds, and how
far the mouse has moved for it. With STILL=1 only the number changes.
"""
import ctypes, os, sys, time

os.environ["SDL_VIDEODRIVER"] = sys.argv[1]
from sdl2 import *
from OpenGL.GL import *

VERTEX = b"""#version 130
void main() { gl_Position = vec4(vec2(gl_VertexID % 2, gl_VertexID / 2) * 4.0 - 1.0, 0.0, 1.0); }
"""
FRAGMENT = b"""#version 130
uniform int number;
uniform float time;
uniform vec2 size;
out vec4 color;
float hash(vec2 at) { return fract(sin(dot(at, vec2(12.9898, 78.233))) * 43758.5453); }
// How much of a texture is left when its squares are smaller than the pixels.
float sharp(float distance) { return clamp(28.0 / distance, 0.0, 1.0); }
void main() {
    vec2 at = vec2(gl_FragCoord.x, size.y - gl_FragCoord.y);
    ivec2 cell = ivec2(at) / 16;
    if (cell.y == 0 && cell.x < 26) {
        bool on = cell.x < 2 ? cell.x == 0 : ((number >> (25 - cell.x)) & 1) == 1;
        color = vec4(vec3(on), 1.0);
        return;
    }
    float turn = 0.7 * sin(time * 1.3) + 0.15 * sin(time * 4.1);
    float nod = 0.12 * sin(time * 0.9) - 0.12;
    vec2 view = (at - size / 2.0) / size.y * vec2(1.6, -1.6);
    vec3 ray = vec3(view.x, view.y * cos(nod) + sin(nod), cos(nod) - view.y * sin(nod));
    ray.xz = mat2(cos(turn), -sin(turn), sin(turn), cos(turn)) * ray.xz;
    vec3 eye = vec3(0.4 * sin(time), 1.7 + 0.06 * sin(time * 9.0), time * 4.3);
    vec3 seen = mix(vec3(0.70, 0.82, 1.0), vec3(0.45, 0.62, 0.95), clamp(ray.y * 2.0, 0.0, 1.0));
    float nearest = 60.0;
    if (ray.y < 0.0) {
        float far = -eye.y / ray.y;
        if (far < nearest) {
            nearest = far;
            vec2 square = floor((eye + ray * far).xz * 16.0);
            float shade = mix(0.5, hash(square), sharp(far));
            seen = vec3(0.30, 0.48, 0.18) * (0.92 + 0.16 * shade);
            if (hash(floor(square / 5.0)) > 0.985) seen = mix(seen, vec3(0.95, 0.85, 0.2), sharp(far));
        }
    }
    // Rows of trees and high grass, one behind the other.
    float first = ceil(eye.z / 3.0);
    for (int row = 0; row < 9 && ray.z > 0.05; row++) {
        float z = (first + float(row)) * 3.0;
        float far = (z - eye.z) / ray.z;
        if (far > nearest || far < 0.3) continue;
        vec2 on = (eye + ray * far).xy;
        vec2 square = floor(on * 16.0);
        vec2 block = vec2(floor(on.x), z);
        bool is_tree = hash(vec2(floor(on.x / 3.0), z)) > 0.55;
        float shade = mix(0.5, hash(square + z), sharp(far));
        if (is_tree && on.y > 2.0 && on.y < 6.0 + 2.0 * hash(block) && shade > 0.07) {
            nearest = far; seen = vec3(0.20, 0.42, 0.12) * (0.82 + 0.25 * shade);
        } else if (is_tree && fract(on.x / 3.0) > 0.4 && fract(on.x / 3.0) < 0.6 && on.y > 0.0 && on.y <= 2.0) {
            nearest = far; seen = vec3(0.75, 0.73, 0.68) * (shade > 0.9 ? 0.4 : 0.85 + 0.15 * shade);
        } else if (on.y > 0.0 && on.y < 0.9 * hash(vec2(square.x, z)) && hash(block) > 0.7) {
            nearest = far; seen = vec3(0.32, 0.51, 0.19) * (0.88 + 0.24 * shade);
        }
    }
    color = vec4(mix(seen, vec3(0.70, 0.82, 1.0), smoothstep(25.0, 60.0, nearest) * 0.8), 1.0);
}
"""

SDL_Init(SDL_INIT_VIDEO)
window = SDL_CreateWindow(b"Smooth", 0, 0, 1920, 1080, SDL_WINDOW_OPENGL | SDL_WINDOW_FULLSCREEN_DESKTOP)
context = SDL_GL_CreateContext(window)
assert context, SDL_GetError()
SDL_GL_SetSwapInterval(int(os.environ.get("VSYNC", "1")))
program = glCreateProgram()
for kind, source in ((GL_VERTEX_SHADER, VERTEX), (GL_FRAGMENT_SHADER, FRAGMENT)):
    shader = glCreateShader(kind)
    glShaderSource(shader, source)
    glCompileShader(shader)
    assert glGetShaderiv(shader, GL_COMPILE_STATUS), glGetShaderInfoLog(shader)
    glAttachShader(program, shader)
glLinkProgram(program)
glUseProgram(program)
number_at, size_at, time_at = (glGetUniformLocation(program, name) for name in ("number", "size", "time"))
glBindVertexArray(glGenVertexArrays(1))
print(glGetString(GL_RENDERER).decode(), file=open("/share/renderer", "w"), flush=True)
drawn = open("/share/drawn", "w", 1 << 20)
event, width, height = SDL_Event(), ctypes.c_int(), ctypes.c_int()
number, held, start = 0, False, time.monotonic()
while True:
    begun = time.time_ns()
    moved, middle = 0, (width.value // 2, height.value // 2)
    while SDL_PollEvent(ctypes.byref(event)):
        if event.type == SDL_QUIT:
            sys.exit()
        if event.type == SDL_MOUSEBUTTONDOWN:
            # As Minecraft does it with GLFW: the pointer is hidden, stays inside, and goes
            # back into the middle once for each picture.
            held = True
            SDL_ShowCursor(0)
            SDL_SetWindowGrab(window, 1)
        # The jump back is not from the mouse.
        if event.type == SDL_MOUSEMOTION and (event.motion.x, event.motion.y) != middle:
            moved += abs(event.motion.xrel)
    if held and moved:
        SDL_WarpMouseInWindow(window, *middle)
    SDL_GL_GetDrawableSize(window, width, height)
    glViewport(0, 0, width.value, height.value)
    glUniform1i(number_at, number)
    glUniform1f(time_at, 0.0 if os.environ.get("STILL") else time.monotonic() - start)
    glUniform2f(size_at, width.value, height.value)
    glDrawArrays(GL_TRIANGLES, 0, 3)
    SDL_GL_SwapWindow(window)
    drawn.write(f"{number} {begun} {time.time_ns()} {moved}\n")
    if number % 60 == 0:
        drawn.flush()
    number += 1
