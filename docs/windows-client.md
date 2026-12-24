# Use Roamer from Windows

This is for a Windows 10 or 11 computer that shows apps of another computer. It
needs no administrator. "Remove everything" at the end undoes each step.

**What has been tested.** `roamer.exe` and FreeRDP have run all tests of the
Linux client in Wine: menus, dialogs, the clipboard, sound, games, connecting
again and saved passwords. Wine is not Windows. Go through [Check it](#check-it)
once before you rely on it.

## Set up

1. Get `roamer.exe`. Every run of the CI that passed has it at the bottom of its
   page on GitHub, as `roamer-windows-x86_64`. Unpack that in the Downloads
   folder.

   Or build it on Linux. That needs a container of about 4 GB. The program ends
   up in `target/windows/x86_64-pc-windows-gnu/release`:

   ```sh
   dev/container/build-rootfs.sh windows
   dev/windows/build.sh build --release -p roamer-cli
   ```

2. On Windows, open PowerShell in the folder with `roamer.exe`, and install it for
   your account:

   ```powershell
   $place = "$env:LOCALAPPDATA\Programs\Roamer"
   New-Item $place -ItemType Directory -Force | Out-Null
   Copy-Item roamer.exe $place -Force
   Unblock-File "$place\roamer.exe"
   ```

   The last line is there because nobody has signed the program. Windows would
   ask before it starts one that came through a browser.

3. Make the command known. In the Start menu, look for "environment variables"
   and open **Edit environment variables for your account**. Select `Path`, click
   Edit and then New, and enter `%LOCALAPPDATA%\Programs\Roamer`.

4. Open a new terminal and install FreeRDP, the program that draws the windows:

   ```powershell
   roamer install-freerdp
   ```

   This downloads about 180 MB from [MSYS2](https://www.msys2.org). `roamer.exe`
   contains the checksum of every file that it downloads, and uses no others. If
   you skip this step, Roamer offers it when you open the first app.

[Pair](../README.md#pair) and [use](../README.md#use) it as on Linux. The
commands are the same.

## The window

`roamer-gui.exe` does the same with the mouse. The CI has it as
`roamer-gui-windows-x86_64`. It can only be built on Windows, because that needs
`fxc.exe` from the Windows SDK. With Rust and the C++ tools of Visual Studio:

```powershell
$env:AWS_LC_SYS_PREBUILT_NASM = 1
$env:RUSTFLAGS = '-C target-feature=+crt-static'
cargo build --release -p roamer-gui
```

Install it for your account, and add it to the Start menu:

```powershell
$place = "$env:LOCALAPPDATA\Programs\Roamer"
New-Item $place -ItemType Directory -Force | Out-Null
Copy-Item roamer-gui.exe $place -Force
Unblock-File "$place\roamer-gui.exe"
$menu = "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\Roamer.lnk"
$link = (New-Object -ComObject WScript.Shell).CreateShortcut($menu)
$link.TargetPath = "$place\roamer-gui.exe"
$link.Save()
```

If this computer is also [a host](windows-host.md), its page **This computer**
needs an administrator: right-click Roamer in the Start menu and choose **Run as
administrator**. Close that window when you are done, because apps that you show
from it run as administrator, too.

**This has not been tried on Windows.** Its code is only checked for it on Linux,
and Wine cannot draw it. See [Check the window](#check-the-window).

## Good to know

- **The screen may flicker for a moment when an app opens.** FreeRDP measures each
  monitor with an empty window first.
- **Ctrl+C in the terminal only disconnects**, and so does closing the terminal.
  With `roamer launch -b`, the app is not tied to the terminal.
  The app keeps running on the host.
- **Passwords** for Windows hosts are in the Credential Manager, under Windows
  Credentials.

## Check it

Do these in order with a Linux host, and note everything that differs.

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
   with Alt+Tab and come back.
10. Run `roamer launch -b HOST APP` with two apps, and close the terminal. **Both
    apps stay, and no console window appears.**
11. With a Windows host, run `roamer launch`, enter the password, and launch again.
    **It does not ask a second time.**

### Check the window

1. Start Roamer from the Start menu. **It appears without a console window**, and
   the text is sharp. Try both the light and the dark mode of Windows.
2. Click the plus sign and pair with a host. **Its apps are listed.**
3. Launch an app, disconnect it, and show it again. **It comes back as it was.**
4. Close the window of Roamer. **The app stays.** Close the app, too. The Task
   Manager then has no `roamer-gui.exe` any more.
5. With a Windows host, launch an app and enter the password. Launch another one.
   **It does not ask a second time.**
6. If this computer is a host, run Roamer as administrator and open **This
   computer**. Compare it with `roamer-agent apps` and `roamer-agent clients`.

### If something fails

Start the command like this and look at what it prints:

```powershell
$env:RUST_LOG = 'roamer_client_core=debug'
```

## Update

Repeat steps 1 and 2. If the new version needs another FreeRDP, it offers to
install that when you open an app.

## Remove everything

```powershell
roamer hosts                                      # every name in the list
roamer forget HOST                                # also deletes a saved password
Remove-Item "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\Roamer.lnk"   # if you made it
Remove-Item "$env:LOCALAPPDATA\Programs\Roamer" -Recurse
Remove-Item "$env:LOCALAPPDATA\roamer" -Recurse   # FreeRDP, the key and the paired hosts
```

Then remove `%LOCALAPPDATA%\Programs\Roamer` from `Path`, as in step 3. On each
host, end the trust with `roamer-agent clients` and `roamer-agent unpair`.
