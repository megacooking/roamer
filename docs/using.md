# Use Roamer

The computer with the apps is the host, and the one that shows them is the client. There is
more about a [Linux host](linux-host.md), a [Windows host](windows-host.md) and a
[Windows client](windows-client.md).

## Set up

Do this on both sides.

1. **Download Roamer.** Open the newest run of the [CI](../.github/workflows/ci.yml)
   that has passed, on GitHub under Actions. At the bottom of its page is
   `roamer-linux-x86_64` for Linux and `roamer-windows-x86_64` for Windows. You need
   to be signed in to GitHub.
2. **Unpack it** into a folder of its own, and start `roamer-gui`. Windows will warn you on open, and you go on with **More info** and **Run anyway**.
3. **Choose what this computer is for:** using apps from another computer, or
   letting others use its apps. You can do both.
4. **Read the steps, and click Set up.** Each step says what it changes. If only you can
   do one, such as installing a package, it shows the command to copy.
5. On the computer with the apps, choose them and click **Get a pairing code**. On
   the other one, click **Pair with a computer**, and enter the address and the code.
   Others see and start only the apps that you choose. **A terminal or a file manager can
   start everything else.**

To undo it, open **Set up Roamer** again. You can delete the folder of the download
once Roamer is in your menu.

**Without the window**, for example over SSH, these commands do the same. They say
what they change, and ask first. `--undo` undoes it:

```sh
./roamer agent setup           # on the computer with the apps. On Windows as administrator
./roamer setup                 # on the one that shows them
```

### What you need

| | |
|---|---|
| Linux client | Wayland or X11. FreeRDP 3 as `xfreerdp3` for Windows hosts, and for all hosts on X11 |
| Windows client | Windows 10 or 11. See [windows-client.md](windows-client.md) |
| Linux host | Almost any Linux distribution would work. A GPU is optional, but helps with video and games |
| Windows host | Windows 10 or 11. Pro for Remote Desktop. See [windows-host.md](windows-host.md) |
| Network | The client must reach UDP port 47600 of the host |
| The download for Linux | glibc 2.39 or newer, as in Debian 13 or Ubuntu 24.04. The window needs OpenGL ES 3 or Vulkan |

## Pair

Ask for a code:

```sh
roamer agent pair
```

On the client, enter it. `ADDRESS` is the name or the IP address of the host, and
`HOST` is what you want to call it:

```sh
roamer pair ADDRESS --name HOST
```

## Use

```sh
roamer hosts                   # the hosts you have paired
roamer apps HOST               # what you can start
roamer launch HOST APP         # start it and show it
roamer launch -b HOST APP      # the same, and give the terminal back
roamer sessions HOST           # what is running
roamer connect HOST SESSION    # show it again
roamer close HOST SESSION      # end it. Asks first, because unsaved work is lost
roamer shortcut HOST APP       # add it to the menu of your desktop
```

`roamer apps` and `roamer sessions` show what to enter for `APP` and `SESSION`.
The list has only the apps that the host's owner has published.

**`-b` shows the app in the background**, for `launch` and `connect`. `roamer`
returns once the app is shown, so one terminal is enough for many apps. They stay
open when you close it.

**A Windows host** also needs a user name and a password. `roamer` asks for them
once and keeps them in your system's keychain: KWallet, GNOME Keyring or the
Windows Credential Manager.
To change them, run `roamer login HOST`. All apps of a Windows host share one
session, so `roamer close` ends all of them.

### Disconnect or end an app

| | In the terminal | In the window | What happens |
|---|---|---|---|
| Disconnect | Ctrl+C | **Disconnect** | The app keeps running on the host, and you can show it again |
| End | `roamer close HOST SESSION` | **End** | The app ends, and **unsaved work in it is lost** |

To only disconnect an app that you started with `-b`, get it back with
`roamer connect HOST SESSION` and press Ctrl+C.

## Put an app into your menu

