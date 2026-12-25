# Use Roamer from Windows

This is for a Windows 10 or 11 computer that shows apps of another computer. It
needs no administrator, and the setup undoes itself.

**What has been tested.** `roamer.exe`, the viewer and FreeRDP have run the tests of
the Linux client in Wine: menus, dialogs, the clipboard, sound, games, connecting
again and saved passwords. Wine is not Windows. The window of Roamer has only been
opened on Windows Server, by the CI. Go through [Check it](#check-it) once before you
rely on it.

## Set up

1. Get [the download](using.md#set-up), unpack it into a folder of its own, and
   start `roamer-gui.exe`.
2. Choose **Use apps from another computer** and click **Set up**. That copies the
   programs to `%LOCALAPPDATA%\Programs\Roamer`, adds Roamer to the Start menu, and lets
   your terminals find the command `roamer`.
3. Click **Pair with a computer**.

In a terminal, `.\roamer.exe setup` does the same as step 2.

Apps of Linux hosts show without anything else. **For Windows hosts with Remote
Desktop**, Roamer offers to install FreeRDP when you open the first app, and
`roamer install-freerdp` does it before. This downloads about 180 MB from
[MSYS2](https://www.msys2.org). Roamer contains the checksum of every file that it
downloads, and uses no others.

[Pair](using.md#pair) and [use](using.md#use) it as on Linux. The
commands are the same.

## By hand

All programs can be built on Linux. That needs a container of about 4 GB. They end up in
`target/windows/x86_64-pc-windows-gnu/release`:

```sh
dev/container/build-rootfs.sh windows
dev/windows/build.sh build --release -p roamer-cli -p roamer-viewer
```

The window also needs its shaders. Only `fxc.exe` from the Windows SDK can compile them,
so run `python dev/windows/shaders.py` on Windows once. Copy the folder `target/shaders`
from there to the same place on Linux, or take it from the artifact `window-shaders` of
the CI:

```sh
dev/windows/build.sh build --release -p roamer-gui
```

The window can also be built on Windows alone, with Rust and the C++ tools of Visual
Studio. That takes much longer:

```powershell
$env:AWS_LC_SYS_PREBUILT_NASM = 1
$env:RUSTFLAGS = '-C target-feature=+crt-static'
cargo build --release -p roamer-gui
```

Put them into one folder, and run the setup from there.

## Good to know

- **With FreeRDP, the screen may flicker for a moment when an app opens.** It measures
  each monitor with an empty window first.
- **Ctrl+C in the terminal only disconnects**, and so does closing the terminal.
  With `roamer launch -b`, the app is not tied to the terminal.
  The app keeps running on the host.
- **Passwords** for Windows hosts are in the Credential Manager, under Windows
  Credentials.

## Check it

Do these in order with a Linux host, and note everything that differs. Then do steps 1 to
10 again after `roamer backend HOST rdp`, for FreeRDP.

1. Run `roamer launch HOST APP` with a text editor. **Only the window of the app
   appears**, without a console window or a desktop.
2. Move and resize the window, minimise it, bring it back from the taskbar, and
   maximise it. **It does not cover the taskbar**, and clicks arrive where you
   click. Then drag it by its title to the left edge of the screen. **It takes the
   left half**, and gets its old size back when you drag it away.
3. If your screen is scaled to more than 100 %, look at the size of the text. Is
   it too small, or blurred? On a Linux host, `--scale` in
   [docs/linux-host.md](linux-host.md) makes it larger.
4. If you have two monitors, move the window to the other one. Open a menu there.
5. Open a menu and a file dialog. Copy text both ways.
6. Play a sound in an app. **You hear it on Windows.**
7. Type some text and press Ctrl+C in the terminal. Run the `roamer connect` line
   that it printed. **The window comes back with the text.**
8. Close the terminal window while an app is shown. **The app's window goes away**,
   and `roamer sessions HOST` still shows the session.
9. Start a game that takes the pointer. **You can turn without end.** Leave it
   with Alt+Tab and come back. Then look around with the mouse for a minute. **It moves as
   smoothly as when you walk without the mouse**, also over Wi-Fi.
10. Run `roamer launch -b HOST APP` with two apps, and close the terminal. **Both
    apps stay, and no console window appears.**
11. With a Windows host, run `roamer launch`, enter the password, and launch again.
    **It does not ask a second time.**

### Check the window

1. Start `roamer-gui.exe` from the download and set up this computer as a client. **It is
   in the Start menu**, and `roamer hosts` works in a new terminal. Close the window.
   Start Roamer from the Start menu. **It appears without a console window**, and
   the text is sharp. Try both the light and the dark mode of Windows.
2. Click the plus sign and pair with a host. **Its apps are listed.**
3. Launch an app, disconnect it, and show it again. **It comes back as it was.**
4. Close the window of Roamer. **The app stays.** Close the app, too. The Task
   Manager then has no `roamer-gui.exe` any more.
5. With a Windows host, launch an app and enter the password. Launch another one.
   **It does not ask a second time.**
6. If this computer is a host, open **This computer** and click **Open as
   administrator**. Compare it with `roamer agent apps` and `roamer agent clients`.

### If something fails

Start the command like this and look at what it prints:

```powershell
$env:RUST_LOG = 'roamer_core=debug'
```

## Update

Do the setup again from the new download. If the new version needs another FreeRDP, it
offers to install that when you open an app.

## Remove everything

Run `roamer forget HOST` for every host in `roamer hosts`. That also deletes a saved
password. Then open **Set up Roamer** and click **Undo**, or run `roamer setup --undo`.
What is left is FreeRDP and the key of this client:

```powershell
Remove-Item "$env:LOCALAPPDATA\roamer" -Recurse
```

On each host, end the trust with `roamer agent clients` and `roamer agent unpair`.
