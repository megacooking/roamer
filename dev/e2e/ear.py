"""Sound for the client container: a PipeWire without a sound card, and a way to
hear what is played on it."""
import array, os, subprocess, time

RATE = 44100
CONFIG = """
context.properties = { core.daemon = true, core.name = pipewire-0 }
context.spa-libs = { audio.convert.* = audioconvert/libspa-audioconvert, support.* = support/libspa-support }
context.modules = [
  { name = libpipewire-module-protocol-native }
  { name = libpipewire-module-metadata }
  { name = libpipewire-module-spa-node-factory }
  { name = libpipewire-module-client-node }
  { name = libpipewire-module-access }
  { name = libpipewire-module-adapter }
  { name = libpipewire-module-link-factory }
  { name = libpipewire-module-session-manager }
  { name = libpipewire-module-protocol-pulse, args = { server.address = [ "unix:native" ] } }
]
context.objects = [
  { factory = adapter, args = {
      factory.name = support.null-audio-sink, node.name = speakers, media.class = Audio/Sink
      audio.position = [ FL FR ], monitor.channel-volumes = true, object.linger = true } }
]
"""


def start():
    quiet = {"stdout": subprocess.DEVNULL, "stderr": subprocess.DEVNULL}
    with open("/tmp/ear.conf", "w") as file:
        file.write(CONFIG)
    subprocess.Popen(["pipewire", "-c", "/tmp/ear.conf"], **quiet)
    end = time.time() + 10
    while not os.path.exists(os.environ["XDG_RUNTIME_DIR"] + "/pulse/native"):
        assert time.time() < end, "PipeWire did not start"
        time.sleep(0.05)
    subprocess.Popen(["wireplumber", "-p", "policy"], **quiet)


class Heard:
    """Listens for some seconds."""

    def __init__(self, seconds):
        recorder = subprocess.Popen(
            ["parec", "-d", "speakers.monitor", "--format=s16le", f"--rate={RATE}", "--channels=2", "--latency-msec=20"],
            stdout=subprocess.PIPE)
        data = recorder.stdout.read(4)
        began = time.time()
        while time.time() - began < seconds:
            data += recorder.stdout.read(1764)
        recorder.kill()
        with open(f"/share/heard-{int(began)}.raw", "wb") as file:
            file.write(data)
        # The end is known better than the start.
        self.start = time.time() - len(data) / 4 / RATE
        samples = array.array("h", data[: len(data) // 4 * 4])
        self.left, self.right = samples[0::2], samples[1::2]

    def peak(self):
        return max(map(abs, self.left))

    def pitch(self):
        rises = sum(1 for a, b in zip(self.left, self.left[1:]) if a < 0 <= b)
        return rises * RATE / len(self.left)

    def silence(self):
        """How much of the tone is missing, in seconds."""
        block = RATE // 100
        blocks = [max(map(abs, self.left[i:i + block])) for i in range(0, len(self.left) - block, block)]
        return sum(1 for loudest in blocks if loudest < 1000) / 100

    def delays(self, click_started):
        """From the app to the speakers, for every click. They are two seconds apart."""
        found, last = [], None
        for i, sample in enumerate(self.right):
            if abs(sample) > 4000:
                if last is None or i - last > RATE // 2:
                    found.append((self.start + i / RATE - click_started) % 2)
                last = i
        return [round(delay, 3) for delay in found]
