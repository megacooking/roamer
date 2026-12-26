# Architecture

```
 your computer                                 the host
 ┌────────────────────────────┐                ┌──────────────────────────────┐
 │ roamer                     │      QUIC      │ roamer agent                 │
 │   client core ─────────────┼────────────────┼─ checks ── backend           │
 │      │ pipe, or            │  UDP 47600     │               │ Unix socket  │
 │      │ 127.0.0.1:random    │                │               │              │
 │   roamer-viewer or FreeRDP │                │        compositor ── the app │
 └────────────────────────────┘                └──────────────────────────────┘
```

Backends and viewers are programs in processes of their own. On Linux the backend is
`roamer-compositor`, which is built from the libraries Smithay (Wayland), IronRDP
(RDP) and FFmpeg (video). On Windows it is Remote Desktop or, if the owner allows it,
`roamer agent` itself in the session of the user. There are two viewers:
`roamer-viewer` on Windows and on a Wayland desktop, and FreeRDP for the rest, as
`xfreerdp3` on Linux and as `sdl-freerdp.exe` on Windows. This project contains no
cryptography.

| Crate | What it does |
|---|---|
| `roamer-protocol` | Messages, QUIC with pinned certificates, pairing |
| `roamer-core` | Both sides: the modules `client` and `agent`. All access checks are in `agent/server.rs` |
| `roamer-compositor` | Runs Linux apps, and sends their windows to either viewer |
| `roamer-windows-host` | Sends the windows of apps on a Windows desktop to `roamer-viewer` |
| `roamer-viewer` | Shows the windows of a host on Windows or a Wayland desktop |
| `roamer-windows-desktop` | What the two above share about Windows |
| `roamer-setup` | Copies the programs to their place, puts apps of hosts into the menu, and undoes both |
| `roamer-cli` | The command `roamer` for both sides |
| `roamer-gui` | The window for both sides |

## Protocol

There are five requests: pair, list apps, launch, list sessions and close. Each
one uses a stream of its own. Every message names the protocol version, and the
agent answers a version that it does not know with an error that says so.

The reply to launch names a backend and carries its connection details. A session
can offer more than one. Linux hosts offer `rdp` and `stream`, and so do Windows hosts
that allow both. The client takes the first viewer that knows one of them and works on
this computer. A connection can say that it is only there on request. Then the client
uses it only if its user has chosen it, as with `stream` of a Windows host that also has
Remote Desktop. The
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

**The viewer** `roamer-viewer` has no part in this. It talks through pipes that it
inherits as its standard input and output, and opens no connection. The client core keeps the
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

**The Windows service** runs as the system, because signing somebody out and starting
programs for a user need that. Only the system and administrators can open its
directory. No app runs as the system. With Remote Desktop, Windows starts them as the
account that signs in.

