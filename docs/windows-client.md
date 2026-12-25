# Use Roamer from Windows

This is for a Windows 10 or 11 computer that shows apps of another computer. It
needs no administrator, and the setup undoes itself.

**What has been tested.** `roamer.exe`, the viewer and FreeRDP have run the tests of
the Linux client in Wine: menus, dialogs, the clipboard, sound, games, connecting
again and saved passwords. Wine is not Windows. It has no HEVC, no AV1 and no graphics card
that decodes, so [none of that has ever run](#hevc-and-av1). The window of Roamer has only been
opened on Windows Server, by the CI. Entries for apps in the Start menu have been added,
read and clicked in Wine, but the windows of Roamer that a click can open have not. Go through [Check it](#check-it) once before you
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

## HEVC and AV1

A Linux host can send games as HEVC or AV1, which look better on a slow network. **This has
never run on a real Windows**, so a host uses H.264 for Windows clients unless its owner
[chooses another codec](linux-host.md#hevc-and-av1).

Windows decodes H.264 on its own. For the others it needs an extension from the Microsoft
Store. Many computers already have them:

- [AV1 Video Extension](https://apps.microsoft.com/detail/9MVZQVXJBQ9V)
- HEVC Video Extensions. It may cost a little.

Without the extension, or if a decoder fails or shows wrong colors in a test, the host sends
H.264. `roamer-viewer decoders`, next to `roamer.exe`, shows what works. The graphics card
decodes these two, and [`ROAMER_DECODER`](using.md#decoding-with-the-graphics-card) turns
that off.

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
   left half**, and gets its old size back when you drag it away. Take a window that is
   not at an edge by a letter of its title, and drag it fast. **The pointer stays on that
   letter.**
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

### Check a fast screen

Nothing of this has run on a real Windows either. It needs a screen with more than 60 Hz, a
Linux host with a GPU, and a game that you know well.

1. In Settings > System > Display > Advanced display, note the refresh rate. Launch the game,
   turn VSync on in it, and let it show its pictures in a second (F3 in Minecraft). **They
   go up to the rate of the screen, or to a half or a third of it, but not below 60.**
2. Play for five minutes and look around with the mouse. **It is at least as smooth as
   before, and does not feel later.**
3. Set the screen to 60 Hz while the game runs. **After a moment it shows 60 pictures in a
   second, and is as smooth as always.** Set it back. **It gets more again.**
4. If you have a second monitor with another rate, make that one the main one, and then the
   other one. Move the game from one to the other each time. **The pictures follow the monitor
   that the game is on, and it stays smooth.** If the faster monitor gets only about 60 while
   the slower one is the main one, note the version of Windows.
5. On the host, look at [the log of the session](linux-host.md#look-for-problems). **The line
   `another rate` comes a few times at most in five minutes**, and says how many pictures there
   are from then on.

### Check the icons

Only Wine has shown these so far. Use a Linux host and a taskbar of Windows itself, and do it
once at 100 % and once at 200 % in the display settings. Sign out after you change that.

1. Launch a text editor and a terminal. **Each has a button of its own in the taskbar, with
   the icon of the app and not that of Roamer.** Also look at Alt+Tab, the title bar and the
   Task Manager. **The icons are sharp, and have no dark or white edge** in the light and in
   the dark mode.
2. Open a second window and a file dialog of the editor. **They are at the same button.**
3. Launch an app that has no `Icon=` in its `.desktop` file. **It has the icon of Roamer.**
4. Launch a game and let it fill the screen. Look at Alt+Tab. **The icon of the game is
   there.**
5. Right-click a button in the taskbar. If you pin it, which icon does it have after you close
   the app?
6. Do steps 1 and 2 again after `roamer backend HOST rdp`.

### Check the decoders

Nothing of this has run on a real Windows. Do it with a Linux host that has a GPU, and a
game that you know well, such as Minecraft. On the host, `roamer agent encoder` says which
codecs its GPU has.

1. In PowerShell, go to `%LOCALAPPDATA%\Programs\Roamer` and run
   `$env:ROAMER_LOG = 'debug'; .\roamer-viewer.exe decoders`. **It ends within 4 seconds**
   and has a line such as `hevc gpu 2500 microseconds` for each newer codec that works. If
   one is missing, the lines before say why. Install its extension, and run it again.
2. Run it again after `$env:ROAMER_DECODER = 'gpu'`. **There is a line for `h264 gpu`, too.**
   Then run `$env:ROAMER_DECODER = $null`.
3. Set `$env:RUST_LOG = 'roamer_core=debug'` and `$env:ROAMER_LOG = 'info'`, and launch the
   game with nothing changed on the host. **The log says `decodes H.264 on the CPU`, and
   the game is as smooth as before.** Play for a minute, and note how it feels. This is what
   the others have to reach.
4. On the host, run `roamer agent encoder --codec hevc`. End the game and launch it again.
   **The log says `decodes HEVC on the graphics card, with Direct3D`.** Look at the colors
   next to those on the host, turn around fast with the mouse, and play for five minutes.
   **It is as smooth as in step 3, does not feel later, and grass looks sharper.**
5. While it runs, open the Task Manager and look at the GPU. **The part Video Decode is
   busy, and `roamer-viewer.exe` takes less of the CPU than in step 3.**
6. Resize the window, open a menu, and launch a text editor as a second app. **Nothing is
   shifted, has a green or black edge, or stays empty.**
7. Press Win+Ctrl+Shift+B, which starts the driver of the graphics card again. **After a
   moment the game goes on.** The log says `could not go on with`, and then
   `decodes H.264 on the CPU`.
8. Do steps 4 to 6 with `--codec av1`, if the host has it.
9. Set `$env:ROAMER_DECODER = 'gpu'` and do steps 4 to 6 with `--codec h264`.
10. Set `$env:ROAMER_DECODER = 'cpu'` and launch the game with `--codec hevc` on the host.
    **It still shows.** It may be less smooth.
11. Without the extension for HEVC, launch the game with `--codec hevc` on the host. **It
    shows as H.264.**
12. End with `roamer agent encoder --codec automatic` on the host.

If something is wrong, `roamer agent encoder --codec h264` on the host brings back what
worked. Please note the lines of step 1, the graphics card, and the version of Windows.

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

### Check the Start menu

[What should happen](using.md#put-an-app-into-your-menu). Do this with a Linux host.

1. In the window of Roamer, click **...** next to a text editor and choose **Add to your Start
   menu**. **It is in the Start menu under Roamer Apps**, with the name of the host and the
   icon of Roamer. The search of the Start menu finds it, too.
2. Close Roamer and click the entry. **Only the app shows.** No console window appears, not
   even for a moment.
3. Type some text and click the entry again. **The same window comes back with the text.**
   There is no second one.
4. Close the app, and double-click the entry in the Explorer, in
   `%APPDATA%\Microsoft\Windows\Start Menu\Programs\Roamer Apps`. **There is one window.**
5. Stop the agent on the host and click the entry. **After 3 seconds a small window says that
   the app opens**, and after about 20 the window of Roamer says that the host cannot be
   reached. Click again, and then **Cancel**. **The Task Manager has no `roamer-gui.exe` any
   more.** Start the agent again.
6. On the host, run `roamer agent unpublish APP`, and click the entry. **Roamer says that the
   app is not shared any more.** Click **Remove**, and the entry is gone.
7. Add two apps. Delete one in the Explorer, and run `roamer shortcut --remove` for it. **That
   is no error.** Run `roamer forget HOST`. **The other one is gone, too.**
8. With a Windows host that has no saved password, add an app and click it. **The window of
   Roamer asks for the password**, and then the app shows.
9. Add an app again, set up Roamer from another download, and click the entry. **It works as
   before.** Then undo the setup. **The folder Roamer Apps is gone.**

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
