#!/bin/bash
# Tests the Windows agent with the real client: the agent runs as a service in
# Wine, and FreeRDP's own server, which wants a login, stands in for Remote
# Desktop. It shows a whole screen, because it knows no RemoteApp. Who is signed
# in comes from a file, see dev/windows/test.sh.
#
#   dev/e2e/windows.sh [rdp] [stream]
#
# In the part stream, the agent shows apps itself, and the client uses roamer-viewer.
#
# With WINDOWS=1 the client is roamer.exe.
#
# The logs and screenshots go to target/e2e/windows and target/e2e/windows-stream.
set -euo pipefail
cd "$(dirname "$0")/../.."
# Wine cannot draw the window.
[ -n "${WINDOWS:-}" ] && gui=() || gui=(-p roamer-gui --features roamer-gui/driver)
cargo build -q -p roamer-cli -p roamer-viewer "${gui[@]}" &
dev/windows/test.sh build -q > /dev/null
[ -n "${WINDOWS:-}" ] || dev/compositor/build.sh build -q -p roamer-test-desk
client=()
if [ -n "${WINDOWS:-}" ]; then
	dev/windows/install-freerdp.sh
	client=(--setenv WINDOWS=1 --bind "$PWD/target/freerdp:/freerdp")
fi
wait $!
part() {
	local share=$PWD/target/e2e/windows script=windows.py status=0
	if [ "$1" = stream ]; then
		share+=-stream script=windows_stream.py
	fi
	rm -rf "$share"
	mkdir -p "$share"
	timeout 180 dev/container/run.sh --user root "${client[@]}" \
		--bind "$PWD/dev/e2e:/e2e" --bind "$PWD/target/debug:/bin-debug" \
		--bind "$PWD/target/host/debug:/bin-host" \
		--bind "$PWD/target/wine/src/target/windows/x86_64-pc-windows-gnu/debug:/bin-win" --bind "$share:/share" \
		--setenv PYTHONDONTWRITEBYTECODE=1 --setenv "RUST_LOG=${RUST_LOG:-warn}" \
		client dbus-run-session -- python3 "/e2e/$script" > "$share/log" 2>&1 || status=$?
	grep '^PASS' "$share/log" || true
	[ $status -eq 0 ] || { echo "FAIL $1. See $share"; tail -n 20 "$share/log"; }
	return $status
}

[ $# -gt 0 ] || set -- rdp stream
status=0 pids=()
for name in "$@"; do part "$name" & pids+=($!); done
for pid in "${pids[@]}"; do wait "$pid" || status=1; done
[ $status -ne 0 ] || echo "ALL PASSED"
exit $status
