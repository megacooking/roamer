"""Runs in the client container for windows.sh.

With WINDOWS set, the client is roamer.exe, in the same Wine as the agent.
"""
import faulthandler, hashlib, os, pty, re, select, shutil, signal, struct, subprocess, time

import wine_host
from wine_host import HOME, LOG, SERVER, agent, passed, quiet, shortcut, signed_in, until, who, wine

PASSWORD = "pa ss,1"
APPS = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Terminal Server\TSAppAllowList\Applications"
os.environ.update(DISPLAY=":0", WINEPREFIX="/tmp/wine", WINEDEBUG="-all", XDG_STATE_HOME="/tmp/state")
# Says where it hangs before windows.sh ends it.
faulthandler.dump_traceback_later(85, exit=True)
WINDOWS = "WINDOWS" in os.environ
CLI = ["wine", "/bin-win/roamer.exe"] if WINDOWS else ["/bin-debug/roamer"]
STATE = "/tmp/wine/drive_c/users/root/AppData/Local/roamer" if WINDOWS else "/tmp/state"
VIEWER = "sdl-freerdp.exe" if WINDOWS else "xfreerdp3"


class Roamer:
    """`roamer` in a terminal of its own, because it asks for a password there."""

    def __init__(self, *arguments):
        print(f"$ roamer {' '.join(arguments)}", flush=True)
        self.text = ""
        self.pid, self.terminal = pty.fork()
        if self.pid == 0:
            os.execvp(CLI[0], [*CLI, *arguments])

    def read(self, seconds):
        if not select.select([self.terminal], [], [], seconds)[0]:
            return False
        try:
            new = os.read(self.terminal, 4096).decode(errors="replace")
        except OSError:
            return False
        # The console of Wine draws the screen instead of writing lines.
        new = re.sub(r"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07]*\x07|\r", "", new)
        self.text += new
        print(new, end="", flush=True)
        return bool(new)

    def answer(self, question, answer):
        until(question, lambda: question in self.text or (self.read(1) and question in self.text))
        self.text = self.text.split(question, 1)[1]
        time.sleep(0.3)
        os.write(self.terminal, (answer + ("\r" if WINDOWS else "\n")).encode())

    def end(self, ok=True, interrupt=False):
        if interrupt:
            os.write(self.terminal, b"\x03")
        while self.read(20):
            pass
        status = os.waitstatus_to_exitcode(os.waitpid(self.pid, 0)[1])
        assert (status == 0) == ok, f"exit status {status}"
        return self.text


def viewer():
    found = subprocess.run(["pgrep", "-x", VIEWER], capture_output=True, text=True).stdout.split()
    return found[0] if found else None


def viewing():
    done = subprocess.run(["xdotool", "search", "--class", VIEWER.removesuffix("3")], capture_output=True, text=True)
    return done.stdout.split()


def is_saved():
    if WINDOWS:
        # Wine has it encrypted in the registry.
        entries = wine("reg", "query", r"HKCU\Software\Wine\Credential Manager", "/s")
        assert PASSWORD not in entries
        return ".Roamer" in entries
    found = subprocess.run(["secret-tool", "search", "--all", "service", "Roamer"], capture_output=True, text=True)
    return PASSWORD in found.stdout


# The screens, the keychain and the stand-in for Remote Desktop.
for display in (":0", ":1"):
    subprocess.Popen(["Xvfb", display, "-screen", "0", "1000x700x24", "-nolisten", "tcp"], **quiet)
    environment = os.environ | {"DISPLAY": display}
    until(display, lambda: subprocess.run(["xprop", "-root"], env=environment, **quiet).returncode == 0)
subprocess.Popen(["openbox"], **quiet)
subprocess.Popen(["xclock", "-geometry", "300x300+100+100"], env=os.environ | {"DISPLAY": ":1"}, **quiet)
subprocess.run(["gnome-keyring-daemon", "--unlock", "--components=secrets"], input="test", text=True, **quiet)
hashed = subprocess.run(["winpr-hash3", "-u", "me", "-p", PASSWORD, "-f", "sam"], capture_output=True, text=True)
with open("/tmp/sam", "w") as sam:
    sam.write(hashed.stdout)
subprocess.Popen(["freerdp-shadow-cli3", "/bind-address:127.0.0.1", "/port:3390", "/sam-file:/tmp/sam", "/sec:nla"],
                 env=os.environ | {"DISPLAY": ":1"}, **quiet)
certificate = os.path.expanduser("~/.config/freerdp/shadow/shadow.crt")
until("certificate", lambda: os.path.exists(certificate) and os.path.getsize(certificate))
time.sleep(0.5)

