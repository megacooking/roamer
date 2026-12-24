"""Drives the window of roamer-gui with the test driver of GPUI Kit.

It finds buttons by the names that a screen reader would say, and clicks with real
hit testing. The apps themselves are looked at with screen.py.
"""
import json, os, subprocess, time

from Xlib import X, display
from Xlib.protocol import event


class Gui:
    def __init__(self, *arguments, program="/bin-debug/roamer-gui", **environment):
        self.process = subprocess.Popen(
            [program, *arguments], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
            env={**os.environ, "GPUI_KIT_DRIVER": "stdin", **environment})

    def tell(self, command):
        self.process.stdin.write(command + "\n")
        self.process.stdin.flush()
        line = self.process.stdout.readline()
        assert line, f"no answer to {command}: exit status {self.process.wait()}"
        return json.loads(line)

    def do(self, command):
        answer = self.tell(command)
        assert answer["ok"], f"{command}: {answer}"
        return answer

    def all(self, what):
        return [one for one in self.do(f"find {what}")["elements"] if one["visible"]]

    def wait(self, what, seconds=10, gone=False):
        """Waits until there is such an element, or until there is none."""
        end = time.time() + seconds
        while bool(found := self.all(what)) == gone:
            assert time.time() < end, f"{what} is {'still' if gone else 'not'} there"
            time.sleep(0.1)
        return found

    def click(self, what):
        self.wait(what)
        # Dialogs and menus move into place.
        self.do("wait 300")
        self.do(f"click {what}")

    def fill(self, what, text):
        self.click(what)
        self.do("key ctrl-a")
        self.do(f"type {json.dumps(text)}")

    def shot(self, name):
        self.do("wait 400")
        subprocess.run(["import", "-window", "Roamer", f"/share/{name}.png"], check=True)

    def close(self):
        """Closes the window as its title bar does. Apps that are shown stay."""
        found = subprocess.run(["xdotool", "search", "--name", "^Roamer$"], capture_output=True, text=True, check=True)
        d = display.Display()
        [window] = [d.create_resource_object("window", int(id)) for id in found.stdout.split()]
        close = event.ClientMessage(window=window, client_type=d.intern_atom("_NET_CLOSE_WINDOW"), data=(32, [0, 2, 0, 0, 0]))
        d.screen().root.send_event(close, event_mask=X.SubstructureRedirectMask | X.SubstructureNotifyMask)
        # Closing the connection at once can lose what was sent.
        d.sync()
        d.close()
