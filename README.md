# Roamer

Runs apps on another computer and shows each of their windows on your desktop.

- **Client:** The `roamer` CLI, for Linux and Windows.
- **Window:** `roamer-gui` does the same with the mouse, and also manages the host on your own computer.
- **Linux hosts** can run Wayland and X11 apps and games. Each app gets a hidden session of its own, so the host needs no desktop.
- **Windows hosts** need Windows Pro. See [docs/windows-host.md](docs/windows-host.md).

See [docs/architecture.md](docs/architecture.md) for how it works and for its limits.

## What you need

| | |
|---|---|
| Linux client | Wayland or X11. FreeRDP 3 as `xfreerdp3` for Windows hosts, and for all hosts on X11 |
| Windows client | Windows 10 or 11. See [docs/windows-client.md](docs/windows-client.md) |
| Linux host | See [docs/linux-host.md](docs/linux-host.md). A GPU is optional, but helps with video and games |
| Windows host | Windows Pro with Remote Desktop |
| To build | Rust 1.89 or newer, 1.94 or newer for a Linux host, and 1.100 or newer for the window |
| Network | The client must reach UDP port 47600 of the host |

## Set up

**On each host:** follow [docs/linux-host.md](docs/linux-host.md) or [docs/windows-host.md](docs/windows-host.md).

**On a Windows client:** follow [docs/windows-client.md](docs/windows-client.md).

**On a Linux client:**

1. In a copy of this repository, build and install the command, and the viewer
   that it starts:

   ```sh
   cargo build --release -p roamer-cli -p roamer-viewer
   install -D -t ~/.local/bin target/release/roamer target/release/roamer-viewer
   ```

   `~/.local/bin` has to be in your `PATH`.

2. Install FreeRDP 3. You can skip this if you use Wayland and have no Windows
   host. On Debian:

   ```sh
   sudo apt install freerdp3-x11
   ```

   On other distributions, check that `xfreerdp3 --version` works afterwards. If
   the program is called `xfreerdp` there, add a link named `xfreerdp3`.

3. **Optional:** install [the window](#the-window).

## Pair

On the host, ask for a code. It works once, for 5 minutes. After 3 wrong attempts
you need a new one.

```sh
roamer-agent pair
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
| Used for | Linux hosts, if this computer runs Linux with Wayland | everything else |
| Windows | are those of your desktop: title bar, moving, snapping | are drawn and moved by the host in part |
| A bad network | keeps video fluent | video slows down |

Roamer takes the better one that works. If you prefer another, say so for a host,
or for one time:

```sh
roamer backend HOST            # shows what it uses
roamer backend HOST rdp        # always FreeRDP. "stream" is Roamer's own, "auto" goes back
roamer launch --backend rdp HOST APP
```

In the window, it is in the menu **More** of a host.

Roamer's own viewer shows video with the FFmpeg of your system, version 5 to 9.
Without it apps work too, but video needs a faster network.

## The window

`roamer-gui` uses the same files as the two commands, so you can mix them.

- **Other computers**, at the left: pair with one, launch its apps, show them
  again, disconnect and end them.
- **This computer** manages the agent here: start and stop it, choose the apps
  that others may start and the video encoder, get a pairing code, and remove
  paired computers. First
  set the agent up as [the guide](docs/linux-host.md) says. The window does not
  install it.

**Closing the window keeps the apps open.** They disconnect when `roamer-gui`
ends, and that is when the last of them is closed. If you open the window again
before that, it lists them as not shown here. **Show** then moves them over.

To build it on Debian:

```sh
sudo apt install build-essential pkgconf libfontconfig-dev libfreetype-dev libxkbcommon-x11-dev
cargo build --release -p roamer-gui -p roamer-viewer
install -D -t ~/.local/bin target/release/roamer-gui target/release/roamer-viewer
install -D -m 644 -t ~/.local/share/applications dist/roamer.desktop
install -D -m 644 -t ~/.local/share/icons/hicolor/scalable/apps dist/roamer.svg
```

Then **Roamer** is in the menu of your desktop. It needs OpenGL ES 3 or Vulkan.
For Windows, see [docs/windows-client.md](docs/windows-client.md#the-window).

To remove it:

```sh
rm ~/.local/bin/roamer-gui ~/.local/share/applications/roamer.desktop
rm ~/.local/share/icons/hicolor/scalable/apps/roamer.svg
```

## Remove

To end the trust between two computers, do both:

```sh
roamer forget HOST                     # on the client. Also deletes a saved password
roamer-agent clients                   # on the host, shows a fingerprint for each client
roamer-agent unpair FINGERPRINT        # on the host
```

To remove a Linux client:

```sh
rm ~/.local/bin/roamer ~/.local/bin/roamer-viewer
rm -r "${XDG_STATE_HOME:-$HOME/.local/state}/roamer/client"
```

Remove FreeRDP too if you installed it only for Roamer. On Debian, that is
`sudo apt purge freerdp3-x11`.

To remove a host or a Windows client, see the end of its guide in [docs](docs).

## Develop

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

These commands leave out `roamer-compositor` and `roamer-gui`, because they need
more packages. Add `-p roamer-gui` for the window.

The end-to-end test runs real apps in two containers. They take about 7 GB and
need no root. You need `bwrap` (bubblewrap), `unshare`, a range of ids for your
user in `/etc/subuid` and `/etc/subgid`, and `mmdebstrap`. On Debian the script
downloads `mmdebstrap` by itself if it is missing.

```sh
dev/container/build-rootfs.sh host
dev/container/build-rootfs.sh client
dev/compositor/build.sh                # builds roamer-compositor
dev/compositor/build.sh test -p roamer-compositor
dev/e2e/run.sh
dev/container/build-rootfs.sh windows  # for the Windows programs, about 4 GB more
dev/windows/build.sh                   # builds roamer-agent.exe and roamer.exe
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

Every run that passes keeps its programs for download, at the bottom of its page
on GitHub: `roamer`, `roamer-agent` and `roamer-gui` for Linux and Windows, and
`roamer-compositor` for Linux hosts. Keep `roamer-viewer` in the same folder as
the program that it came with. The Linux programs need glibc 2.39 or newer,
as in Debian 13 or Ubuntu 24.04. The compositor also needs the packages in
[docs/linux-host.md](docs/linux-host.md) and version 61 of libavcodec, as in
Debian 13.

## Licence

| Part | Licence |
|---|---|
| `roamer-compositor`, in `crates/compositor` | GNU General Public License, version 3 or any later version. See [its LICENSE](crates/compositor/LICENSE) |
| The font [Allo](https://allo.joshpuckett.me) by Josh Puckett, in `crates/gui/fonts` | SIL Open Font License 1.1. See [OFL.txt](crates/gui/fonts/OFL.txt) |
| Everything else | Apache License 2.0. See [LICENSE](LICENSE) |

The compositor uses FFmpeg's libavcodec from the host. Many distributions, Debian
among them, build that with parts under the GPL, such as x264. A built compositor
that comes with those libraries is under the GPL anyway, so its source is too.

The agent starts the compositor as a separate program and shares no code with it.