# Windows: a certificate and settings as Remote Desktop has them, and shortcuts.
wine_host.start()
der = subprocess.run(["openssl", "x509", "-in", certificate, "-outform", "der"], capture_output=True).stdout
blob = struct.pack("<III", 32, 1, len(der)) + der
store = r"SOFTWARE\Microsoft\SystemCertificates\Remote Desktop\Certificates" + "\\" + hashlib.sha1(der).hexdigest().upper()
with open("/tmp/setup.reg", "w") as setup:
    setup.write(f"""REGEDIT4

[HKEY_LOCAL_MACHINE\\{store}]
"Blob"=hex:{",".join(f"{byte:02x}" for byte in blob)}

[HKEY_LOCAL_MACHINE\\{SERVER}]
"fDenyTSConnections"=dword:00000001

[HKEY_LOCAL_MACHINE\\{SERVER}\\WinStations\\RDP-Tcp]
"PortNumber"=dword:{3390:08x}
""")
wine("regedit", "/S", "Z:\\tmp\\setup.reg")
for name, target, arguments in [
    ("Notepad", r"C:\windows\notepad.exe", ""),
    (r"Tools\Safe Editor", r"C:\windows\notepad.exe", "/p x.txt"),
    ("Gone", r"C:\no\gone.exe", ""),
    ("A Folder", r"C:\windows", ""),
]:
    shortcut(name, target, arguments)

listed = agent("apps")
assert re.findall(r"^[* ] (\S+)  ", listed, re.M) == ["notepad", "safe-editor"], listed
agent("publish", "notepad", "safe-editor")
keys = wine("reg", "query", "HKLM\\" + APPS, "/s")
print(keys)
assert keys.count("roamer-") == 2 and "/p x.txt" in keys and "fAllowUnlisted" not in keys
assert "0x1" not in keys, "an app takes arguments from the client"
agent("unpublish", "safe-editor")
keys = wine("reg", "query", "HKLM\\" + APPS, "/s")
assert "roamer-notepad" in keys and "safe-editor" not in keys
passed("shortcuts are found, and publishing changes only the app's own registry key")

wine_host.start_service()
passed("the agent runs as a service")

code = re.search(r"code: (\S+)", agent("pair")).group(1)
pairing = Roamer("pair", "127.0.0.1", "--name", "pc")
pairing.answer("ode", code)
pairing.end()
listed = Roamer("apps", "pc")
assert "notepad" in listed.end() and "safe-editor" not in listed.text
passed("pairing works, and only the published app is listed")

assert "no account" in Roamer("launch", "pc", "notepad").end(ok=False)
agent("account", r"PC\me")
assert "Remote Desktop is off" in Roamer("launch", "pc", "notepad").end(ok=False)
wine("reg", "add", "HKLM\\" + SERVER, "/v", "fDenyTSConnections", "/t", "REG_DWORD", "/d", "0", "/f")
passed("a host that is not ready says what is missing")

signed_in("somebody")
launch = Roamer("launch", "pc", "notepad")
launch.answer("PC\\somebody is signed in on pc. Taking over interrupts them. Take over? [y/N]", "n")
launch.end(ok=False)
assert "Nothing is running" in Roamer("sessions", "pc").end()
assert not viewer()
passed("while somebody else is signed in, nothing starts without a yes")

if WINDOWS:
    for answer, result in [("n", "FreeRDP is not installed"), ("y", "could not download")] * 2:
        launch = Roamer("launch", "pc", "notepad", "--take-over")
        launch.answer("about 180 MB? [y/N]", answer)
        assert result in launch.end(ok=False)
    shutil.rmtree(f"{STATE}/data/freerdp")
    os.symlink("/freerdp", f"{STATE}/data/freerdp")
    passed("without FreeRDP it offers to install it, and a failed download does not count")

signed_in("me")
launch = Roamer("launch", "pc", "notepad")
until("the question for the login", lambda: launch.read(0.1) and "User name" in launch.text)
os.kill(launch.pid, signal.SIGKILL)
os.waitpid(launch.pid, 0)
session = re.search(r"^(\w+) +Notepad", Roamer("sessions", "pc").end(), re.M).group(1)
Roamer("close", "pc", session, "--yes").end()
assert session not in Roamer("sessions", "pc").end()
assert who() == ["me"]
passed("closing an app that nobody has connected to only forgets it")

