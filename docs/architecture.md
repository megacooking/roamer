# Architecture

```
 your computer                                 the host
 ┌────────────────────────────┐                ┌──────────────────────────────┐
 │ roamer                     │      QUIC      │ roamer-agent                 │
 │   client core ─────────────┼────────────────┼─ checks ── backend           │
 │      │ 127.0.0.1:random    │  UDP 47600     │               │ Unix socket  │
 │   FreeRDP                  │                │        compositor ── the app │
 └────────────────────────────┘                └──────────────────────────────┘
```

Backends and viewers are programs in processes of their own. On Windows the
backend is Remote Desktop. On Linux it is `roamer-compositor`, which is built
from the libraries Smithay (Wayland), IronRDP (RDP) and FFmpeg (video). The viewer
is FreeRDP, as `xfreerdp3` on Linux and as `sdl-freerdp.exe` on Windows. This
project contains no cryptography.

| Crate | What it does |
|---|---|
| `roamer-protocol` | Messages, QUIC with pinned certificates, pairing |
| `roamer-agent` | The service on the host. All access checks are in `server.rs` |
| `roamer-compositor` | Shows the windows of Linux apps over RDP |
| `roamer-client-core` | Everything a client needs |
| `roamer-cli` | The command `roamer` |
| `roamer-gui` | The window for both sides |

## Protocol

There are five requests: pair, list apps, launch, list sessions and close. Each
one uses a stream of its own. Every message names the protocol version, and the
agent answers a version that it does not know with an error that says so.

The reply to launch names a backend and carries its connection details. The
client looks for a viewer with that name. The agent does not look into the
details, and a new kind of backend does not change the protocol. The list of
sessions has the same details, so a client can connect again later.

A sixth kind of stream, the tunnel, carries the bytes of the backend. The client
names a session in it, never an address.

A new backend implements the trait `Backend` in the agent, and a new viewer the
trait `Viewer` in the client core.

## Security

**Connection.** QUIC with TLS 1.3 from `quinn` and `rustls`. Both sides have a
certificate that they made themselves. Each accepts only the certificate it saw
when they paired. No certificate authority is involved.

**Pairing.** The host's owner asks the agent for a code. It has 8 characters,
lasts 5 minutes and allows 3 attempts. `opaque-ke`, an implementation of OPAQUE
(RFC 9807), checks the code without sending it. The fingerprints of both
certificates go into the calculation. Someone in the middle has other
certificates, so the calculation fails even with the right code. An attempt is
used up on disk before the agent answers.

**Requests.** A client sends an app ID or a session ID and nothing else. The
agent looks for it in the published list. It has no request for a command, a
path, an argument or an address.

**RDP on the host.** The compositor lets in everyone who reaches its RDP socket,
so the socket is the thing to protect. The agent opens a Unix socket in a
directory that only the user can open, and the compositor inherits it. The
compositor opens no network port.

**RDP on the client.** FreeRDP connects to a random port on 127.0.0.1. The port
accepts one connection, and it must come from the same user. Each session has a
new RDP certificate, and FreeRDP accepts no other.

**What this does not protect against.** A paired client can do on the host what
the published apps can do. Another program of the same user, on either side, can
reach the sessions. Root can too. On a Windows client, another user of that
computer can put defaults for FreeRDP into `C:\ProgramData\FreeRDP`, because
Windows lets every user write there.

**Windows logins.** The agent tells the client which account to use, and never
sees the password. It is in the client's keychain, under the fingerprint of the
host, and FreeRDP reads it from a pipe. After a refused login the client does
not try again by itself, because Windows locks accounts.

**RemoteApp.** Publishing an app adds its path to Windows' list `TSAppAllowList`.
The arguments of its shortcut are fixed there, and all others are ignored. The
agent never sets `fAllowUnlistedRemotePrograms`, and warns in its log if it is
set. The tunnel leads to Remote Desktop itself, so **a paired client that knows
the Windows password can also open the whole desktop** of that account. Without
the password it gets nothing.