**Without Remote Desktop**, the service starts them as the account that the owner has
chosen, and only in a session where that one is signed in. This is off until the owner
turns it on, because the client needs no Windows password for it. See
[Without Remote Desktop](#without-remote-desktop).

**The setup on Windows** needs an administrator, but the window does not run as one. It
starts `roamer agent setup` with these rights, and Windows asks the user. That program
does nothing but the setup, and says through a pipe how it went. The window checks that
the answer comes from the process that it has started. The service runs from
`C:\Program Files`, where only administrators can write. Whoever can write to the folder
of the download can change what the setup installs, so it belongs into a folder of its
own.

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
only what differs. `roamer-viewer` gets [only video](#without-rdp). FreeRDP gets text and
other still parts without loss. What keeps changing there, such as a video or a game,
becomes H.264, and is sent again without loss once it stands still.

**Explicit sync.** An app that draws with the GPU can say when a picture is finished and
hear when nobody reads it any more, with the protocol `linux-drm-syncobj-v1`. Vulkan and
Xwayland do that, and NVIDIA's driver needs it. What an app commits counts only once its
picture is finished, and until then only its window waits. An app gets a buffer back when
the last reader is done: the GPU, the encoder and the pictures that wait for a slow
client. `sync.rs` does this and not Smithay, whose version 0.7.1 forgets some buffers.
For apps without explicit sync the compositor waits for the fences of the kernel.

**Encoders.** Only the compositor knows them. `roamer-compositor encoders` tries
each one and says what works. The agent shows that list and stores the name that
the owner chooses. If the chosen one fails later, the compositor takes the next.

**Settings of the encoder.** `roamer_protocol::video` has one type for all of them, and one
table with the name, the limits and the explanation of each. The command makes its options
from that table, and the window its fields. The agent stores the settings and gives them to
the compositor as JSON, or on Windows to the program that shows the apps. Only these two know
what an encoder calls them. If an encoder refuses them, it gets the defaults, because apps
without a picture would be worse.

**Pace.** An app gets the signal to draw its next picture when the client can take one. With
more than 60 pictures in a second it can draw while the last one is encoded, because there
is no time to do both one after the other. A slow network lowers the frame rate and does not
build up a delay: while an answer of the client is overdue, no more pictures are sent.

A commit without anything new does not count as a picture. Xwayland makes one each time
that a game puts the pointer back into the middle of its window, so for every picture
while the player looks around.

**Games with FreeRDP.** A game that takes the pointer gets the movement of the mouse itself,
so it can turn without end. RDP has this only for a whole screen. While a game
holds the pointer, the client therefore shows the session as one screen instead
of separate windows. The windows come back when the game lets go. FreeRDP's
client for Windows reports only what the pointer does. The compositor puts that
pointer into the middle of the screen, and SDL, its library for windows, then
switches to the movement of the mouse.

**Dragging and snapping.** The compositor moves a window that the user drags only for the
first few pixels, and then hands the drag to the client's window manager. That one snaps
with its own preview, layouts and settings, and reports where the window is.

xfreerdp3 reports nothing while a drag goes on that the host has started. So the host
ends its part as soon as the window manager drags, or after a second. FreeRDP's client
for Windows needs the drag to go on until the button is up. Windows of a fixed size are
not handed over. xfreerdp3 stops a drag at the host's end if it has not heard from the
window manager by then, and the window goes back. Openbox says only at the end that it
moves the window. So until then the host sends limits for the size of the window again and
again. They limit nothing, but Openbox answers them with the place of the window.

With `--snapping host` the compositor moves the windows itself, and snaps them with its
own code: to a half of the screen at the left and right edge, to a quarter in a corner,
and to the whole screen at the top. A frame shows where the window will go. Panels keep
their room, and limits of an app for its size count. Off the edge, a window gets its old
size back under the pointer. The Windows key with the arrows does the same, if the
client's desktop does not take these keys for itself. The client hears of a new place at
most once for each picture, so nothing piles up. A window is behind the pointer by a round
trip and about 12 ms, however long the drag takes. If the client's desktop moves or
resizes a window on its own, the compositor follows. The client's window manager gets no
drag then, so nothing snaps twice. `hand.rs` has the one way, `drag.rs` the other.

Resizing is always left to the client's window manager with FreeRDP, because xfreerdp3
takes only one size a second from the host.

**Unsafe code** is needed for FFmpeg, OpenGL and the memory that apps share. It
is in `video.rs`, `gpu.rs`, `pixels.rs`, one line of `icons.rs` and two of `main.rs`.

**Clipboard.** Text, HTML and pictures go both ways. Data moves only when
somebody pastes. A client learns that something was copied, and what kind of data
it is.

### Without RDP

`roamer-viewer` and the compositor speak a protocol of their own, `stream`. It is
in `roamer_protocol::stream`, and what carries it in `lanes`.

Why there are two: with 1 % of all packets lost and 20 ms one way, a video of
1280x720 kept 60 pictures/s here and 54 with xfreerdp3, and 99 % of them were
younger than 56 ms instead of 116 ms. Over 10 Mbit/s it was 60 and 50 pictures/s.
On a good network both are alike. FreeRDP is still needed for X11 desktops, and for
Remote Desktop.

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

**Only video.** Every picture is H.264, HEVC or AV1, also text and menus, and nothing is
ever sent without loss. Pictures without loss are many times as large, so one of them holds up all
that comes after it. Games stuttered whenever the host changed from one kind to the other.
The price is that colors are a little off, and small colored text is a little softer.

Each window has a video of its own, and one that is wider than 4096 or higher than 2304
pixels has several, because decoders take no more. Its size is rounded up to a multiple of
64, so a window that is being resized does not need a new video for each step. If
something shines through, as at round corners, a second video has the opacity as its
brightness. The GPU encodes colors from 640x480 pixels on, and the CPU the rest, because
GPUs encode only a few videos at the same time.

Some decoders give a picture only when the next one or two have come. So the host sends
the last picture twice more once a window stands still. For a window with text, that is
about 100 bytes each.

**B-frames** make the encoder of the host late, too: it gives nothing for some pictures and
then several at once. The host sends one with each new picture, so they are shown one after
the other. With each it names the areas of all pictures that are on the way. Once a window
stands still, it sends the last picture as many times more as the encoder holds back. The
viewer needs to know nothing about it.

**Windows.** Each window of an app is a Wayland window of the desktop, and each
menu a popup. The desktop decides where they are, as with all its apps, and draws
the title bars. If it draws none, as GNOME, the compositor does. When a drag starts
in the app, at the header bar for example, the viewer hands it to the desktop.
After a reconnect a snapped window gets its old size, because no app may choose
its place in Wayland.

**Games** get the movement of the mouse through Wayland's own protocols for that.
Their window stays a window.

**Decoding** has a thread of its own, so the mouse never waits for a picture. Large pictures
of H.264 come in four slices, and those of AV1 in four tiles, which the CPU decodes at the
same time. HEVC gains nothing from them.

**Codecs.** A driver may say that it knows a codec, and then fail or show wrong colors. So
the viewer decodes a few small samples when it starts, in a process of its own that may
crash. It tells the host which codecs came out right and at once, whether the graphics card
did it, and whether that was fast enough for a game. Only those that were fast enough count
for `automatic`. 1080p60 in HEVC is too much for many CPUs, and H.264 is not.

The graphics card gives its pictures as NV12, and they are copied to the memory of the CPU,
which draws as before. That takes 2 to 3 ms in 1080p with VAAPI and 1 ms with NVDEC.
A small window takes the CPU less than 2 ms, so it uses none of the decoders of the card,
which are few. The card would save about 1 ms.

If the graphics card refuses the first picture of a video, the CPU decodes the same one. If
it fails later, the viewer sends `Renew`, and the host begins the video again. It uses
H.264 from then on if the CPU would have to decode a newer codec. A decoder that has given
nothing after three pictures counts as broken.

On Windows, H.264 on the CPU has shown real games well, and nothing else has run on a real
Windows. A decoder there may work and still be slow, which nothing would notice. So the
viewer never says that a newer codec is fast enough there, and a host uses one only if its
owner has chosen it.

**One picture for each refresh.** On a wireless network some pictures come late, and then
several at once. The viewer draws the next one only when the screen has shown the last one.
Up to two can wait at 60 Hz, and as many as take that long on a faster screen. When all have
come in time for two seconds, it leaves one out, so the delay goes away again. Wayland says
when to draw, and on Windows its desktop, the DWM.

**As many pictures as the screen shows.** The viewer says how often the screen shows a new
picture that a window is on, and says it again when the window goes to another screen or the
screen gets another mode. On several screens at once, the fastest one counts on Wayland, and
on Windows the one with the largest part. The host checks the number, and takes no more than
its owner allows with `--max-fps`. Only the number of pictures follows from it. Apps see one
screen, with the rate of the fastest one of the client.

If a computer does not keep up, some refreshes would have nothing new, and things would move
unevenly. So the host measures how long each picture takes, and how many the viewer could
not show. If that is clearly too much, the window gets a picture for every second refresh, or
every third, but never fewer than 60 in a second: 144, 72 and 60, for example. After a while
it tries the faster one again, each time later. At 60 Hz there is nothing to choose. `rate.rs`
in `roamer-protocol` has this for both kinds of hosts.

The highest bitrate stays the same at every rate, because a wireless network does not get
faster with the screen. So a game that needs all of it has fewer bits for each picture at
144 Hz. FreeRDP says nothing about the screen, and gets 60 pictures as before.

**Icons.** The taskbar of the client shows the app's own icon. Icons have a lane that only
gets what the others leave, and no repair data, so they never hold up a picture. The host
sends pixels, never the name of a file: at most four squares of 16 to 96 pixels, about
50 KB. A window with the same icon as the one before costs a few bytes. The viewer checks the
sizes before it takes any memory, and ignores what comes much too often.

A Linux host takes the first of these that there is:

1. What a Wayland app has set for the window, with `xdg-toplevel-icon-v1`.
2. The icon in the desktop entry that belongs to the window, from the user's icon theme.
3. What an X11 app has set for the window, in `_NET_WM_ICON`.
4. The icon in the desktop entry of the app that was started.

It reads PNG and SVG, but not XPM. On Windows it is the icon of the window, then that of its
class, and then that of the program. The sizes come from the file with the icon if it can be
found. Windows says nothing when an icon changes, so the host looks once a second.

An app without an icon gets that of Roamer. On Windows, each app has an AppUserModelID of its
own, so the taskbar does not put different apps together. Wayland desktops need
`xdg-toplevel-icon-v1`, which KDE Plasma has. GNOME has not, and shows an icon only if an app
with the same ID is installed on the client. FreeRDP gets the icons of a Linux host, too,
as the orders of RDP for that.

**Libraries.** The viewer loads the FFmpeg and the PulseAudio library of the system
when it needs them. So one program works with FFmpeg 5 to 9 (libavcodec 59 to 63).
Without FFmpeg it cannot show anything, and `roamer` uses FreeRDP instead. It does the
same if the host has nothing that encodes video.

**On Windows** the same viewer uses what Windows has: Media Foundation for video, with
Direct3D 11 if the graphics card decodes, WASAPI for sound, and raw input for games. Each
window of an app is a window of Windows with its own title bar.

A program can place its windows there. So the viewer tells the host which monitors there
are, and the compositor can move and snap the windows, as with FreeRDP. A dragged window
does not wait for the network: the viewer lets it follow the pointer, and the compositor
hears where that is and decides where the window ends. The compositor also hears how
wide the title bar and the borders of Windows are, and when Windows itself has moved a
window, with its keys for example. Resizing is left to Windows.

**Unsafe code** of the viewer is in `linux/ffmpeg.rs`, `linux/sound.rs`,
`linux/window.rs`, `windows/native.rs` and `windows/sound.rs`, for the libraries of the
system and the memory that it shares with the desktop.
`roamer-windows-desktop` has more in `video.rs`, `screen.rs` and `clipboard.rs`.

### Known limits

- Microphones do not work.
- Files cannot be copied to the other side.
- HTML and pictures that an X11 app of the host has copied do not arrive. Text
  does. Smithay 0.7.1 looks for their type in the wrong place. Its development
  version does not.
- Windows are drawn for a screen without scaling, and a Wayland desktop enlarges
  them. So they have the right size there, but are a little blurred. `--scale`
  makes everything larger, in the apps that use GTK or Qt.
- A drag that starts in the app begins one round trip through the network late. If the
  client's desktop does the drag and it is over by then, the window does not snap. In a fast drag, the pointer is a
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
agent refuses, because other work may be open there. If no client has connected yet,
nothing of Roamer runs there. Then the agent only forgets the session.

The certificate of Remote Desktop comes from Windows' certificate store when a
session is launched or listed. The client gets it over the pinned connection.

`roamer-windows-host` calls Windows from nearly all of its files. The other
unsafe code of the agent is in `system.rs`, `service.rs`, `process.rs` and
`setup.rs` of `windows`. Wine cannot run the calls that list who is signed in, that
sign somebody out and that act for a user. `dev/windows/test.sh` replaces some of them.

### Without Remote Desktop

If the owner allows it, a Windows host also speaks [`stream`](#without-rdp). The
service has no desktop, so it cannot see windows. It starts two kinds of programs in
the session of the user, as that user:

- **Each app**, in a job object. So the agent knows all processes of the app, and can end
  them without touching anything else. A program for the console starts in `conhost.exe`.
  Otherwise Windows 11 could give it to Windows Terminal, which runs outside of the job.
- **`roamer agent show-apps`**, for each connection. It sends the windows of the apps and
  passes the input on. This is the crate `roamer-windows-host`.

They talk through three named pipes with random names. Only the system, the
administrators and the user can open them, only once and not over the network, and the
agent checks that the process at the other end is the one that it has started.

**Only windows of the apps** are sent, and only these get input. The pictures come from
`PrintWindow`, so a window that covers another one does not show in it. The sound is that
of the processes of the apps.

The windows are the real ones on the desktop of the PC. So they also show there, and the
PC and the client share the pointer and the keyboard. While the screen is locked, or
Windows asks for an administrator, nobody but Windows can use the desktop, and the apps
stand still. An app that hands over to a program that ran before, as Notepad does, is
found by the name of its program.

The desktop of the client decides about the size, also of a maximized window. Windows and
many apps would leave room for the taskbar of the PC, so they are not asked. Windows 11
still insists on it for a window that is where maximized windows usually are, so it goes one
pixel further. What is below the taskbar cannot be clicked, so the window moves when the
pointer goes there.

A window gets no more pictures than the screen of the PC shows, but always up to 60, because
`PrintWindow` would give the same one twice. If nothing has changed twice, the agent looks
less often. Each window has a thread of its own for that. If one of them has to wait or
fails, the other windows go on, and after 2 seconds another thread tries it.

Media Foundation encodes the video. If it cannot, as on Windows N without the Media
Feature Pack, the agent does not offer this way. It takes most of the
[settings](linux-host.md#set-up-the-video-encoder) of the owner.

Not done yet: Windows.Graphics.Capture would be faster than `PrintWindow` for videos and
games.

## The window

`roamer-gui` is made with GPUI and GPUI Kit. It links `roamer-core`
for both sides, and adds nothing to the protocol.

**Other computers.** While the page of a host is open, it asks that host for its
apps and sessions every 3 seconds, over one connection. Each app that it shows has
a connection of its own, as with `roamer`. They belong to the program and not to
the window, so they outlast it.

**This computer.** The window reads and writes the files of the agent, as
`roamer agent publish` does, and the agent notices. It starts and stops the agent
through systemd or the service manager of Windows. There is no channel to the
running agent, so there is none to protect. On Windows only an administrator can
open these files, and so the page works only for one. It offers to open itself again as
administrator, from `C:\Program Files`.

**Setup.** The window calls `roamer-setup` for a client and `roamer-core`'s module
`agent::setup` for a host, as `roamer setup` and `roamer agent setup` do. Both look at the
computer first and list steps. A step is done, open, or only for the owner, and then it
has the command. Files are replaced in one step, so an interrupted setup can be done
again. The programs come from the folder of the window itself.

**Apps in the menu.** An entry starts `roamer-gui launch -- HOST APP`, with the name of the
host and the ID of the app. It is the window and not the command, because on Windows a command
opens a console, and nobody would see its errors. The host still only gets the ID, and checks
it as always. The entries are the only list there is, so one that somebody has deleted needs
no repair:

| | File | How Roamer knows its own |
|---|---|---|
| Linux | `roamer-app-` and a hash, in `~/.local/share/applications` | the key `X-Roamer-App` |
| Windows | `Roamer Apps\APP (HOST).lnk` in the Start menu | it starts `roamer-gui.exe` with `launch --` |

Names come from the host and from the user, so they may contain anything. On Linux, they are
quoted as the Desktop Entry Specification says, and are not in the name of the file. On
Windows, characters that a file cannot have are replaced there. A host whose name Windows
would change in the arguments (`%`, `"` and `\`) is refused. All that follows `--` is a name
and never an option. What the menu shows has no control characters, and none that turn the
direction of text.

A lock in the folder of the client makes the second of two fast clicks wait until the first
one shows the app. Then it takes the app over, as any other connection does.

**Fonts.** Allo has an axis for roundness, but GPUI only sets the weight of a
font. `dev/gui/fonts.py` makes four fixed fonts from it: bold with all the
roundness for the wordmark, and three weights without any for the rest. They are
in the program, so it also runs on a computer without a single font. Only text in
a script that Allo lacks, such as the name of an app, needs a font of the system.

**Tests.** With the feature `driver`, a debug build takes clicks and keys from its
standard input. `dev/e2e/gui.py` uses that. A release build cannot.

## The client on Windows

For Linux hosts it uses `roamer-viewer`, as Linux does. For Remote Desktop it needs
FreeRDP. Windows has a viewer of its own, `mstsc`. But since April 2026 it asks before
it opens a connection file, with the clipboard turned off by default. It also has no
option to refuse every certificate but one.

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
client, apart from that of the setup in `crates/setup/src/windows.rs`, which writes and reads
shortcuts. The first asks Windows which user a connection to the local port belongs
to. The second separates an app in the background from its terminal.