signed_in("somebody")
launch = Roamer("launch", "pc", "notepad", "--take-over")
launch.answer("User name", "")
launch.answer("Password", "wrong")
assert "refused the user name or the password" in launch.end(ok=False)
passed("a wrong password is reported once and not tried again")
session = re.search(r"^(\w+) +Notepad", Roamer("sessions", "pc").end(), re.M).group(1)
assert "refused the user name or the password" in Roamer("connect", "-b", "pc", session).end(ok=False)
assert not viewer()
passed("a wrong password is also reported when the app should go to the background")

login = Roamer("login", "pc")
login.answer("User name", "")
login.answer("Password", PASSWORD)
login.end()
assert PASSWORD not in login.text
launch = Roamer("launch", "pc", "notepad", "--take-over")
until("the viewer's window", lambda: launch.read(0.1) or viewing())
time.sleep(2)
launch.read(0.1)
command = open(f"/proc/{viewer()}/cmdline").read() + open(f"/proc/{viewer()}/environ").read()
assert "/args-from:stdin" in command and PASSWORD not in command, command
for directory in (STATE, HOME):
    assert subprocess.run(["grep", "-rqF", PASSWORD, directory]).returncode == 1, directory
assert is_saved()
subprocess.run(["import", "-window", "root", "/share/viewer.png"], check=True)
signed_in("somebody", "me")
passed("the saved login works, and the password is only in the keychain")

launch.end(interrupt=True)
assert not viewer()
session = re.search(r"roamer connect pc (\S+)", launch.text).group(1)
assert session in Roamer("sessions", "pc").end()
again = Roamer("connect", "pc", session)
until("the viewer's window", lambda: again.read(0.1) or viewing())
time.sleep(1)
again.end(interrupt=True)
passed("disconnecting keeps the session, and it can be shown again")

assert "in the background" in Roamer("connect", "-b", "pc", session).end()
time.sleep(1)
assert viewer() and viewing()
passed("the saved login also works in the background")

close = Roamer("close", "pc", session)
close.answer("[y/N]", "n")
close.end(ok=False)
assert session in Roamer("sessions", "pc").end()
Roamer("close", "pc", session, "--yes").end()
assert session not in Roamer("sessions", "pc").end()
assert who() == ["somebody"]
passed("closing asks first, and then signs out only the account of the apps")

signed_in("me")
launch = Roamer("launch", "pc", "notepad")


def connected():
    launch.read(0.1)
    named = re.search(r"runs in session (\w+)", launch.text)
    return named and re.search(rf" connected client=\S+ session={named[1]}", open(LOG).read())


# The viewer in the background still has its window, so that a window shows says nothing.
until("the connection", connected)
launch.end(interrupt=True)
session = re.search(r"roamer connect pc (\S+)", launch.text).group(1)
assert "signed in before Roamer" in Roamer("close", "pc", session, "--yes").end(ok=False)
assert who() == ["me"]
signed_in()
assert session not in Roamer("sessions", "pc").end()
passed("closing never signs out somebody who was there before")

if not WINDOWS:
    from gui import Gui

    # Signing out does not end the connections of the stand-in, as it would on Windows.
    subprocess.run(["pkill", "-f", "show-detached"], check=True)
    until("the viewer in the background to end", lambda: not viewer())
    subprocess.run(["secret-tool", "clear", "service", "Roamer"], check=True)
    signed_in("somebody")
    # As the menu of the desktop starts it. Whoever clicks there has no terminal.
    gui = Gui("launch", "--", "pc", "notepad")
    gui.wait('label:"Take over"')
    gui.shot("gui-take-over")
    gui.click('label:"Take over"')
    # The account comes from the host.
    gui.fill("id:password", "wrong")
    gui.shot("gui-login")
    gui.click("label:Save")
    # The form goes away, and is back at once with the reason.
    gui.do("wait 3000")
    assert gui.wait("id:user")[0]["value"] == r"PC\me"
    gui.shot("gui-refused")
    gui.fill("id:password", PASSWORD)
    gui.do("key enter")
    until("the viewer's window", viewing)
    signed_in("somebody", "me")
    gui.wait('label:"Disconnect Notepad"')
    assert is_saved()
    gui.shot("gui-running")
    gui.click('label:"End Notepad"')
    gui.click("label:End within=dialog")
    gui.wait('label:"End Notepad"', gone=True)
    until("the end of the session", lambda: who() == ["somebody"] and not viewer())
    gui.close()
    assert gui.process.wait(timeout=10) == 0
    signed_in()
    passed("an app from the menu asks in the window before taking over, and for the password")

Roamer("forget", "pc").end()
assert not is_saved()
passed("forgetting the host removes the password")

wine("sc", "stop", "RoamerAgent")
until("the service to stop", lambda: "stopping" in open(LOG).read())
print(open(LOG).read())
passed("the service stops")
