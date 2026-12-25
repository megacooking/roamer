#!/bin/bash
# Tests the agent and the client in containers, with real apps and
# xfreerdp3. Needs both images from dev/container/build-rootfs.sh. The parts run at the same time, each with its own containers.
#
#   dev/e2e/run.sh [use] [background] [window] [owner] [setup] [shortcut] [cut] [share] [sound] [play] [edges] [icons]
#                  [host-use] [host-snap] [host-corners]
#                  [stream-use] [stream-background] ... [stream-desk] [stream-refresh]
#                  [late-stream-use] [late-stream-play]
#
# The parts with stream- show the apps with roamer-viewer in the desktop of dev/desk, the
# others with xfreerdp3 in Openbox.
#
# In the parts with host- the host moves and snaps the windows, and not the client's
# window manager. The same checks count.
#
# In the parts with late- the CPU encodes with B-frames, so every picture comes later. The
# same checks count. ENCODER_SETTINGS='--preset slow', for example, sets the encoder up in
# the other parts.
#
# With GPU=1 the sessions can use this computer's GPU. The part share then fails,
# because it looks for the processes of another user. ENCODER=nvenc, for example,
# chooses what encodes video. The part sync tests explicit sync, and only with a GPU:
# GPU=1 dev/e2e/run.sh sync
#
# CLIENT_OPTIONS='--user root --gpu --setenv ROAMER_DECODER=gpu' lets the GPU decode in the
# parts with stream-, as in dev/smooth/run.sh.
#
# HOST_LOG=debug, for example, is the RUST_LOG of the agent and its sessions.
#
# With WINDOWS=1 the client is roamer.exe in Wine, with roamer-viewer.exe in the parts with
# stream-, and with FreeRDP for Windows in the others. That needs the image windows, too.
# There shortcut and stream-shortcut only run if you name them, because they also build the
# window for Windows. If memory is short, build that before:
#   dev/windows/test.sh build -j 1 -p roamer-gui
#
# Screenshots and logs go to target/e2e/<part>.
set -euo pipefail
cd "$(dirname "$0")/../.."
if [ $# -eq 0 ]; then
	set -- use background cut share sound play edges icons host-use host-snap host-corners \
		stream-use stream-background stream-cut stream-share stream-sound stream-play stream-icons
	if [ -n "${WINDOWS:-}" ]; then
		set -- "$@" stream-edges host-stream-use host-stream-snap host-stream-corners
	else  # Wine cannot draw the window.
		set -- "$@" window owner setup shortcut stream-shortcut stream-desk stream-refresh stream-snap host-stream-snap late-stream-use late-stream-play
	fi
fi
if [[ -n ${WINDOWS:-} && " $* " == *" stream-snap "* ]]; then
	echo "stream-snap needs Windows itself to snap windows, and Wine does not. Try host-stream-snap." >&2
	exit 2
fi
[ -n "${WINDOWS:-}" ] && gui=() || gui=(-p roamer-gui --features roamer-gui/driver)
cargo build -q -p roamer-cli -p roamer-viewer "${gui[@]}"
dev/compositor/build.sh build -q -p roamer-compositor -p roamer-test-desk
read -ra client <<< "${CLIENT_OPTIONS:-}"
if [ -n "${WINDOWS:-}" ]; then
	[[ " $* " != *"shortcut "* ]] || gui=(-p roamer-gui)
	dev/windows/test.sh build -q -p roamer-cli -p roamer-viewer "${gui[@]}"
	dev/windows/install-freerdp.sh
	client=(--user root --setenv WINDOWS=1 --bind "$PWD/target/freerdp:/freerdp"
		--bind "$PWD/target/wine/src/target/windows/x86_64-pc-windows-gnu/debug:/bin-win")
fi

part() {
	local share=$PWD/target/e2e/$1 host status=0 gpu=() snapping=()
	rm -rf "$share"
	mkdir -p "$share"
	chmod 777 "$share"
	touch "$share/cable"
	chmod 666 "$share/cable"
	local common=(--bind "$PWD/dev/e2e:/e2e" --bind "$PWD/target/debug:/bin-debug"
		--bind "$PWD/target/host/debug:/bin-host" --bind "$share:/share")
	[ -z "${GPU:-}" ] || gpu=(--gpu --setenv GPU=1)
	[[ $1 != host-* ]] || snapping=(--setenv SNAPPING=host)
	local encoder=${ENCODER:-auto} settings=${ENCODER_SETTINGS:-}
	[[ $1 != late-* ]] || encoder=x264 settings='--b-frames 2 --preset fast'
	timeout 110 dev/container/run.sh --user root "${gpu[@]}" "${common[@]}" --setenv "AGENT_OPTIONS=${AGENT_OPTIONS:-}" --setenv "ENCODER=$encoder" --setenv "ENCODER_SETTINGS=$settings" --setenv "HOST_LOG=${HOST_LOG:-}" --setenv "PART=$1" "${snapping[@]}" \
		host sh /e2e/host.sh > "$share/host.log" 2>&1 &
	host=$!
	for _ in $(seq 100); do [ -s "$share/code" ] && break; sleep 0.1; done
	timeout 100 dev/container/run.sh "${client[@]}" "${common[@]}" --setenv XDG_STATE_HOME=/tmp/state \
		--setenv "RUST_LOG=${RUST_LOG:-warn}" --setenv "ROAMER_LOG=${ROAMER_LOG:-warn}" --setenv PYTHONDONTWRITEBYTECODE=1 \
		client python3 /e2e/client.py "$1" > "$share/client.log" 2>&1 || status=$?
	kill $host 2>/dev/null || true
	wait $host 2>/dev/null || true
	grep '^PASS' "$share/client.log" || true
	if [ $status -ne 0 ]; then
		echo "FAIL $1. See $share"
		tail -n 20 "$share/client.log"
	fi
	return $status
}

status=0
# Each Wine takes about 1 GB of memory.
[ -n "${WINDOWS:-}" ] && most=2 || most=5
while [ $# -gt 0 ]; do
	pids=()
	for name in "${@:1:most}"; do part "$name" & pids+=($!); done
	for pid in "${pids[@]}"; do wait "$pid" || status=1; done
	shift $((${#pids[@]}))
done
[ $status -ne 0 ] || echo "ALL PASSED"
exit $status