**The Windows service** runs as the system, because signing somebody out needs
that. Only the system and administrators can open its directory. It starts no
apps. Windows does that, as the account that signs in.

## Linux sessions

Every launch makes a session with its own compositor, runtime directory and D-Bus
session. A shared D-Bus would let a single-instance app open its window on the
host's own desktop.

The compositor starts first and says when apps can connect. Then the agent starts
`dbus-daemon` and then the app. The app's `Exec` line is split by the rules of
the Desktop Entry Specification and started directly, without a shell.

A session ends when its app has ended, when a client closes it, or when the agent
stops. A lost connection does not end it. Some apps leave their window to a D-Bus
service and exit. Then the session lasts as long as something is connected to its
displays.

### Sound

Each session has its own PipeWire and WirePlumber. They know no sound card, and
do not read or change the user's own settings. So an app cannot play on the
host's speakers, and sessions do not hear each other. Apps find PipeWire, or its
PulseAudio interface, in the session's runtime directory.

PipeWire writes the sound into a pipe. The compositor reads it and sends it
uncompressed over RDP, about 1.4 Mbit/s and only while something plays. While no
client is connected, the sound is thrown away. If the network stalls, late sound
is dropped instead of played later.

### The compositor

It speaks Wayland to apps, starts Xwayland for X11 apps, and sends every window
separately (RAIL). There is no desktop and no output. A few threads share the
work:

| Thread | What it does |
|---|---|
| main | Wayland, X11, windows and input. Never waits for the client |
| present | Finds what has changed, encodes it and sends it |
| pixels | Helps to compare and compress pictures, one thread for each core |
| rdp | The connection |

**Pictures.** Apps draw with the GPU, and the picture stays there until it is
encoded. The compositor compares each new picture with the last one and sends
only what differs. Text and other still parts are sent without loss. A part that
keeps changing, such as a video or a game, becomes H.264, encoded by the GPU if
it can. Once such a part stands still, it is sent again without loss.

**Encoders.** Only the compositor knows them. `roamer-compositor encoders` tries
each one and says what works. The agent shows that list and stores the name that
the owner chooses. If the chosen one fails later, the compositor takes the next.

**Pace.** An app gets the signal to draw its next picture when the client can
take one. A slow network lowers the frame rate and does not build up a delay.

**Games.** A game that takes the pointer gets the movement of the mouse itself,
so it can turn without end. RDP has this only for a whole screen. While a game
holds the pointer, the client therefore shows the session as one screen instead
of separate windows. The windows come back when the game lets go. FreeRDP's
client for Windows reports only what the pointer does. The compositor puts that
pointer into the middle of the screen, and SDL, its library for windows, then
switches to the movement of the mouse.

**Dragging.** The compositor moves a window itself for the first few pixels, and
then hands the drag to the client's window manager. That one snaps the window to
an edge, with its own preview, layouts and settings, and reports where the window
is. The compositor tells the app that it is tiled and remembers the size from
before. When the user pulls the window off the edge, the compositor gives it that
size back and hands the drag over again.

xfreerdp3 reports nothing while a drag goes on that the host has started. So the
host ends its part after 100 ms, and the window manager drags on. FreeRDP's client
for Windows needs the drag to go on until the button is up. Windows of a fixed
size are not handed over.

**Unsafe code** is needed for FFmpeg, OpenGL and the memory that apps share. It
is in `video.rs`, `gpu.rs`, `pixels.rs` and two lines of `main.rs`.

**Clipboard.** Text, HTML and pictures go both ways. Data moves only when
somebody pastes. A client learns that something was copied, and what kind of data
it is.

### Known limits

- Sound arrives about a quarter of a second late, which shows in videos. Most of that is the
  buffer of xfreerdp3.
