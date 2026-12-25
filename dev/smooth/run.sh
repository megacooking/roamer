#!/bin/bash
# Measures how smooth a game is with Roamer's own protocol: a picture like that of a game with
# much grass at 1080p, through the agent, a network that is made up, and the viewer.
#
#   dev/smooth/run.sh [clean] [wifi] [bad]        See WAYS in net.py. The default is clean wifi
#
# It needs both images from dev/container/build-rootfs.sh, and a GPU. Each picture has its
# number in it, and dev/desk looks at each refresh of its screen which one it shows. So this counts
# what a user sees. The numbers go to target/smooth/<way>-<run>, and mean something only on
# a computer that has nothing else to do.
#
#   RUNS=5              how often. It takes the ways in turn
#   SECONDS_LONG=40     how long each time
#   ENCODER=vaapi ENCODER_SETTINGS='--b-frames 2'    as for `roamer agent encoder`
#   CLIENT_OPTIONS='--user root --gpu --setenv ROAMER_DECODER=gpu'
#                       for the client's dev/container/run.sh. Without --gpu, the CPU decodes.
#                       Its image has no driver of Intel for that
#   HZ=144              what the screen of the client has, and not 60
#   GAME=wayland        and not through Xwayland
#   MOUSE=250           how often the mouse moves in a second
#   STILL=1             a game whose picture stands still, except for the number
#   TAG=name            goes in front of the name of the directory
#   PROGRAMS=directory  with other programs: roamer, roamer-viewer, roamer-compositor and
#                       roamer-test-desk. Without it, they are built
set -euo pipefail
cd "$(dirname "$0")/../.."
[ $# -gt 0 ] || set -- clean wifi
client=${PROGRAMS:-$PWD/target/smooth-programs} host=${PROGRAMS:-$PWD/target/smooth-programs}
if [ -z "${PROGRAMS:-}" ]; then
	cargo build -q --release -p roamer-cli -p roamer-viewer
	dev/compositor/build.sh build -q --release -p roamer-compositor -p roamer-test-desk
	mkdir -p "$client"
	cp target/release/{roamer,roamer-viewer} target/host/release/{roamer-compositor,roamer-test-desk} "$client/"
fi

run() {
	local share=$1 way=$2 host_side status=0
	rm -rf "$share"
	mkdir -p "$share"
	chmod 777 "$share"
	cat /proc/loadavg > "$share/load"
	local common=(--bind "$PWD/dev/smooth:/smooth" --bind "$PWD/dev/e2e:/e2e" --bind "$client:/bin-client"
		--bind "$host:/bin-host" --bind "$share:/share" --setenv "WAY=$way" --setenv "SEED=${SEED:-$share}"
		--setenv PYTHONDONTWRITEBYTECODE=1)
	timeout 180 dev/container/run.sh --user root --gpu "${common[@]}" \
		--setenv "ENCODER=${ENCODER:-auto}" --setenv "ENCODER_SETTINGS=${ENCODER_SETTINGS:-}" \
		--setenv "GAME=${GAME:-x11}" --setenv "STILL=${STILL:-}" --setenv "HOST_LOG=${HOST_LOG:-info,roamer_compositor::present=trace}" \
		host sh /smooth/host.sh > "$share/host.log" 2>&1 &
	host_side=$!
	for _ in $(seq 100); do [ -s "$share/code" ] && break; sleep 0.1; done
	# shellcheck disable=SC2086 # These are several words.
	timeout 170 dev/container/run.sh ${CLIENT_OPTIONS:-} "${common[@]}" --setenv XDG_STATE_HOME=/tmp/state \
		--setenv RUST_LOG=warn,roamer=debug --setenv "ROAMER_LOG=${VIEWER_LOG:-info,roamer_viewer::session=trace}" \
		--setenv "SECONDS_LONG=${SECONDS_LONG:-40}" --setenv "MOUSE=${MOUSE:-250}" --setenv "HZ=${HZ:-60}" ${SHOT:+--setenv SHOT=1} \
		client python3 /smooth/client.py > "$share/client.log" 2>&1 || status=$?
	kill $host_side 2>/dev/null || true
	wait $host_side 2>/dev/null || true
	cat /proc/loadavg >> "$share/load"
	[ $status -eq 0 ] || { echo "FAIL. See $share"; tail -n 5 "$share/client.log"; }
	return $status
}

declare -A done
for number in $(seq "${RUNS:-1}"); do
	for way in "$@"; do
		share=$PWD/target/smooth/${TAG:+$TAG-}$way-$number
		! run "$share" "$way" || done[$way]+=" $share"
	done
done
for way in "$@"; do
	echo "== ${TAG:-} $way"
	python3 dev/smooth/report.py ${done[$way]:-}
done
