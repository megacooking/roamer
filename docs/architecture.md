# Architecture

```
 your computer                                 the host
 ┌────────────────────────────┐                ┌──────────────────────────────┐
 │ roamer                     │      QUIC      │ roamer-agent                 │
 │   client core ─────────────┼────────────────┼─ checks ── backend           │
 │      │ 127.0.0.1:random    │  UDP 47600     │               │ Unix socket  │
 │   xfreerdp3                │                │            Weston ── the app │
 └────────────────────────────┘                └──────────────────────────────┘
```

Backends and viewers are existing programs in processes of their own. This
project does not contain RDP code or cryptography.

| Crate | What it does |
|---|---|
| `roamer-protocol` | Messages, QUIC with pinned certificates, pairing |
| `roamer-agent` | The service on the host. All access checks are in `server.rs` |
| `roamer-client-core` | Everything a client needs. A later GUI uses the same crate |
| `roamer-cli` | The command `roamer` |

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

**RDP on the host.** Weston lets in everyone who reaches its RDP socket, so the
socket is the thing to protect. The agent opens a Unix socket in a directory that
only the user can open, and Weston inherits it. Weston opens no network port.

**RDP on the client.** xfreerdp3 connects to a random port on 127.0.0.1. The
port accepts one connection. On Linux it must come from the same user. Each
session has a new RDP certificate, and xfreerdp3 accepts no other.

**What this does not protect against.** A paired client can do on the host what
the published apps can do. Another program of the same user, on either side, can
reach the sessions. Root can too.

## Linux sessions

Every launch makes a session with its own Weston, runtime directory and D-Bus
session. A shared D-Bus would let a single-instance app open its window on the
host's own desktop.

Weston starts first. The agent waits for its Wayland and X11 sockets, starts
`dbus-daemon` and then the app. The app's `Exec` line is split by the rules of
the Desktop Entry Specification and started directly, without a shell.

A session ends when its app has ended, when a client closes it, or when the agent
stops. A lost connection does not end it. Some apps leave their window to a D-Bus
service and exit. Then the session lasts as long as something is connected to its
displays.

### Weston

Weston is Microsoft's fork for WSLg, because only that one can send every window
separately over RDP. `weston/build.sh` pins the commit and adds the patches in
`weston/patches`. Each patch says what it fixes. Upstream Weston merge request
1667 brings the same feature to a current Weston. In December 2026 it was open,
had conflicts and was being split up. It is the better base once it is merged.

### Known limits

- Sessions have no sound.
- With several windows in one session, switching to another one with Alt+Tab or
  the taskbar may leave the keyboard with the old one. A click fixes it.
  xfreerdp3 3.34 does not tell the host about the switch.
- Files copied on the host can only be pasted on the client with FUSE.
- Weston's own scaling does not work with xfreerdp3 for X11 apps. `--scale` uses
  the scaling of GTK and Qt instead.
- Two sessions of one app share its settings and files. Firefox, for example,
  needs a second profile for that.
- An app that hands over to a D-Bus service can leave its session running after
  its last window is closed. `roamer close` ends it.
