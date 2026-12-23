"""The app for the sound test. Runs in the host container, in a session.

Plays a steady tone on the left through PulseAudio's interface, and a short
click every two seconds on the right through PipeWire's own.
"""
import array, math, subprocess, time, wave

RATE = 44100
SECONDS = 60


def write(name, left, right):
    samples = array.array("h")
    for i in range(RATE * 2):
        samples.append(int(left(i) * 16000))
        samples.append(int(right(i) * 16000))
    with wave.open(name, "wb") as file:
        file.setparams((2, 2, RATE, 0, "NONE", ""))
        file.writeframes(samples.tobytes() * (SECONDS // 2))


write("/tmp/tone.wav", lambda i: math.sin(2 * math.pi * 440 * i / RATE), lambda i: 0)
write("/tmp/click.wav", lambda i: 0, lambda i: math.sin(2 * math.pi * 1000 * i / RATE) if i < RATE // 20 else 0)
tone = subprocess.Popen(["paplay", "/tmp/tone.wav"])
started = time.time()
click = subprocess.Popen(["pw-play", "/tmp/click.wav"])
with open("/share/click-started", "w") as file:
    file.write(str(started))
print("playing", flush=True)
click.wait()