An app of a host can be in the menu of your desktop, next to your own apps. On Windows, that
is the folder **Roamer Apps** in the Start menu. This needs Roamer to be
[set up](#set-up) on the client.

| | In the window | In the terminal |
|---|---|---|
| Add | **...** next to the app, then **Add to your menu** | `roamer shortcut HOST APP` |
| Remove | **...** next to the app, then **Remove from your menu** | `roamer shortcut --remove HOST APP` |

The entry has the name of the app, and that of the host in brackets. Click it, and the app
shows. A window of Roamer only opens if there is something to say or to ask, for example if
the host is off or wants a password.

**If the app runs already, a click brings it back** with all that is open in it, also from
another client of yours that shows it now. For a second copy, use **Launch** in the window
or `roamer launch`. On a Windows host with Remote Desktop, this only works while the app is
the only one there. Otherwise a click starts it again.

**The entries go away** when you forget the host, and all of them when you undo the setup.
An update of Roamer keeps them. If the host stops sharing an app, its entry stays. A click on
it then says so, and offers to remove it. You can also delete the entry by hand.

The entries all have the icon of Roamer, but the windows have that of the app. The name of a
host cannot have a line break in it for this. On Windows it also cannot have `%`, `"` or `\`.
If yours does, forget the host and pair again with another `--name`.

## Two ways to show apps

| | Roamer Stream | FreeRDP |
|---|---|---|
| Used for | Linux hosts by default, and Windows hosts if you choose it | everything else |
| Windows | have the title bars of your desktop and also moves and snaps them in your desktop. | are drawn by the host. Your desktop moves and snaps them |
| A bad network | keeps video fluent | video slows down |

Roamer takes the better one that works. If you prefer another, say so for a host,
or for one time:

```sh
roamer backend HOST            # shows what it uses
roamer backend HOST rdp        # always FreeRDP. "stream" is Roamer's own, "auto" goes back
roamer launch --backend rdp HOST APP
```

In the window, it is in the menu **More** of a host.

**A Windows host** uses Remote Desktop unless you choose `stream`. That needs no Windows
password, so its owner has to allow it. [The guide](windows-host.md#the-two-ways)
says what it means.

Roamer Stream sends everything as video. For that it uses the FFmpeg of your system on
Linux, version 5 to 9, and a part of Windows on Windows. Without them Roamer uses FreeRDP.
Both sides need the same version of Roamer Stream, so update them together.

### Fast screens

With Roamer Stream, a window gets as many new pictures in a second as the screen shows that
it is on, also with 120, 144 or 165 Hz. If you move it to another screen, it follows. You set
nothing up. If one of the computers cannot keep up, it gets every second picture, so 72 at
144 Hz, or at least 60. That looks better than an uneven number.

A game may have a limit of its own, or VSync. Apps on a Windows host cannot show more than
the screen of that PC. FreeRDP always gets 60, unless the owner of a Linux host has set
[another number](linux-host.md#options).

### Decoding with the graphics card

On Linux, the graphics card decodes the video of large windows if it can, with VAAPI (Intel
and AMD) or NVDEC (NVIDIA). For Intel and AMD, FFmpeg needs a driver: `vainfo` says whether
there is one, and on Debian it is `intel-media-va-driver` or `mesa-va-drivers`. The CPU does
the rest, and everything if the graphics card stops working. On Windows, the graphics card
decodes only HEVC and AV1, and the CPU H.264.

`roamer-viewer decoders` lists the codecs that work here, where, and how long a picture
takes. A host sends only what is in this list, or H.264. If the picture is wrong, set the
variable `ROAMER_DECODER` to `cpu`, and only the CPU decodes. With `gpu`, the graphics card
also takes small windows:

```sh
ROAMER_DECODER=cpu roamer launch HOST APP                      # Linux
$env:ROAMER_DECODER = 'cpu'; roamer launch HOST APP            # PowerShell
```

The window reads the variable when it starts. For that, set it for your whole account.

With `RUST_LOG=roamer_core=debug` and `ROAMER_LOG=info`, `roamer` says for each window what
decodes it.

## The GUI

`roamer-gui` uses the same files as the command `roamer`, so you can mix them.

- **Other computers**, at the left: pair with one, launch its apps, show them
  again, disconnect and end them.
- **This computer** manages the agent here: start and stop it, choose the apps
  that others may start, set up the video encoder, choose who snaps windows,
  get a pairing code, and remove paired computers.
- **Set up Roamer** installs both sides, repairs and updates them, and removes them.

**Closing the window keeps the apps open.** They disconnect when `roamer-gui`
ends, and that is when the last of them is closed. If you open the window again
before that, it lists them as not shown here. **Show** then moves them over.

## Remove

To end the trust between two computers, do both:

```sh
roamer forget HOST                     # on the client. Also deletes a saved password
roamer agent clients                   # on the host, shows a fingerprint for each client
roamer agent unpair FINGERPRINT        # on the host
```

To remove the programs, open **Set up Roamer** in the window and click **Undo**, or run
`roamer agent setup --undo` and `roamer setup --undo`. Save your
work before the first: what clients run on the host may end. It also forgets the paired
computers. The second keeps the key of the client and the hosts that it has
paired, but the apps of other computers leave your menu. On Linux, this deletes the key and
the hosts:

```sh
rm -r "${XDG_STATE_HOME:-$HOME/.local/state}/roamer/client"
```

Remove FreeRDP too if you installed it only for Roamer. On Debian, that is
`sudo apt purge freerdp3-x11`. The guides for a
[Linux host](linux-host.md#remove-everything), a
[Windows host](windows-host.md#remove-everything) and a
[Windows client](windows-client.md#remove-everything) say what else you may have changed.
