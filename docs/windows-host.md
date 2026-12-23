# Set up a Windows host

This needs Windows Pro. The agent runs as a service and uses Windows' own Remote
Desktop. "Remove everything" at the end undoes each step.

**What has been tested.** Microsoft's RemoteApp with xfreerdp3 was tried by hand
on a Windows Pro PC and works. The agent itself has only run in Wine, which has
no Remote Desktop and cannot say who is signed in. Go through
[Check it](#check-it) once before you rely on it.

## Before you start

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

1. On Linux, build the agent. It needs a container of about 4 GB:

   ```sh
   dev/container/build-rootfs.sh windows
   dev/windows/build.sh build --release -p roamer-agent
   ```

   Copy `target/windows/x86_64-pc-windows-gnu/release/roamer-agent.exe` to the Downloads
   folder of the PC.

2. On the PC, turn on Remote Desktop in Settings > System > Remote Desktop.

3. Sign in with the account that will run the apps. Open PowerShell **as
   administrator** and keep it open for all of the next steps. Install the
   program:

   ```powershell
   New-Item 'C:\Program Files\Roamer' -ItemType Directory -Force | Out-Null
   Copy-Item "$HOME\Downloads\roamer-agent.exe" 'C:\Program Files\Roamer\'
   Set-Alias roamer-agent 'C:\Program Files\Roamer\roamer-agent.exe'
   ```

   The alias lasts until you close the window. Repeat that line in a new one.

4. Choose the account. Without a name it is the one that you use now:

   ```powershell
   roamer-agent account
   ```

   If that is the wrong one, run `whoami` in the right account, and here
   `roamer-agent account 'COMPUTER\name'`.

5. Choose the apps. Clients see and start only these. **A terminal or a file
   manager can start everything else.**

   ```powershell
   roamer-agent apps
   roamer-agent publish notepad
   ```

   [The window](windows-client.md#the-window) can do this, too, and pair.

   Apps from the Microsoft Store are not in the list, and neither are the few
   whose shortcut belongs to Windows Installer.

6. Install and start the service:

   ```powershell
   New-Service -Name RoamerAgent -DisplayName 'Roamer agent' -StartupType Automatic `
     -BinaryPathName '"C:\Program Files\Roamer\roamer-agent.exe" service'
   Start-Service RoamerAgent
   Get-Content 'C:\Program Files\Roamer\state\agent.log'
   ```

   The log should say `listening`.

7. Open UDP port 47600 in the firewall, for your own network only:

   ```powershell
   New-NetFirewallRule -Name RoamerAgent -DisplayName 'Roamer agent' -Direction Inbound `
     -Protocol UDP -LocalPort 47600 -RemoteAddress LocalSubnet -Action Allow
   ```

8. Pair. On the PC run `roamer-agent pair`, and on the client, with the PC's
   address from `ipconfig`:

   ```sh
   roamer pair 192.168.1.6 --name pc
   roamer apps pc
   ```

9. **Optional, and safer.** Turning on Remote Desktop has opened the firewall for
   it. Roamer does not need that, because the agent connects from the PC itself.
   See which rules there are, and turn them off if you use Remote Desktop only
   through Roamer:

   ```powershell
   Get-NetFirewallRule -Name 'RemoteDesktop-*' | Format-Table Name, Enabled, Profile
   Get-NetFirewallRule -Name 'RemoteDesktop-*' | Disable-NetFirewallRule
   ```

   Write down which ones said `True`. You need that to undo it.

## Use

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

## Check it

Do these in order. Next to each is what should happen. Please note everything
that differs.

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

```powershell
Stop-Service RoamerAgent
Copy-Item "$HOME\Downloads\roamer-agent.exe" 'C:\Program Files\Roamer\'
Start-Service RoamerAgent
```

## Remove everything

Save your work first. In PowerShell as administrator:

```powershell
Set-Alias roamer-agent 'C:\Program Files\Roamer\roamer-agent.exe'
roamer-agent apps                               # a star marks what is published
roamer-agent unpublish notepad                  # every app with a star
Stop-Service RoamerAgent
sc.exe delete RoamerAgent
Remove-NetFirewallRule -Name RoamerAgent
Remove-Item 'C:\Program Files\Roamer' -Recurse  # also the key and the paired clients
```

If you did step 9, turn the rules that said `True` on again:

```powershell
Enable-NetFirewallRule -Name NAME
```

If Remote Desktop was off before, turn it off in Settings > System > Remote
Desktop. On the client, `roamer forget pc` also removes the saved password.

If you did the RemoteApp test by hand earlier, this removes its app:

```powershell
Remove-Item 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Terminal Server\TSAppAllowList\Applications\roamer-test'
```
