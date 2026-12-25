"""Wine for all tests, and the agent as a Windows service in it for windows.py and windows_stream.py."""
import os, re, shutil, subprocess, time

SERVER = r"SYSTEM\CurrentControlSet\Control\Terminal Server"
MENU = "/tmp/wine/drive_c/ProgramData/Microsoft/Windows/Start Menu/Programs"
HOME = "/tmp/wine/drive_c/Program Files/Roamer"
LOG = HOME + "/state/agent.log"
# Where Wine draws, and what it keeps.
wine_environment = os.environ | {"DISPLAY": ":0", "WINEPREFIX": "/tmp/wine", "WINEDEBUG": "-all"}
quiet = {"stdout": subprocess.DEVNULL, "stderr": subprocess.DEVNULL}


def passed(what):
    print(f"PASS {what}\n", flush=True)


def until(what, check, seconds=15):
    end = time.time() + seconds
    while not (result := check()):
        assert time.time() < end, f"timed out: {what}"
        time.sleep(0.1)
    return result


def wine(*arguments):
    # Not a pipe. Programs that Wine leaves in the background would keep it open.
    with open("/tmp/output", "w+", errors="replace") as output:
        subprocess.run(["wine", *arguments], stdin=subprocess.DEVNULL, stdout=output, stderr=output,
                       env=wine_environment, timeout=30)
        output.seek(0)
        return "".join(line for line in output.read().replace("\r", "").splitlines(True) if "wine32" not in line)


def agent(*arguments):
    text = wine("/bin-win/roamer.exe", "agent", *arguments)
    print(f"> roamer agent {' '.join(arguments)}\n{text}", flush=True)
    return text


def signed_in(*accounts):
    with open("/tmp/wine/drive_c/signed-in", "w") as file:
        file.write("\n".join(f"{number} PC\\{name}" for number, name in enumerate(accounts, 1)))


def who():
    return re.findall(r"\\(\w+)", open("/tmp/wine/drive_c/signed-in").read())


def start(desktop=None):
    """With `desktop`, there is one of that size with everything in it, as in Windows."""
    # Starting something while Wine still shuts down gives two service managers, so
    # wait for that. With a screen it would never end.
    subprocess.run(["wineboot", "-i"], env=wine_environment | {"DISPLAY": ""}, **quiet)
    if desktop:
        for key, name, value in (("", "Desktop", "Default"), (r"\Desktops", "Default", desktop)):
            add = ["wine", "reg", "add", r"HKCU\Software\Wine\Explorer" + key, "/v", name, "/d", value, "/f"]
            subprocess.run(add, env=wine_environment | {"DISPLAY": ""}, **quiet)
    subprocess.run(["wineserver", "-w"], env=wine_environment, timeout=30, **quiet)
    # Wine shuts down when no ordinary program runs, and services do not count. What starts
    # just then can wait for ten seconds.
    global keeps_wine_up
    keeps_wine_up = subprocess.Popen(["wine", "cmd"], stdin=subprocess.PIPE, env=wine_environment, **quiet)
    until("Wine", lambda: "ready" in wine("cmd", "/c", "echo ready"))
    # The first program with a window starts Wine's desktop, which then keeps its terminal
    # open. In Windows the desktop is always there.
    wine("rundll32", "user32.dll,GetDesktopWindow")


def shortcut(name, target, arguments=""):
    os.makedirs(os.path.dirname(f"{MENU}/{name}".replace("\\", "/")), exist_ok=True)
    with open("/tmp/link.vbs", "w") as script:
        script.write(f"""Set s = CreateObject("WScript.Shell").CreateShortcut("C:\\ProgramData\\Microsoft\\Windows\\Start Menu\\Programs\\{name}.lnk")
s.TargetPath = "{target}"
s.Arguments = "{arguments}"
s.Save
""")
    wine("cscript", "//nologo", "Z:\\tmp\\link.vbs")


def start_service():
    shutil.copy("/bin-win/roamer.exe", HOME)
    wine("sc", "create", "RoamerAgent", "binPath=", '"C:\\Program Files\\Roamer\\roamer.exe" agent service')
    time.sleep(1)
    wine("sc", "start", "RoamerAgent")
    wait_for_service()


def wait_for_service():
    until("the service", lambda: os.path.exists(LOG) and "listening" in open(LOG).read())
