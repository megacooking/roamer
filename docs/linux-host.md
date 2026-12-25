# Set up a Linux host

A host runs the apps. Set it up as the user whose apps you want to use. Never run the
agent as root. It refuses.

1. Get [the download](using.md#set-up), unpack it, and start `roamer-gui`. Choose
   **Let others use apps of this computer**. On a computer without a desktop, run
   `./roamer agent setup` instead.
2. It lists what the computer needs. Click **Set up**. That copies the programs to
   `~/.local/bin` and adds a service to your account. It changes nothing outside of it.
3. Packages, the firewall and staying on without a login need root. For each of them
   that is missing here, it shows the command. Run those that you want.
4. [Choose the apps](#choose-the-apps), and pair.

The compositor in the download is built for Debian 13. If the step **Packages for the
apps** still says **Missing** after its command, your system has another FFmpeg. Then
build it as below.

For video with the GPU, see [the packages](#1-install-the-packages-system) for it.

## By hand

These steps are for Debian trixie. Those marked **system** change the computer.
"Remove everything" at the end undoes each of them.

### 1. Install the packages (system)

To build it:

```sh
sudo apt install git build-essential pkgconf libclang-dev \
  libavcodec-dev libgbm-dev libxkbcommon-dev
```

To run it:

```sh
sudo apt install xwayland libegl1 libgles2 libgl1-mesa-dri xkb-data dbus-daemon \
  adwaita-icon-theme fonts-dejavu-core
sudo apt install pipewire wireplumber          # for sound. Without them apps are silent
```

To encode video with the GPU. Without it, the CPU does that:

```sh
sudo apt install intel-media-va-driver         # Intel
sudo apt install mesa-va-drivers               # AMD
```

An NVIDIA card encodes with NVIDIA's own driver, from its packages
`libnvidia-encode1` and `libcuda1`.

Write down which packages apt says are new. You need the list to undo this step.

You also need Rust 1.94 or newer, for example from <https://rustup.rs>.

### 2. Install the agent and the compositor

The compositor shows the windows of the apps. The agent looks for it in its own
directory.

```sh
cargo build --release -p roamer-cli -p roamer-compositor
install -D -t ~/.local/bin target/release/roamer target/release/roamer-compositor
install -D -m 644 dist/roamer-agent.service ~/.config/systemd/user/roamer-agent.service
systemctl --user daemon-reload
systemctl --user enable --now roamer-agent
```

A user service stops when you log out. To keep it running with nobody logged in,
and to start it at boot (**system**):

```sh
sudo loginctl enable-linger "$USER"
```

### 3. Open the port (system, only with a firewall)

The agent listens on UDP port 47600. Debian has no firewall by default. If you
use one, open the port, and only to your own network if you can.

```sh
sudo ufw allow proto udp from 192.168.1.0/24 to any port 47600   # your own network
```

## Choose the apps

```sh
roamer agent apps
roamer agent publish org.kde.kate firefox-esr
```

Clients see and start only what you publish. **A terminal or a file manager can
start everything else.** Publish those only if you want that.

You can also do this, and pair, on the page **This computer** of
[the window](using.md#the-gui).

## Choose the video encoder

Roamer's own viewer gets everything as video, and FreeRDP gets videos and games that way.
By default the agent takes the first encoder that works on this computer. To see all of
them, and to choose another one:

```sh
roamer agent encoder
roamer agent encoder nvenc
roamer agent encoder auto              # back to the default
```

| Name | What encodes |
|---|---|
| `vaapi` | An Intel or AMD GPU |
| `nvenc` | An NVIDIA GPU |
| `x264` | The CPU |

With Roamer's own viewer, the CPU always encodes windows below 640x480 pixels, and what
shines through. GPUs encode only a few videos at the same time.

### HEVC and AV1

These newer codecs show the same with fewer bits, so a game looks better on a slow network.
Only a GPU encodes them here, and `roamer agent encoder` says which it has. FreeRDP gets
H.264 only.

By default, Roamer's own viewer gets the best codec that both computers do fast enough.
For that, the viewer decodes a picture of each when it starts. With VAAPI this is HEVC, and
with NVENC it is AV1. A client that does not decode it with its graphics card gets H.264,
and so does a Windows client for now. To choose one yourself:

```sh
roamer agent encoder --codec hevc      # or h264, av1
roamer agent encoder --codec automatic # back to the default
```

A client that cannot decode the chosen codec at all gets H.264 as well. The log of the
session says what a client gets, and why.

We measured this with an Intel GPU and an NVIDIA RTX 40, in 1080p at 60 Hz. The bits are those
that a codec saves for the same picture (SSIM), against H.264 of the same encoder, and
the other numbers are from [dev/smooth/run.sh](../dev/smooth/run.sh) without delays in the
network, where the graphics card decodes. A `*` marks what Roamer takes by default.

| Encoder and codec | Bits saved, game | Bits saved, text | New pictures per second | Time to encode |
|---|---|---|---|---|
| VAAPI, H.264 | | | 60.1 | 7.2 ms |
| VAAPI, HEVC `*` | 34 % | 61 % | 60.1 | 6.6 ms |
| NVENC, H.264 | | | 58.9 | 15.7 ms |
| NVENC, HEVC | 23 % | 15 % | 57.8 | 16.5 ms |
| NVENC, AV1 `*` | 24 % | 49 % | 59.4 | 14.0 ms |

The same NVIDIA GPU also decoded in the rows with NVENC. If something else decodes, H.264
and AV1 reach 60.1, and HEVC 59.1. So HEVC with NVENC is there for those who choose it.

The choice counts for apps that start from now on. You can also make it on the page
**This computer** of [the window](using.md#the-gui). If the chosen encoder
stops working, for example after a driver update, apps use the next one that works.
The session's log says so.

If the service has its own `--gpu` option, give the command the same one. The
window always looks for encoders with `--gpu auto`.

## Set up the video encoder

The defaults suit a network at home, also a wireless one. A game that moves a lot gets up
to 30 Mbit/s, and text looks as good as without that limit. On a cable, `--max-bitrate
60000` makes games look better. To change how the encoder works:

```sh
roamer agent encoder                                              # what is set now
roamer agent encoder --max-bitrate 15000                          # for a slow network
roamer agent encoder --preset slow --qp 20                        # looks better
roamer agent encoder --reset                                      # back to the defaults
```

| Setting | Default | What it does |
|---|---|---|
| `--codec` | `automatic` | `h264`, `hevc` or `av1`. See [above](#hevc-and-av1) |
| `--rate-control` | `quality` | `quality` gives every picture the bits that it needs, but with a GPU no more than `--max-bitrate`. `constant` and `variable` keep to a bitrate |
| `--qp` | 23 | The quality, from 1 to 51 for each codec. Lower looks better and takes more bits |
| `--bitrate` | 20000 | In kbit/s, for each window |
| `--max-bitrate` | 30000 | In kbit/s, for `quality` and `variable`. The CPU keeps to it only for `variable` |
| `--buffer` | 100 | In milliseconds. How long a picture may go over the bitrate |
| `--min-qp`, `--max-qp` | 0, 51 | The best and the worst quality, for a bitrate |
| `--preset` | `automatic` | From `slowest` to `fastest`. Automatic is `faster` with NVENC, `fastest` with x264, and what the driver takes with VAAPI |
| `--b-frames` | 0 | From 0 to 4. See below |
| `--keyframe-interval` | 0 | In pictures. With 0 only the first one is a keyframe |
| `--profile` | `automatic` | `baseline`, `main` or `high`, for H.264 |
| `--coder` | `automatic` | For H.264. `cabac` takes fewer bits, `cavlc` less work |
| `--references` | 0 | How many older pictures a new one can build on, up to 16 |
| `--adaptive-quantization` | `automatic` | `on` gives more bits to flat areas. Not with VAAPI, and with x264 only for a bitrate |
| `--lookahead` | 0 | In pictures, up to 32, for a bitrate. Not with VAAPI |
| `--threads` | 0 | For each window, if the CPU encodes |
| `--options` | | Any other option of the encoder in FFmpeg, for example `--options "multipass=qres temporal-aq=1"` with `nvenc` |

`ffmpeg -h encoder=h264_nvenc`, `hevc_vaapi` or `libx264` lists what `--options` can have.
The names differ, so choose the encoder as well. A codec whose encoder lacks such an option
is not used.

**B-frames and lookahead add delay**, because the encoder waits for later pictures. With
x264, everything is seen at least as many pictures later as there are B-frames, and
lookahead adds its own number. NVENC makes B-frames without that delay, but not for HEVC,
and its lookahead costs 5 pictures more than its number. A GPU without B-frames ignores the
setting. FreeRDP cannot show pictures that come later, so both count only for Roamer's own
protocol. These two and `--keyframe-interval` count pictures, so on a screen with 120 Hz they
take half the time that they take on one with 60 Hz. Bitrates and the buffer do not change.

All of this counts for apps that start from now on. The same settings are on the page
**This computer** of [the window](using.md#the-gui), behind **Settings**. If an
encoder does not take them, the command and the page say why, and it works with the
defaults. What shines through always has the default quality.

## Choose who snaps windows

When you drag a window of an app, the desktop of the client moves it, and snaps it as it
does with all windows. Not every desktop can snap windows, so this computer can do it
instead: a window that you drag to an edge of the screen takes that half, at a corner a
quarter, and at the top the whole screen.

```sh
roamer agent snapping                  # shows the choice
roamer agent snapping host
roamer agent snapping client           # back to the default
```

| Name | Who moves and snaps windows | Choose it when |
|---|---|---|
| `client` | The desktop of the client, with its own settings | The desktop of the client snaps windows. This is the default |
| `host` | This computer, the same way for every client | The desktop of the client does not snap windows, or not the way you want |

The choice counts for apps that start from now on, and apps that run keep the one that
they began with. You can also make it on the page **This computer** of
[the window](using.md#the-gui).

How far a window is behind the pointer in a drag, as we measured it:

| Delay of the network, both ways | 0 ms | 20 ms | 50 ms |
|---|---|---|---|
| FreeRDP, `host` | 9 to 16 ms | 32 ms | 64 ms |
| FreeRDP on Linux, `client` | 1 ms | 1 ms | 1 ms |
| Roamer's own viewer on Windows, `host` | 0 ms | 0 ms | 0 ms |

On Windows, `client` does not make a drag more direct: it begins one round trip late, and
the window keeps that distance from the pointer until the end.

On a Wayland desktop, Roamer's own viewer always leaves it to the desktop. Wayland does
not let a program place its own windows.

## Options

Put options into the service with `systemctl --user edit roamer-agent`:

```ini
[Service]
ExecStart=
ExecStart=%h/.local/bin/roamer agent serve --scale 150
```

- `--scale 150` makes text larger for a client with a high-resolution screen.
  It works for GTK and Qt apps. xterm, for example, ignores it.
- `--max-fps 60` keeps a client with a faster screen to 60 pictures in a second, which
  saves work and bits. Without it, Roamer's own viewer gets as many as
  [its screen shows](using.md#fast-screens), and FreeRDP 60. A higher number counts for
  FreeRDP, too.
- `--gpu none` keeps sessions off the GPU. `--gpu /dev/dri/renderD129` chooses
  one of several. By default sessions use the first that works.
- `--listen 192.168.1.5:47600` listens on one address only.

## Look for problems

```sh
journalctl --user -u roamer-agent
```

Each running session has a directory in `$XDG_RUNTIME_DIR/roamer`,
with the compositor's log in `compositor.log`. It says what encodes video, and
after `another rate` how many pictures a window gets if the client has a
[fast screen](using.md#fast-screens).

**Slow or uneven pictures?** The user who runs the agent has to be able to open the
GPU. Somebody who is logged in at the screen always can. For an agent that runs
without a login, add the user to the group (**system**):

```sh
sudo adduser "$USER" render            # undo with: sudo deluser "$USER" render
```

**No sound?** The agent's log says `this session has no sound` if PipeWire is
missing. An app that knows only ALSA also needs the package `pipewire-alsa`.

## Update

With the download, do the setup again from the new one. The old agent runs on until you
restart it, and the setup shows the command. By hand, build both programs again. Restarting the agent ends all sessions, so save your
work first:

```sh
cargo build --release -p roamer-cli -p roamer-compositor
systemctl --user stop roamer-agent
install -D -t ~/.local/bin target/release/roamer target/release/roamer-compositor
systemctl --user start roamer-agent
```

**From a version with the command `roamer-agent`:** that is `roamer agent` now. The setup
changes it in the service, also in options that you have added, and removes the old
program. The paired computers and the published apps stay. By hand, stop the service
and install both programs as above. Then replace `roamer-agent serve` with `roamer agent
serve` in the service and in its options, and start it again:

```sh
install -m 644 dist/roamer-agent.service ~/.config/systemd/user/roamer-agent.service
systemctl --user edit roamer-agent     # only if you have added options
systemctl --user daemon-reload
rm ~/.local/bin/roamer-agent
systemctl --user start roamer-agent
```

## Remove everything

This ends all sessions. Save your work first. The setup undoes itself, with **Undo** in the
window or with `roamer agent setup --undo`. By hand:

```sh
systemctl --user disable --now roamer-agent
rm ~/.config/systemd/user/roamer-agent.service
rm ~/.local/bin/roamer-compositor
rm ~/.local/bin/roamer                 # not if you also use apps of other computers here
rm -rf ~/.config/systemd/user/roamer-agent.service.d
systemctl --user daemon-reload
rm -r ~/.local/state/roamer/agent      # the key, the paired clients and the list of apps
```

Then undo the system changes that you made:

```sh
sudo loginctl disable-linger "$USER"
sudo ufw delete allow proto udp from 192.168.1.0/24 to any port 47600
sudo deluser "$USER" render
sudo apt purge PACKAGES                        # the new ones from step 1
```
