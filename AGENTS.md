# Work on Roamer

Roamer shows single apps of one computer (the host) as windows on another (the client).
The agent on the host lets paired clients start and show only the apps that its owner has published.

Read [architecture.md](docs/architecture.md) before you change how parts work together.
[develop.md](docs/develop.md) says how to make the containers for the tests.

## Where things belong

| Folder | What belongs there |
|---|---|
| `crates/protocol` | Messages, pairing, pinned QUIC, and what the host and the client share |
| `crates/core` | `client` and `agent`. Every check that protects the host is in `crates/core/src/agent/server.rs` |
| `crates/compositor` | The Linux backend, a program of its own. Never opens a network port. **GPL** |
| `crates/windows-host` | The windows of apps on a Windows desktop, for `stream` |
| `crates/viewer` | Shows `stream`. Only talks through its standard input and output |
| `crates/windows-desktop` | What `windows-host` and `viewer` share about Windows |
| `crates/setup` | Copies the programs to their place, puts apps of hosts into the menu, and undoes both |
| `crates/cli`, `crates/gui` | The command `roamer` and the window. Logic that both need goes into `core` |
| `dev/desk` | A Wayland desktop, only for the tests. Never shipped |

## Rules of the owner

If a task seems to need an exception, stop and ask.

- **One connection.** Everything goes through one QUIC connection of `quinn` and `rustls`. Both
  sides pin the certificate of the other. Write no cryptography of your own.
- **Pairing** uses a one-time code that expires and allows few attempts. `opaque-ke` ties it to both
  certificates.
- **A client sends IDs.** It starts an app by its ID in the published list, and names a session by
  its ID. Never accept a command, a path, arguments or an address from a client.
- **Local ends stay private.** The client gives FreeRDP a random port on 127.0.0.1, for one
  connection of the same user. The compositor and the backends never listen on the network, and other
  local users must not reach them. They have no login of their own, so whoever reaches them is in.
- **The client never assumes RDP.** The reply to a launch names the backend. A new one implements
  `Backend` in `crates/core/src/agent/backend.rs` and `Viewer` in `crates/core/src/client/viewer.rs`.
- **Versions.** Another version is refused with an error that says so. `VERSION` in
  `crates/protocol/src/lib.rs` counts for all requests, and the one in `stream.rs` for `stream`.
  Agents refuse unknown fields in a request, so a new field needs a new version.
- **`stream` always sends video**, also for text and still pictures. That is H.264, or HEVC or AV1
  if both computers have them. Never send a lossless picture there. Only FreeRDP gets those.
- **Windows.** Publish through `TSAppAllowList`, and never set `fAllowUnlistedRemotePrograms`.
- **Passwords** are only in the keychain of the system. They never go into a file, a log or the
  arguments of a process. Types that hold a secret do not show it in `Debug`.
- **Not as root.** The agent and the apps run as the logged-in user. Only the Windows service is the system.
- **Unsaved work.** Ending an app can lose it, so ask first. Disconnecting leaves the app running.
- **Use libraries.** Do not write RDP yourself, and do not copy code from other projects.
- **Licences.** The compositor is GPL-3.0-or-later, and the rest Apache-2.0. The compositor may use
  the other crates. Nothing goes the other way: no crate depends on it, and no code moves out of it.
  Write what both need in `crates/protocol`. The CI checks the licences of dependencies with
  [deny.toml](deny.toml), but nothing notices copied code.

## Commands

Run these for every change. The CI checks the format with the stable `cargo fmt --all --check`.

```sh
cargo +nightly fmt --all
cargo clippy --all-targets -- -D warnings
cargo test                               # cargo test -p roamer-core NAME runs one
```

The last two leave out `roamer-gui`, `roamer-compositor` and `roamer-test-desk`, and on Linux all code
for Windows. The scripts below need the containers. `build.sh` and `test.sh` pass arguments on to cargo.

