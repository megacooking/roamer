# Set up a Linux host

A host runs the apps. These steps are for Debian trixie. Run them on the host,
as the user whose apps you want to use. Never run the agent as root. It refuses.

Steps marked **system** change the computer. "Remove everything" at the end
undoes each of them.

## 1. Install the packages (system)

To build Weston and the agent:

```sh
sudo apt install git build-essential meson ninja-build pkgconf \
  libwayland-dev wayland-protocols libxkbcommon-dev libpixman-1-dev \
  libinput-dev libevdev-dev libudev-dev libdrm-dev libcairo2-dev \
  libpango1.0-dev libpng-dev libjpeg-dev libwebp-dev librsvg2-dev \
  libglib2.0-dev libdbus-1-dev libssl-dev freerdp3-dev libwinpr3-dev \
  libpulse-dev libxcb1-dev libxcb-composite0-dev libxcb-xfixes0-dev \
  libxcb-xkb-dev libxcb-shape0-dev libx11-dev libx11-xcb-dev libxcursor-dev
```

To run it:

```sh
sudo apt install xwayland libegl1 libgl1-mesa-dri xkb-data dbus-daemon adwaita-icon-theme
sudo apt install pipewire wireplumber          # for sound. Without them apps are silent
```

Write down which packages apt says are new. You need the list to undo this step.

You also need Rust 1.89 or newer, for example from <https://rustup.rs>.

## 2. Build Weston (system)

The agent needs a patched Weston. It goes into a directory of its own, and a
Weston from Debian is not touched.

```sh
sudo install -d -o "$USER" /opt/weston
weston/build.sh
```

## 3. Install the agent

```sh
cargo build --release -p roamer-agent
install -D target/release/roamer-agent ~/.local/bin/roamer-agent
install -D -m 644 dist/roamer-agent.service ~/.config/systemd/user/roamer-agent.service
systemctl --user daemon-reload
systemctl --user enable --now roamer-agent
```

A user service stops when you log out. To keep it running with nobody logged in,
and to start it at boot (**system**):

```sh
sudo loginctl enable-linger "$USER"
```

## 4. Open the port (system, only with a firewall)

The agent listens on UDP port 47600. Debian has no firewall by default. If you
use one, open the port, and only to your own network if you can.

```sh
sudo ufw allow proto udp from 192.168.1.0/24 to any port 47600   # your own network
```

## 5. Choose the apps

```sh
roamer-agent apps
roamer-agent publish org.kde.kate firefox-esr
```

Clients see and start only what you publish. **A terminal or a file manager can
start everything else.** Publish those only if you want that.

## Options

Put options into the service with `systemctl --user edit roamer-agent`:

```ini
[Service]
ExecStart=
ExecStart=%h/.local/bin/roamer-agent serve --scale 150
```

- `--scale 150` makes text larger for a client with a high-resolution screen.
  It works for GTK and Qt apps. xterm, for example, ignores it.
- `--listen 192.168.1.5:47600` listens on one address only.

## Look for problems

```sh
journalctl --user -u roamer-agent
```

Each running session has a directory in `$XDG_RUNTIME_DIR/roamer`,
with Weston's log in `weston.log`.

**No sound?** The agent's log says `this session has no sound` if PipeWire is
missing. An app that knows only ALSA also needs the package `pipewire-alsa`.

## Update

Build Weston and the agent again as in steps 2 and 3. Restarting the agent ends
all sessions, so save your work first:

```sh
weston/build.sh
cargo build --release -p roamer-agent
systemctl --user stop roamer-agent
install -D target/release/roamer-agent ~/.local/bin/roamer-agent
systemctl --user start roamer-agent
```

## Remove everything

This ends all sessions. Save your work first.

```sh
systemctl --user disable --now roamer-agent
rm ~/.config/systemd/user/roamer-agent.service ~/.local/bin/roamer-agent
rm -rf ~/.config/systemd/user/roamer-agent.service.d
systemctl --user daemon-reload
rm -r ~/.local/state/roamer/agent      # the key, the paired clients and the list of apps
rm -rf ~/.cache/roamer/weston-src      # Weston's source
```

Then undo the system changes that you made:

```sh
sudo loginctl disable-linger "$USER"
sudo ufw delete allow proto udp from 192.168.1.0/24 to any port 47600
sudo rm -r /opt/weston
sudo apt purge PACKAGES                        # the new ones from step 1
```
