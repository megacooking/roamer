# Test RemoteApp on the Windows PC by hand

The Windows backend will use Windows' own RemoteApp. Microsoft documents that
for Windows Server. This test shows whether your Windows Pro does it too, and how
it behaves with xfreerdp3. It takes about 15 minutes.

Use an account with a password. A PIN does not work over RDP. For a Microsoft
account the user name is `MicrosoftAccount\you@example.com`.

## On the PC

Open PowerShell **as administrator**.

1. Note the Windows version, and how things are now:

   ```powershell
   (Get-CimInstance Win32_OperatingSystem) | Format-List Caption, Version
   Get-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Control\Terminal Server' | Format-List fDenyTSConnections
   Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Terminal Server\TSAppAllowList' -ErrorAction SilentlyContinue
   Get-ItemProperty 'HKLM:\SOFTWARE\Policies\Microsoft\Windows NT\Terminal Services' -ErrorAction SilentlyContinue
   ```

   `fDenyTSConnections : 1` means that Remote Desktop is off. If the last command
   shows `fAllowUnlistedRemotePrograms : 1`, step 9 proves nothing. Tell me.

2. Turn on Remote Desktop in Settings > System > Remote Desktop. This also opens
   the Windows firewall for it. Do this only in a network that you trust.

3. Publish one app, Character Map:

   ```powershell
   $key = 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Terminal Server\TSAppAllowList\Applications\roamer-test'
   New-Item $key -Force | Out-Null
   New-ItemProperty $key -Name Name -Value 'Character Map' | Out-Null
   New-ItemProperty $key -Name Path -Value 'C:\Windows\System32\charmap.exe' | Out-Null
   New-ItemProperty $key -Name CommandLineSetting -PropertyType DWord -Value 0 | Out-Null
   ```

4. Show the fingerprint of the RDP certificate:

   ```powershell
   Get-ChildItem 'Cert:\LocalMachine\Remote Desktop' | ForEach-Object {
     $hash = [Security.Cryptography.SHA256]::Create().ComputeHash($_.RawData)
     [BitConverter]::ToString($hash).Replace('-', '').ToLower()
   }
   ```

5. Sign out of the PC. Do not only lock it.

## On Debian

6. Install the client, if you have not yet: `sudo apt install freerdp3-x11`

7. Start the app. Put in your own values. It asks for the password, so that the
   password is not in the command. If it asks for a domain, press Enter.

   ```sh
   xfreerdp3 /v:PC-ADDRESS /u:'USER' /app:program:'||roamer-test' \
     /cert:deny,fingerprint:sha256:FINGERPRINT +clipboard -multitransport
   ```

   Is there only the window of Character Map, with no Windows desktop? Can you
   move it, click in it, and copy a character to an app on Debian?

8. Select a few characters in it. Press Ctrl+C in the terminal, and run the same
   command again. Does the same window come back, with the characters?

9. Try a program that is not published. Windows should refuse it:

   ```sh
   xfreerdp3 /v:PC-ADDRESS /u:'USER' /app:program:'C:\Windows\System32\cmd.exe' \
     /cert:deny,fingerprint:sha256:FINGERPRINT -multitransport
   ```

10. Sign in at the PC itself, with the **same** account, and run step 7 again. What
    do you see on both screens? If the PC has a **second** account, sign in with
    that one and run step 7 once more.

## What to report

For each of the steps 7 to 10: what you saw, and the last lines in the terminal if
it failed. Also the output of step 1. **Leave out the password, and the
fingerprint is not needed.**

## Undo

```powershell
Remove-Item 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Terminal Server\TSAppAllowList\Applications\roamer-test'
```

If Remote Desktop was off before, turn it off again in Settings > System > Remote
Desktop. That also closes the firewall. On Debian: `sudo apt purge freerdp3-x11`,
if you do not want to keep it.
