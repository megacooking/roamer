# Develop Roamer

[AGENTS.md](../AGENTS.md) has the rules for changes, and which tests a change needs.

## Build

You can also build Roamer. The guides say how to install each part by hand:
[Linux host](linux-host.md#by-hand), [Windows host](windows-host.md#by-hand)
and [Windows client](windows-client.md#by-hand). For a Linux client, you need
Rust 1.89 or newer, and 1.100 or newer for the window. On Debian:

```sh
sudo apt install build-essential pkgconf libfontconfig-dev libfreetype-dev libxkbcommon-x11-dev
cargo build --release -p roamer-cli -p roamer-viewer -p roamer-gui
target/release/roamer setup
```

Leave out the packages and `roamer-gui` if you only want the commands, and copy
the two others into `~/.local/bin`.

## Test

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

These commands leave out `roamer-compositor` and `roamer-gui`, because they need
more packages. Add `-p roamer-gui` for the window. On Linux, the tests of the viewer
decode video, so they need the libavcodec of FFmpeg 5 to 9.

The end-to-end test runs real apps in two containers, and never on your own desktop.
The Wayland desktop in it is [dev/desk](../dev/desk), which is only for these tests. The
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
dev/windows/build.sh                   # builds the programs for Windows. See docs/windows-client.md for the window
dev/windows/test.sh                    # runs their tests in Wine
dev/e2e/windows.sh                     # the agent in Wine with the client for Linux
WINDOWS=1 dev/e2e/run.sh               # the client for Windows, in Wine
WINDOWS=1 dev/e2e/windows.sh           # both in Wine
dev/container/clean.sh                 # deletes the containers
```

[dev/smooth/run.sh](../dev/smooth/run.sh) measures how smooth a game is on a good and on a
wireless network, which it makes up. It needs a GPU and a computer with nothing else to do.

GitHub runs all but that for every push to `main` and every pull request, and once
a week. See [ci.yml](../.github/workflows/ci.yml). It also checks the licences and
known security holes of all dependencies, with the rules in [deny.toml](../deny.toml).
It has no GPU and no Windows Pro, so those stay to be checked by hand. Wine cannot draw
the window. So the CI opens it on Windows Server, and keeps pictures of it as
`window-on-windows`.

Every run that passes keeps one download for Linux and one for Windows, made by
[dev/bundle.sh](../dev/bundle.sh). The CI also sets both up and undoes that, for Windows on
Windows Server.

## Licences

| Part | Licence |
|---|---|
| `roamer-compositor`, in `crates/compositor` | GNU General Public License, version 3 or any later version. See [its LICENSE](../crates/compositor/LICENSE) |
| The font [Allo](https://allo.joshpuckett.me) by Josh Puckett, in `crates/gui/fonts` | SIL Open Font License 1.1. See [OFL.txt](../crates/gui/fonts/OFL.txt) |
| The icons of [Lucide](https://lucide.dev), in `roamer-gui` | ISC License and MIT License. See [ICONS.txt](../dist/licenses/ICONS.txt) |
| Everything else | Apache License 2.0. See [LICENSE](../LICENSE) |

The compositor uses FFmpeg's libavcodec from the host. Many distributions, Debian
among them, build that with parts under the GPL, such as x264. A built compositor
that comes with those libraries is under the GPL anyway, so its source is too.

The agent starts the compositor as a separate program and shares no code with it.
A download has the licence of each program, and of all libraries in them, in its
folder `licenses`.
