# Roamer

Runs apps on another computer and shows each of their windows on your desktop.

- **One download** for Linux and one for Windows. It has everything for both sides, and sets itself up.
- **With the mouse** in the window of Roamer, or with the command `roamer`.
- **Linux hosts** can run Wayland and X11 apps and games. Each app gets a hidden session of its own, so the host needs no desktop.
- **Windows hosts** show their apps with Remote Desktop, which needs Windows Pro, or with Roamer's own way, which does not. See [docs/windows-host.md](docs/windows-host.md).

See [docs/architecture.md](docs/architecture.md) for how it works and for its limits.

## Set up

Do this on both computers.

1. **Download Roamer.** Open the newest run of the [CI](.github/workflows/ci.yml)
   that has passed, on GitHub under Actions. At the bottom of its page is
   `roamer-linux-x86_64` for Linux and `roamer-windows-x86_64` for Windows. You need
   to be signed in to GitHub.
2. **Unpack it** into a folder of its own, and start `roamer-gui`. Nobody has signed
   the programs. So Windows warns you, and you go on with **More info** and **Run anyway**.
3. **Choose what this computer is for:** using apps from another computer, or
   letting others use its apps. You can do both.
4. **Read the steps, and click Set up.** Each step says what it changes. If only you can
   do one, such as installing a package, it shows the command to copy.
