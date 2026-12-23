# Use Roamer from Windows

This is for a Windows 10 or 11 computer that shows apps of another computer. It
needs no administrator. "Remove everything" at the end undoes each step.

**What has been tested.** `roamer.exe` and FreeRDP have run all tests of the
Linux client in Wine: menus, dialogs, the clipboard, sound, games, connecting
again and saved passwords. Wine is not Windows. Go through [Check it](#check-it)
once before you rely on it.

## Set up

1. On Linux, in a copy of this repository, build the folder with the client. It
   needs a container of about 4 GB, and downloads FreeRDP from
   [MSYS2](https://www.msys2.org), about 170 MB:

   ```sh
   dev/container/build-rootfs.sh windows
   dev/windows/package.sh
   ```

   Copy the folder `target/roamer-windows` to the Downloads folder of the Windows
   computer. FreeRDP is the program that draws the windows. Keep its folder
   `freerdp` beside `roamer.exe`.

2. On Windows, open PowerShell and install it for your account:

   ```powershell
   $place = "$env:LOCALAPPDATA\Programs\Roamer"
   New-Item $place -ItemType Directory -Force | Out-Null
   Copy-Item "$HOME\Downloads\roamer-windows\*" $place -Recurse -Force
   Get-ChildItem $place -Recurse | Unblock-File
   ```

   The last line is only needed if the files came through a browser or by mail.
   Windows would ask before it starts them, because nobody has signed them.

3. Make the command known. In the Start menu, look for "environment variables"
   and open **Edit environment variables for your account**. Select `Path`, click
   Edit and then New, and enter `%LOCALAPPDATA%\Programs\Roamer`.

4. Open a new terminal. `roamer --help` works now.

[Pair](../README.md#pair) and [use](../README.md#use) it as on Linux. The
commands are the same.

## Good to know

- **Ctrl+C in the terminal only disconnects**, and so does closing the terminal.
  The app keeps running on the host.
- **Passwords** for Windows hosts are in the Credential Manager, under Windows
  Credentials.

## Check it

Do these in order with a Linux host, and note everything that differs.

1. Run `roamer launch HOST APP` with a text editor. **Only the window of the app
   appears**, without a console window or a desktop.
2. Move and resize the window, minimise it, bring it back from the taskbar, and
   maximise it. **It does not cover the taskbar**, and clicks arrive where you
   click.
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
10. With a Windows host, run `roamer launch`, enter the password, and launch again.
    **It does not ask a second time.**

If something fails, start the command like this and look at what it prints:

```powershell
$env:RUST_LOG = 'roamer_client_core=debug'
```

## Update

Build the folder again and repeat step 2.

## Remove everything

```powershell
roamer hosts                                      # every name in the list
roamer forget HOST                                # also deletes a saved password
Remove-Item "$env:LOCALAPPDATA\Programs\Roamer" -Recurse
Remove-Item "$env:LOCALAPPDATA\roamer" -Recurse   # the key and the paired hosts
```

Then remove `%LOCALAPPDATA%\Programs\Roamer` from `Path`, as in step 3. On each
host, end the trust with `roamer-agent clients` and `roamer-agent unpair`.