| You changed | Run this as well |
|---|---|
| `crates/gui` | `cargo clippy --all-targets -p roamer-gui -- -D warnings`, `cargo test -p roamer-gui`, `dev/e2e/run.sh window owner setup` |
| `crates/compositor`, `dev/desk` | `dev/compositor/build.sh clippy --all-targets -p roamer-compositor -p roamer-test-desk -- -D warnings`, `dev/compositor/build.sh test -p roamer-compositor`, `dev/e2e/run.sh` |
| `sync.rs` or `gpu.rs` there | `GPU=1 dev/e2e/run.sh sync`. The CI has no GPU. The part `share` cannot pass with `GPU=1` |
| Code for Windows, or that both systems share | `dev/windows/build.sh clippy --all-targets -- -D warnings`, `dev/windows/test.sh` |
| The Windows agent | `dev/e2e/windows.sh`, or only its part `rdp` or `stream` |
| The Windows client | `WINDOWS=1 dev/e2e/run.sh`, `WINDOWS=1 dev/e2e/windows.sh` |
| `crates/protocol`, `crates/core`, `crates/viewer` | `dev/e2e/run.sh` |

- **One part:** `dev/e2e/run.sh use`, for example. The head of each script lists its parts and
  variables. Parts with `stream-` use `roamer-viewer`, and the others FreeRDP. The two behave
  differently, so test a change to windows, input or pictures with both.
- **Logs and screenshots** are in `target/e2e/<part>`, and in `target/e2e/windows` and
  `target/e2e/windows-stream`. `HOST_LOG=debug` is for the host, `RUST_LOG=debug` for
  the client, and `ROAMER_LOG=debug` for `roamer-viewer`.
- **The oldest Rust** is 1.89, 1.94 for the compositor and 1.100 for the window. The CI checks that.

## Pitfalls

- **Run one end-to-end script at a time.** With and without `WINDOWS=1` they delete and write the
  same folders. A Wine session takes about 1 GB of memory.
- **Little disk space?** `target` takes many GB, so run `cargo clean`. It also deletes `target/shaders`,
  which only Windows can make. `dev/container/clean.sh` deletes the containers for all worktrees.
- **The CI is slow.** Answers of FreeRDP, the desktop or an app come late there, or after a newer
  order. So wait for what should happen, not for a fixed time. If a test fails now and then, find the
  cause. Do not loosen the test or make its waits longer.
- **Wine is not Windows.** `dev/windows/test.sh` even replaces some code, and stops if that code has
  changed. Say that something was only tested in Wine, and add steps to "Check it" in
  [windows-host.md](docs/windows-host.md#check-it) or [windows-client.md](docs/windows-client.md#check-it).
- **The test driver of the window** finds the buttons and fields of GPUI Kit. Any other element needs
  `.id()`, `.role()`, `.aria_label()` and `.test_support()`, as `pairing-code` in `crates/gui/src/dialogs.rs`.
- **A setting of the video encoder** goes into the table in `crates/protocol/src/video.rs`. The
  command and the window are made from it. The table in [linux-host.md](docs/linux-host.md#set-up-the-video-encoder)
  is written by hand.

## How to work

- Check options and APIs in the installed version or the official documentation, not from memory.
- Look at the screenshots to judge a window. A test can pass although it looks wrong.
- Do not touch the desktop session that somebody uses. The containers do not see it. If you start a
  program by hand, give it files of its own: `roamer --state DIR`, `roamer agent --state DIR`, or
  `roamer-gui --state DIR --agent-state DIR`.
- Ask before you install a system package, or change a firewall, the registry or a service. That
  includes `roamer setup` and `roamer agent setup`. Document how to undo every change to a system.
- Make small commits that each build and pass, with the documents that they change.
- Write commit messages in the style of the Linux kernel. The first line is `scope: what changes`, as an
  order, in lower case, without a full stop, and at most about 75 characters. The scope is the crate or
  folder, and a part of it if that helps: `compositor/shown: ignore late sizes of xfreerdp3`,
  `docs: say how to pair`, `ci: test B-frames`. The text below says why, in lines of at most 75
  characters. Older commits have no scope.
- Never commit passwords, keys, certificates, pairing codes, or names and addresses of real computers.
  Do not push unless you are asked to.

## Style

- Write short, plain English in code, comments, errors and documents. No em dashes.
- A comment says why, or what a reader cannot see. Names of tests are sentences: `ids_cannot_look_like_paths`.
- `protocol` and `core` return typed errors with `thiserror`. The programs use `anyhow`.
- `unsafe` is denied. If a file needs it, use `#[expect(unsafe_code, reason = "...")]`, a `// SAFETY:`
  comment at each block, and a line in [docs/architecture.md](docs/architecture.md).