5. On the computer with the apps, choose them and click **Get a pairing code**. On
   the other one, click **Pair with a computer**, and enter the address and the code.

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
| Windows client | Windows 10 or 11. See [docs/windows-client.md](docs/windows-client.md) |
| Linux host | Debian 13, or [your own build](docs/linux-host.md#by-hand). A GPU is optional, but helps with video and games |
| Windows host | Windows 10 or 11. Pro for Remote Desktop. See [docs/windows-host.md](docs/windows-host.md) |
| Network | The client must reach UDP port 47600 of the host |
| The download for Linux | glibc 2.39 or newer, as in Debian 13 or Ubuntu 24.04. The window needs OpenGL ES 3 or Vulkan |

**What has not been tested:** the setup and Roamer's own way to show apps have only run
in Wine, not on a real Windows PC. The guides for Windows have a list to check.

### By hand

You can also build Roamer. The guides say how to install each part by hand:
[Linux host](docs/linux-host.md#by-hand), [Windows host](docs/windows-host.md#by-hand)
and [Windows client](docs/windows-client.md#by-hand). For a Linux client, you need
Rust 1.89 or newer, and 1.100 or newer for the window. On Debian:

```sh
sudo apt install build-essential pkgconf libfontconfig-dev libfreetype-dev libxkbcommon-x11-dev
cargo build --release -p roamer-cli -p roamer-viewer -p roamer-gui
target/release/roamer setup
```

Leave out the packages and `roamer-gui` if you only want the commands, and copy
the two others into `~/.local/bin`.

## Pair

The window does this, too. On the host, ask for a code. It works once, for 5 minutes. After 3 wrong attempts
you need a new one.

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
```

`roamer apps` and `roamer sessions` show what to enter for `APP` and `SESSION`.
The list has only the apps that the host's owner has published.

**`-b` shows the app in the background**, for `launch` and `connect`. `roamer`
returns once the app is shown, so one terminal is enough for many apps. They stay
open when you close it. To only disconnect such an app, get it back with
`roamer connect HOST SESSION` and press Ctrl+C.

**Ctrl+C only disconnects.** The app keeps running, and so it does if you lose
the network. Closing the app's window ends the app, as usual.

**Sound** plays on the client. When you disconnect, it stops there and the app
plays on unheard. Microphones are not passed on.

**A Windows host** also needs a user name and a password. `roamer` asks for them
once and keeps them in your system's keychain: KWallet, GNOME Keyring or the
Windows Credential Manager.
To change them, run `roamer login HOST`. All apps of a Windows host share one
session, so `roamer close` ends all of them.

### Two ways to show apps

| | Roamer's own viewer | FreeRDP |
|---|---|---|
| Used for | Linux hosts, from Windows and from Linux with Wayland. Windows hosts whose owner allows it, if you choose it | everything else |
| Windows | have the title bars of your desktop. With Wayland, that also moves and snaps them, with Windows the host does | are drawn, moved and snapped by the host |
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
password, so its owner has to allow it. [The guide](docs/windows-host.md#the-two-ways)
says what it means.

To show video, Roamer's own viewer uses the FFmpeg of your system on Linux, version 5
to 9, and a part of Windows on Windows. Without them apps work too, but video needs a
faster network.

## The window

`roamer-gui` uses the same files as the command `roamer`, so you can mix them.

- **Other computers**, at the left: pair with one, launch its apps, show them
  again, disconnect and end them.
- **This computer** manages the agent here: start and stop it, choose the apps
  that others may start, the video encoder and who snaps windows, get a pairing
  code, and remove paired computers.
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
`roamer agent setup --undo` and `roamer setup --undo`. The first also forgets the
paired computers. The second keeps the key of the client and the hosts that it has
paired. On Linux, this deletes them:

```sh
rm -r "${XDG_STATE_HOME:-$HOME/.local/state}/roamer/client"
```

Remove FreeRDP too if you installed it only for Roamer. On Debian, that is
`sudo apt purge freerdp3-x11`. The guides in [docs](docs) say what else you may
have changed.

## Develop

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

These commands leave out `roamer-compositor` and `roamer-gui`, because they need
more packages. Add `-p roamer-gui` for the window.

The end-to-end test runs real apps in two containers, and never on your own desktop.
The Wayland desktop in it is [dev/desk](dev/desk), which is only for these tests. The
containers take about 7 GB and need no root. You need `bwrap` (bubblewrap), `unshare`, a
range of ids for your user in `/etc/subuid` and `/etc/subgid`, and `mmdebstrap`. On
Debian the script downloads `mmdebstrap` by itself if it is missing.

```sh
dev/container/build-rootfs.sh host
dev/container/build-rootfs.sh client
dev/compositor/build.sh                # builds roamer-compositor
dev/compositor/build.sh test -p roamer-compositor
dev/e2e/run.sh
GPU=1 dev/e2e/run.sh sync              # explicit sync, with the GPU of this computer
dev/container/build-rootfs.sh windows  # for the Windows programs, about 4 GB more
dev/windows/build.sh                   # builds the programs for Windows but the window
dev/windows/test.sh                    # runs their tests in Wine
dev/e2e/windows.sh                     # the agent in Wine with the client for Linux
WINDOWS=1 dev/e2e/run.sh               # the client for Windows, in Wine
WINDOWS=1 dev/e2e/windows.sh           # both in Wine
dev/container/clean.sh                 # deletes the containers
```

GitHub runs all of this for every push to `main` and every pull request, and once
a week. See [ci.yml](.github/workflows/ci.yml). It also checks the licences and
known security holes of all dependencies, with the rules in [deny.toml](deny.toml).
It has no GPU and no Windows Pro, so those stay to be checked by hand. The window
cannot be built for Windows on Linux, and Wine cannot draw it. So the CI does both
on Windows Server, and keeps pictures of the window as `window-on-windows`.

Every run that passes keeps one download for Linux and one for Windows, made by
[dev/bundle.sh](dev/bundle.sh). The CI also sets both up and undoes that, for Windows on
Windows Server.

## Licence

| Part | Licence |
|---|---|
| `roamer-compositor`, in `crates/compositor` | GNU General Public License, version 3 or any later version. See [its LICENSE](crates/compositor/LICENSE) |
| The font [Allo](https://allo.joshpuckett.me) by Josh Puckett, in `crates/gui/fonts` | SIL Open Font License 1.1. See [OFL.txt](crates/gui/fonts/OFL.txt) |
| The icons of [Lucide](https://lucide.dev), in `roamer-gui` | ISC License and MIT License. See [ICONS.txt](dist/licenses/ICONS.txt) |
| Everything else | Apache License 2.0. See [LICENSE](LICENSE) |

The compositor uses FFmpeg's libavcodec from the host. Many distributions, Debian
among them, build that with parts under the GPL, such as x264. A built compositor
that comes with those libraries is under the GPL anyway, so its source is too.

The agent starts the compositor as a separate program and shares no code with it.
A download has the licence of each program, and of all libraries in them, in its
folder `licenses`.
