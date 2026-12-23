# Roamer

Runs apps on another computer and shows each of their windows on your desktop.

- **Client:** Debian. There is a command, `roamer`. A GUI may come later.
- **Linux hosts** work. See the limits in [docs/architecture.md](docs/architecture.md).
- **Windows Pro hosts** are new. The agent has been tested in Wine, but not yet on
  a real PC. See the checks in [docs/windows-host.md](docs/windows-host.md).

## Set up

**On each host:** follow [docs/linux-host.md](docs/linux-host.md) or
[docs/windows-host.md](docs/windows-host.md).

**On your computer:** install xfreerdp3 and the command. You need Rust 1.89 or
newer.

```sh
sudo apt install freerdp3-x11
cargo build --release -p roamer-cli
install -D target/release/roamer ~/.local/bin/roamer
```

## Pair

On the host, ask for a code. It works once, for 5 minutes.

```sh
roamer-agent pair
```

On your computer, enter it:

```sh
roamer pair 192.168.1.5 --name box
```

After 3 wrong attempts the host needs a new code.

## Use

```sh
roamer apps box                        # what you can start
roamer launch box org.kde.kate         # start it and show it
roamer sessions box                    # what is running
roamer connect box 1a2b3c4d            # show it again
roamer close box 1a2b3c4d              # end it. Asks first, because unsaved work is lost
```

**Ctrl+C only disconnects.** The app keeps running, and so it does if you lose
the network. Closing the app's window ends the app, as usual.

**Sound** plays on your computer. When you disconnect, it stops there and the app
plays on unheard. Microphones are not passed on.

A Windows host also needs a user name and a password. `roamer` asks for them once
and keeps them in your system's keychain, such as KWallet or GNOME Keyring. To
change them, run `roamer login pc`. All apps of a Windows host share one session,
so `roamer close` ends all of them.

## Remove

To end the trust between two computers, do both:

```sh
roamer forget box                      # on your computer. Also deletes a saved password
roamer-agent clients                   # on the host, shows a fingerprint for each client
roamer-agent unpair FINGERPRINT        # on the host
```

To remove the client:

```sh
rm ~/.local/bin/roamer
rm -r ~/.local/state/roamer/client
sudo apt purge freerdp3-x11
```

To remove a host, see the end of [docs/linux-host.md](docs/linux-host.md) or
[docs/windows-host.md](docs/windows-host.md).

## Develop

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

These commands leave out `roamer-compositor`, because it needs the packages from
[docs/linux-host.md](docs/linux-host.md). The end-to-end test runs real apps in two
containers, and needs about 5 GB:

```sh
dev/container/build-rootfs.sh host
dev/container/build-rootfs.sh client
dev/compositor/build.sh                # builds roamer-compositor
dev/compositor/build.sh test -p roamer-compositor
dev/e2e/run.sh
dev/container/build-rootfs.sh windows  # for the Windows agent, about 4 GB more
dev/windows/build.sh                   # builds roamer-agent.exe
dev/windows/test.sh                    # runs its tests in Wine
dev/e2e/windows.sh                     # the agent in Wine with the real client
dev/container/clean.sh                 # deletes the containers
```

## Licence

Apache License 2.0. See [LICENSE](LICENSE).

`roamer-compositor` uses FFmpeg's libavcodec from the host. Debian builds that
with parts under the GPL, such as x264. This matters if you want to give away the
compositor together with those libraries.
