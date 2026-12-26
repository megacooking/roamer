# Set up a Windows host

The agent runs as a service. It shows apps in one of two ways, and you choose which are
allowed. The setup undoes everything that it has changed.

**What has been tested.** Microsoft's RemoteApp with xfreerdp3 was tried by hand
on a Windows Pro PC and works. The agent, its setup and the way without a password have
only run in Wine, which has no Remote Desktop and cannot say who is signed in. Go
through [Check it](#check-it) once before you rely on it.

## The two ways

| | With Remote Desktop | Without a password |
|---|---|---|
| Windows | Pro | every edition |
| The client needs | your Windows password | only to be paired |
| Somebody is signed in at the PC | they are disconnected while an app shows | the account of the apps has to be, and the screen unlocked |
| The apps show | on the client | on the client **and on the screen of the PC** |
| Sound | on the client | on both |
| Allowed | if Remote Desktop is on | **only after you turn it on** |
| Clients use it | unless they choose the other | if they choose `stream`, or if Remote Desktop is off |

**What "without a password" means.** Whoever holds a paired client can see and control
the apps that you have published, as if they sat at the PC. **That includes windows of
these apps that you have opened yourself.** If you publish a browser, the client also sees
the browser that you use at the PC. Windows of other programs, the taskbar and the desktop
stay private, but [an app may start others](#set-up). You and the client share one pointer
and one keyboard. The PC is not locked for whoever sits there.

Everything is sent as video. Windows N needs the Media Feature Pack for that.

It is new. It asks each window for its picture again and again, so videos and games are
less fluent than with a Linux host. Windows does not let it control programs that run as
administrator. A client on Linux types with the keyboard layout of the PC. Only apps
with a shortcut in the Start menu can be published.

Turn it on or off at any time, in **Set up Roamer** or in a PowerShell that runs as
administrator:

```powershell
& 'C:\Program Files\Roamer\roamer.exe' agent stream off
```

It counts at once. Off also ends the connection of a client that shows an app that way.

On the client, `roamer backend HOST stream` chooses it for this host.

## Before you start

This is about Remote Desktop.

- **The apps use one Windows account**, and it needs a password. A PIN does not
  work over Remote Desktop. An account that is not an administrator must be
  allowed in Settings > System > Remote Desktop > Remote Desktop users.
- **Windows Pro lets one person work at a time.** While an app is shown on the
  client, nobody can work at the PC, and somebody who signs in at the PC
  disconnects the client.
- **Save your work and sign out at the PC** before you use apps from the client.
  If you only lock it, the apps open in that session, and Roamer will refuse to
  close it because it cannot know what else is open there.

## Set up

1. Get [the download](using.md#set-up), unpack it into a folder of its own, and start
   `roamer-gui.exe`. Do this in the account that will run the apps.
2. Choose **Let others use apps of this computer**, and how to show them.
3. Read the steps and click **Set up**. Windows asks once whether to allow it. Then
   Roamer copies the programs to `C:\Program Files\Roamer`, adds the service, opens UDP
   port 47600 for your own network, and turns on Remote Desktop if you have chosen it.
4. Click **Choose apps and pair**, and then **Open as administrator**, because only an
   administrator may see and change what the PC shares. Close that window when you are
   done. Apps that you show from it run as administrator, too.

Clients see and start only what you publish. **A terminal or a file manager can start
everything else.**

The same in a PowerShell that runs **as administrator**, for example without Remote
Desktop:

```powershell
.\roamer.exe agent setup --remote-desktop off --stream on
```

The setup turns on Remote Desktop itself, but not its rules in the firewall. The agent
connects from the PC itself, so nobody else has to reach it.

## By hand

1. On Linux, build the agent. It needs a container of about 4 GB:

   ```sh
   dev/container/build-rootfs.sh windows
   dev/windows/build.sh build --release -p roamer-cli
   ```

   Copy `target/windows/x86_64-pc-windows-gnu/release/roamer.exe` to the Downloads
   folder of the PC.

2. On the PC, turn on Remote Desktop in Settings > System > Remote Desktop.

3. Sign in with the account that will run the apps. Open PowerShell **as
   administrator** and keep it open for all of the next steps. Install the
   program:

   ```powershell
   New-Item 'C:\Program Files\Roamer' -ItemType Directory -Force | Out-Null
   Copy-Item "$HOME\Downloads\roamer.exe" 'C:\Program Files\Roamer\'
   Set-Alias roamer 'C:\Program Files\Roamer\roamer.exe'
   ```

   The alias lasts until you close the window. Repeat that line in a new one.

4. Choose the account. Without a name it is the one that you use now:

   ```powershell
   roamer agent account
   ```

   If that is the wrong one, run `whoami` in the right account, and here
   `roamer agent account 'COMPUTER\name'`.

5. Choose the apps. Clients see and start only these.

   ```powershell
   roamer agent apps
   roamer agent publish notepad
   ```

   [The window](using.md#the-gui) can do this, too, and pair.

   Apps from the Microsoft Store are not in the list, and neither are the few
   whose shortcut belongs to Windows Installer.

6. Install and start the service:

   ```powershell
   New-Service -Name RoamerAgent -DisplayName 'Roamer agent' -StartupType Automatic `
     -BinaryPathName '"C:\Program Files\Roamer\roamer.exe" agent service'
   Start-Service RoamerAgent
   Get-Content 'C:\Program Files\Roamer\state\agent.log'
   ```

   The log should say `listening`.

7. Open UDP port 47600 in the firewall, for your own network only:

   ```powershell
   New-NetFirewallRule -Name RoamerAgent -DisplayName 'Roamer agent' -Direction Inbound `
     -Protocol UDP -LocalPort 47600 -RemoteAddress LocalSubnet -Action Allow
   ```

8. Pair. On the PC run `roamer agent pair`, and on the client, with the PC's
   address from `ipconfig`:

   ```sh
   roamer pair 192.168.1.6 --name pc
   roamer apps pc
   ```

9. **Optional, and safer.** Turning on Remote Desktop has opened the firewall for
   it, if you did that in Settings. Roamer does not need that, because the agent
   connects from the PC itself. See which rules there are, and turn them off if you use Remote Desktop only
   through Roamer:

   ```powershell
   Get-NetFirewallRule -Name 'RemoteDesktop-*' | Format-Table Name, Enabled, Profile
   Get-NetFirewallRule -Name 'RemoteDesktop-*' | Disable-NetFirewallRule
   ```

   Write down which ones said `True`. You need that to undo it.

## Use

This is about Remote Desktop.

`roamer launch pc notepad` asks for the user name and the password the first
time, and saves them in the keychain of the client. For a Microsoft account,
try the suggested name first, and then `MicrosoftAccount\you@example.com` with
the password of that account. `roamer login pc` changes them.

- **All apps share one session.** A second launch adds to it. Only one `roamer`
  can show it at a time, and a new one disconnects the one before.
- **`roamer close` ends all of them.** It signs the account out.
- After you close the last window, the account can stay signed in. `roamer close`
  ends that too.
- If the service restarts, it forgets the session. The apps keep running. Launch
  one of them to get back to it. `roamer close` then refuses, so sign out on the
  PC.
- If somebody else is signed in, `roamer launch` asks before it goes on. Windows
  then asks once more.

## Set up the video encoder

Without a password, Media Foundation encodes everything as H.264, with the CPU. As an
administrator:

```powershell
roamer agent encoder                                              # what is set now
roamer agent encoder --rate-control constant --bitrate 20000      # 20 Mbit/s
roamer agent encoder --reset                                      # back to the defaults
```

The settings are [those of a Linux host](linux-host.md#set-up-the-video-encoder), but
without `--adaptive-quantization`, `--lookahead` and `--options`, which Windows does not
have. There are at most 2 B-frames, and `--qp` counts from 16 on. They are also on the
page **This computer** of the window, behind **Settings**. They count from the next time
that a client connects. Remote Desktop has its own video, and ignores them.

**HEVC and AV1** look better with the same bits. Only a graphics card encodes them here, and
**this has never run on a real Windows**. So `automatic` is H.264, and you have to choose
them:

```powershell
roamer agent encoder --codec hevc      # or av1
```

Windows below 640x480 pixels still get H.264. So does everything if the graphics card or
its driver has no such encoder, or if [the client](using.md#decoding-with-the-graphics-card)
cannot decode it. The log of the agent says which it is. `--b-frames`, `--profile` and
`--coder` count only for H.264.

## Check it

Do these in order. Next to each is what should happen. Please note everything
that differs.

### The setup

1. Start `roamer-gui.exe` from the download and choose **Let others use apps of this
   computer**. **Each step says what it changes**, and nothing has changed yet: there is
   no `C:\Program Files\Roamer`.
2. Click **Set up** and then **No** in the question of Windows. **Roamer says that nothing
   has changed.**
3. Click **Set up** and then **Yes**. **Windows asks only once, no console window stays,
   and all steps say Done.**
4. Click **Choose apps and pair**, then **Open as administrator**. **The list of apps is
   there.** Publish Notepad.
5. In PowerShell, `Get-NetFirewallRule -DisplayName 'Roamer agent'` shows one rule, and
   `Get-Service RoamerAgent` says `Running`.
6. Restart the PC and do not sign in. `roamer apps pc` works on the client.
7. Run the setup of the same download again. **Nothing changes, and the client is still
   paired.**
8. If the PC had a version with `roamer-agent.exe` before: **the client is still paired,
   your apps are still published**, and `roamer-agent.exe` is gone from
   `C:\Program Files\Roamer`.

### Without a password

Turn on **Without a password** in the setup, click **Set up**, and run
`roamer backend pc stream` on the client.

1. Sign in at the PC with the account of the apps. On the client, run
   `roamer launch pc notepad`. **Only Notepad shows on the client**, sharp and in the
   right size, and no other window of the PC. It asks for no password. No console window
   shows on the PC.
2. Type, use the menus, open a file dialog, resize the window at its edge, and copy text
   both ways. **Menus open in the right place.**
3. If the PC has two screens or one that is scaled, move Notepad there and repeat.
4. Play a sound in a published browser, and then a video. **You hear only the apps of
   Roamer, not the rest of the PC.** Is the video fluent?
5. Press Ctrl+C in the terminal of the client and run the `roamer connect` line. **The
   text is still there.**
6. Lock the PC. The picture stops. **`roamer launch` now says that the PC is locked.**
7. Sign in with another account. **`roamer launch` refuses, and nothing of that account
   shows.**
8. Unlock it, and run `roamer close pc SESSION`. **Notepad ends. The rest of the PC goes
   on**, and nobody is signed out.
9. Run the command with `stream off` from above while an app shows. **It goes away on the
   client.**
10. If a published app is a folder or File Explorer, show it. **Neither the taskbar nor the
    desktop shows on the client.**
11. Drag an app that draws its own title bar, such as Windows Terminal, to the edge of the
    client's screen. **It snaps as the client's own windows do, and does not move on the
    PC.**
12. Run `roamer agent encoder --rate-control constant --bitrate 1000` as an administrator,
    connect again and play a video. **It looks clearly worse.** Then run
    `roamer agent encoder --reset --b-frames 2`, and connect again. **Moving things do not
    jump back and forth, and the last letter that you type appears.** End with
    `roamer agent encoder --reset`.

13. Now for HEVC and AV1, which have never run on a real Windows. Use a Linux client whose
    `roamer-viewer decoders` has a line with `hevc gpu`. Publish a game or a browser with a
    video, and show it before you change anything. **It is as before, and the agent's log
    says `encodes a window codec=H.264`.** Note how it looks in fast scenes.
14. Run `roamer agent encoder --codec hevc` as an administrator, and connect again. **The
    log says `codec=HEVC`, the colors are the same as on the PC, and nothing comes later
    than before.** If it says `could not encode HEVC, so it is H.264 now`, note the lines
    before it and the graphics card. The app still has to show.
15. Look at the Task Manager of the PC. **The part Video Encode of the GPU is busy.** Resize
    the window, open a menu, and play for five minutes.
16. Do steps 14 and 15 with `--codec av1`, if the graphics card has it. End with
    `roamer agent encoder --reset`.
17. If the PC and the client both have a screen with more than 60 Hz, open
    `https://testufo.com` in a published browser and show it. **It moves more smoothly than at
    60 Hz, or as smoothly, but never worse, and does not feel later.** Then set the client's
    screen to 60 Hz. **It is as before.** Note what the Task Manager says for `roamer.exe` in
    both cases.
18. Show Notepad, a browser and Windows Terminal. **In the taskbar of the client, each has the
    same icon as on the PC**, sharp and without a dark edge. Open a web app or a second
    profile of the browser, if its icon differs. **The client shows that one within a
    second.** Apps from the Microsoft Store may have a generic icon: note which ones.
19. Maximize a browser with its own button, and Notepad with that of the client's desktop, each
    twice. **They fill the screen of the client up to its own panel, with no gap where the
    taskbar of the PC is**, and get their old size back. Click something at the lower end of
    the maximized window. **It reacts.**
20. Press F11 in the browser, wait for its note to go away, and press F11 again. Then rest the
    pointer on a button until its tooltip shows. **The pictures of all windows go on.** If one
    stands still, look for `panicked` and `Windows does not give a picture of a window` in the
    agent's log.
21. Drag the left, right and lower edge of the browser, and make it as small as it gets. **The
    pointer changes at the edges, and the window follows.**
22. Show Character Map. **It has no strips around it.** Minimize the browser with its own
    button and bring it back. **It never gets a second title bar.** Minimize it again, close
    the client with Ctrl+C and connect again. **The browser shows.**
23. Publish Windows PowerShell and show it. **Its window comes.** Paste this there. It opens a
    small window that goes and comes back every 2 seconds. **The client shows it each time.**
    Close it, and unpublish PowerShell.

    ```powershell
    Add-Type -AssemblyName System.Windows.Forms
    $f = New-Object Windows.Forms.Form
    $t = New-Object Windows.Forms.Timer -Property @{ Interval = 2000 }
    $t.add_Tick({ $f.WindowState = if ($f.WindowState -eq 'Normal') { 'Minimized' } else { 'Normal' } })
    $t.Start(); [Windows.Forms.Application]::Run($f)
    ```

### With Remote Desktop

1. Sign out at the PC. On the client run `roamer launch pc notepad`. **Only the window
   of the app appears, without a Windows desktop.**
2. Open a menu and a file dialog, resize the window, and copy text both ways.
   Play a sound in an app, too. **You hear it on the client, and not on the PC.**
3. Type some text and press Ctrl+C in the terminal. `roamer sessions pc` still
   shows the session.
4. Run the `roamer connect` line that it printed. **The window comes back with the
   text, and the app does not open a second time.**
5. Leave it open. In a second terminal, launch another published app. Which
   windows do you see now?
6. Run `roamer close pc SESSION`. It asks first. **Then all apps are gone, and
   `roamer sessions pc` shows nothing.** Run `query user` on the PC later: the
   account is not in the list.
7. Sign in at the PC with **another** account, and launch again. **Roamer names
   that account and asks.** Answer `n`, and nothing changes on the PC.
8. Lock the PC while the account of the apps itself is signed in, and launch. The
   app appears. **`roamer close` refuses**, and what was open on the PC is still
   there.
9. Restart the PC and do not sign in. `roamer apps pc` works.
10. In a PowerShell that is **not** opened as administrator, this is refused:
    `Get-Content 'C:\Program Files\Roamer\state\identity.json'`

If there is no sound, a policy may forbid it: `Allow audio and video playback
redirection`, in the Group Policy Editor under Computer Configuration >
Administrative Templates > Windows Components > Remote Desktop Services > Remote
Desktop Session Host > Device and Resource Redirection. Windows allows it unless
that is set.

If something fails, look at `C:\Program Files\Roamer\state\agent.log`. It holds
no passwords. For more on the client, set the environment variable `RUST_LOG`
to `debug`.

## Update

Do the setup again from the new download. It keeps your choices and the paired computers.
By hand:

```powershell
Stop-Service RoamerAgent
Copy-Item "$HOME\Downloads\roamer.exe" 'C:\Program Files\Roamer\'
Start-Service RoamerAgent
```

**From a version with the command `roamer-agent`:** that is `roamer agent` now. The setup
changes it in the service and removes the old program. By hand, do steps 3 and 6 of
[By hand](#by-hand) again, with this between them:

```powershell
Stop-Service RoamerAgent
sc.exe delete RoamerAgent
Remove-Item 'C:\Program Files\Roamer\roamer-agent.exe'
```

## Remove everything

Save your work first. **Undo** in the window does it, or, as administrator,
`roamer agent setup --undo`. Both turn off Remote Desktop only if the setup has turned it
on. If you have set it up by hand, in PowerShell as administrator:

```powershell
Set-Alias roamer 'C:\Program Files\Roamer\roamer.exe'
roamer agent apps                               # a star marks what is published
roamer agent unpublish notepad                  # every app with a star
Stop-Service RoamerAgent
sc.exe delete RoamerAgent
Remove-NetFirewallRule -DisplayName 'Roamer agent'
Remove-Item 'C:\Program Files\Roamer' -Recurse  # also the key and the paired clients
```

If you did step 9 by hand, turn the rules that said `True` on again:

```powershell
Enable-NetFirewallRule -Name NAME
```

If Remote Desktop was off before, turn it off in Settings > System > Remote
Desktop. On the client, `roamer forget pc` also removes the saved password.

If you did the RemoteApp test by hand earlier, this removes its app:

```powershell
Remove-Item 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Terminal Server\TSAppAllowList\Applications\roamer-test'
```
