# Architecture

```
 your computer                                 the host
 ┌────────────────────────────┐                ┌──────────────────────────────┐
 │ roamer                     │      QUIC      │ roamer-agent                 │
 │   client core ─────────────┼────────────────┼─ checks ── backend           │
 │      │ pipe, or            │  UDP 47600     │               │ Unix socket  │
 │      │ 127.0.0.1:random    │                │               │              │
 │   roamer-viewer or FreeRDP │                │        compositor ── the app │
 └────────────────────────────┘                └──────────────────────────────┘
```

Backends and viewers are programs in processes of their own. On Windows the
backend is Remote Desktop. On Linux it is `roamer-compositor`, which is built
from the libraries Smithay (Wayland), IronRDP (RDP) and FFmpeg (video). There are
two viewers: `roamer-viewer` for Linux hosts on a Wayland desktop, and FreeRDP for
the rest, as `xfreerdp3` on Linux and as `sdl-freerdp.exe` on Windows. This project
contains no cryptography.

| Crate | What it does |
|---|---|
| `roamer-protocol` | Messages, QUIC with pinned certificates, pairing |
| `roamer-agent` | The service on the host. All access checks are in `server.rs` |
| `roamer-compositor` | Runs Linux apps, and sends their windows to either viewer |
| `roamer-viewer` | Shows the windows of a Linux host on a Wayland desktop |
| `roamer-client-core` | Everything a client needs |
| `roamer-cli` | The command `roamer` |
| `roamer-gui` | The window for both sides |

## Protocol

There are five requests: pair, list apps, launch, list sessions and close. Each
one uses a stream of its own. Every message names the protocol version, and the
agent answers a version that it does not know with an error that says so.

The reply to launch names a backend and carries its connection details. A session
can offer more than one, and Linux hosts offer `rdp` and `stream`. The client
takes the first viewer that knows one of them and works on this computer. The
agent does not look into the details, and a new kind of backend does not change
the protocol. The list of sessions has the same details, so a client can connect
again later.

A sixth kind of stream, the tunnel, carries the bytes of an RDP connection. A
seventh begins the messages of [`stream`](#without-rdp). The client names a session
in both, never an address.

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

**The socket on the host.** The compositor lets in everyone who reaches its
socket, with RDP and without, so the socket is the thing to protect. The agent opens a Unix socket in a
directory that only the user can open, and the compositor inherits it. The
compositor opens no network port.

**The viewer** `roamer-viewer` has no part in this. It gets one end of a socket
pair as its standard input and opens no connection. The client core keeps the
connection to the agent, with the checks above.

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
uncompressed, about 1.4 Mbit/s and only while something plays. While no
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
| rdp | The connection with FreeRDP |
| viewer | The connection with `roamer-viewer` |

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

**Games with FreeRDP.** A game that takes the pointer gets the movement of the mouse itself,
so it can turn without end. RDP has this only for a whole screen. While a game
holds the pointer, the client therefore shows the session as one screen instead
of separate windows. The windows come back when the game lets go. FreeRDP's
client for Windows reports only what the pointer does. The compositor puts that
pointer into the middle of the screen, and SDL, its library for windows, then
switches to the movement of the mouse.

**Dragging with FreeRDP.** The compositor moves a window itself for the first few pixels, and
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

### Without RDP

`roamer-viewer` and the compositor speak a protocol of their own, `stream`. It is
in `roamer_protocol::stream`, and what carries it in `lanes`.

Why there are two: with 1 % of all packets lost and 20 ms one way, a video of
1280x720 kept 60 pictures/s here and 54 with xfreerdp3, and 99 % of them were
younger than 56 ms instead of 116 ms. Over 10 Mbit/s it was 60 and 50 pictures/s.
On a good network both are alike. FreeRDP is still needed for Windows hosts,
Windows clients and X11 desktops.

**One socket.** The first byte tells the compositor whether a viewer or an RDP
client comes. A new connection of either kind replaces the old one, so a session
can move between them.

**Lanes.** Every message belongs to a lane: one for control, one for sound, one
for each window and so on. Messages of a lane arrive in order, but a lane never
waits for another. Each message is a QUIC stream of its own. So a packet that is
lost delays one window at most, while RDP is a single stream that stops as a whole.

**Lost packets** are often repaired without asking again. Next to a message go
Reed-Solomon shards in datagrams, and enough of them replace what is missing. QUIC
still sends the lost packet again in case they were too few.

**Speed.** All connections use the BBR algorithm, also those with RDP. QUIC's
default, Cubic, takes every lost packet for a full network and slows down.

**Windows.** Each window of an app is a Wayland window of the desktop, and each
menu a popup. The desktop decides where they are, as with all its apps, and draws
the title bars. If it draws none, as GNOME, the compositor does. When a drag starts
in the app, at the header bar for example, the viewer hands it to the desktop.
After a reconnect a snapped window gets its old size, because no app may choose
its place in Wayland.

**Games** get the movement of the mouse through Wayland's own protocols for that.
Their window stays a window.

**Decoding.** The viewer loads the FFmpeg and the PulseAudio library of the system
when it needs them. So one program works with FFmpeg 5 to 9 (libavcodec 59 to 63).
Without FFmpeg it tells the host, which then sends everything without loss.

**Unsafe code** of the viewer is in `h264.rs`, `speakers.rs` and `window.rs`, for
these two libraries and the memory that it shares with the desktop.

### Known limits

- Microphones do not work.
- Files cannot be copied to the other side.
- HTML and pictures that an X11 app of the host has copied do not arrive. Text
  does. Smithay 0.7.1 looks for their type in the wrong place. Its development
  version does not.
- Windows are drawn for a screen without scaling, and a Wayland desktop enlarges
  them. So they have the right size there, but are a little blurred. `--scale`
  makes everything larger, in the apps that use GTK or Qt.
- A drag that starts in the app begins one round trip through the network late. If
  it is over by then, the window does not snap. In a fast drag, the pointer is a
  little away from where it took hold of the window.
- Gamepads do not work.

Only with FreeRDP:

- Sound arrives about a quarter of a second late, which shows in videos. Most of
  that is the buffer of xfreerdp3.
- With several windows in one session, switching to another one with Alt+Tab or
  the taskbar may leave the keyboard with the old one. A click fixes it.
  xfreerdp3 3.34 does not tell the host about the switch.
- An app cannot bring one of its windows to the front by itself. xfreerdp3 3.34
  ignores the order of windows that the host sends.
- All windows have the same icon in the taskbar.

With both:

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
