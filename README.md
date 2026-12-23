# Roamer

Runs apps on another computer and shows each of their windows on your desktop.

- **Client:** Debian. There is a command, `roamer`. A GUI may come later.
- **Linux hosts** work. See the limits in [docs/architecture.md](docs/architecture.md).
- **Windows hosts** do not work yet. [docs/windows-remoteapp-test.md](docs/windows-remoteapp-test.md)
  is the test that comes first.

## Set up

**On each host:** follow [docs/linux-host.md](docs/linux-host.md).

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

## Remove

To end the trust between two computers, do both:

```sh
roamer forget box                      # on your computer
roamer-agent clients                   # on the host, shows a fingerprint for each client
roamer-agent unpair FINGERPRINT        # on the host
```

To remove the client:

```sh
rm ~/.local/bin/roamer
rm -r ~/.local/state/roamer/client
sudo apt purge freerdp3-x11
```

To remove a host, see the end of [docs/linux-host.md](docs/linux-host.md).

## Develop

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

`cargo test` needs no other programs. The end-to-end test runs real apps in two
containers, and needs about 3 GB:

```sh
dev/container/build-rootfs.sh host
dev/container/build-rootfs.sh client
dev/container/run.sh --user root --net host --bind "$PWD:/src" host /src/weston/build.sh
dev/e2e/run.sh
dev/container/clean.sh                 # deletes the containers
```

## Licence

Apache License 2.0. See [LICENSE](LICENSE).

The patches in `weston/patches` contain parts of Weston. Those parts keep
Weston's own licence, which is in [weston/COPYING](weston/COPYING).