- Microphones do not work.
- With several windows in one session, switching to another one with Alt+Tab or
  the taskbar may leave the keyboard with the old one. A click fixes it.
  xfreerdp3 3.34 does not tell the host about the switch.
- An app cannot bring one of its windows to the front by itself. xfreerdp3 3.34
  ignores the order of windows that the host sends.
- All windows have the same icon in the taskbar.
- A drag starts on the client one round trip through the network late. If it is
  over by then, the window moves but does not snap. In a fast drag, the pointer
  is a little away from where it took hold of the window.
- Files cannot be copied to the other side.
- Gamepads do not work, because xfreerdp3 does not pass them on.
- `--scale` uses the scaling of GTK and Qt. Other apps ignore it.
- Two sessions of one app share its settings and files. Firefox, for example,
  needs a second profile for that.
- An app that hands over to a D-Bus service can leave its session running after
  its last window is closed. `roamer close` ends it.

## Windows sessions

Windows Pro has one session for each account and one active user. So all apps
share a session, and the agent has at most one. A launch only answers with the
connection details. Windows starts the app when FreeRDP connects.

The agent asks Windows who is signed in, for every request. If it is somebody
else, the client has to confirm. If Windows does not answer, nothing starts. The
session counts as ended once the account is signed out, or if nobody connects for
10 minutes after a launch.

`close` signs the account out. If it was signed in before the first launch, the
agent refuses, because other work may be open there.

The certificate of Remote Desktop comes from Windows' certificate store when a
session is launched or listed. The client gets it over the pinned connection.

The code that calls Windows is in `windows/system.rs`. That file and
`windows/service.rs` hold the only unsafe code of the agent. Wine cannot run two
of the calls, those that list who is signed in and that sign somebody out.

## The window

`roamer-gui` is made with GPUI and GPUI Kit. It links `roamer-client-core` for
other computers and `roamer-agent` for this one, and adds nothing to the protocol.

**Other computers.** While the page of a host is open, it asks that host for its
apps and sessions every 3 seconds, over one connection. Each app that it shows has
a connection of its own, as with `roamer`. They belong to the program and not to
the window, so they outlast it.

**This computer.** The window reads and writes the files of the agent, as
`roamer-agent publish` does, and the agent notices. It starts and stops the agent
through systemd or the service manager of Windows. There is no channel to the
running agent, so there is none to protect. On Windows only an administrator can
open these files, and so the page works only for one.

**Fonts.** Allo has an axis for roundness, but GPUI only sets the weight of a
font. `dev/gui/fonts.py` makes four fixed fonts from it: bold with all the
roundness for the wordmark, and three weights without any for the rest. They are
in the program, so it also runs on a computer without a single font. Only text in
a script that Allo lacks, such as the name of an app, needs a font of the system.

**Tests.** With the feature `driver`, a debug build takes clicks and keys from its
standard input. `dev/e2e/gui.py` uses that. A release build cannot.

## The client on Windows

It is the same program with another viewer. Windows has a viewer of its own,
`mstsc`. But since April 2026 it asks before it opens a connection file, with the
clipboard turned off by default. It also has no option to refuse every
certificate but one.

FreeRDP has no official programs for Windows, so `roamer install-freerdp` takes
them from MSYS2, for the current user only. `packages.lock` is a part of
`roamer.exe` and names every package with its SHA-256. The folder of FreeRDP gets
a copy of that list last. If the copy is missing or differs, FreeRDP counts as not
installed.

MSYS2 kept old packages for more than a year when this was written. Run
`dev/windows/update-freerdp.py` before they are gone.

FreeRDP does Windows logins itself, as on Linux, instead of leaving them to
Windows. That way both clients behave the same, and Wine can test it.

`local/windows.rs` and `background/windows.rs` hold the only unsafe code of the
client. The first asks Windows which user a connection to the local port belongs
to. The second separates an app in the background from its terminal.
