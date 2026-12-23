#!/bin/bash
# Tests the Windows agent with the real client: the agent runs as a service in
# Wine, and FreeRDP's own server, which wants a login, stands in for Remote
# Desktop. It shows a whole screen, because it knows no RemoteApp. Who is signed
# in comes from a file, see dev/windows/test.sh.
#
#   dev/e2e/windows.sh
#
# With WINDOWS=1 the client is roamer.exe.
#
# The log and a screenshot go to target/e2e/windows.
set -euo pipefail
cd "$(dirname "$0")/../.."
# Wine cannot draw the window.
[ -n "${WINDOWS:-}" ] && gui=() || gui=(-p roamer-gui --features roamer-gui/driver)
cargo build -q -p roamer-cli "${gui[@]}" &
dev/windows/test.sh build -q > /dev/null
client=()
if [ -n "${WINDOWS:-}" ]; then
	dev/windows/install-freerdp.sh
	client=(--setenv WINDOWS=1 --bind "$PWD/target/freerdp:/freerdp")
fi
wait $!
share=$PWD/target/e2e/windows
rm -rf "$share"
mkdir -p "$share"
status=0
timeout 100 dev/container/run.sh --user root "${client[@]}" --bind "$PWD/dev/e2e:/e2e" --bind "$PWD/target/debug:/bin-debug" \
	--bind "$PWD/target/wine/src/target/windows/x86_64-pc-windows-gnu/debug:/bin-win" --bind "$share:/share" \
	--setenv PYTHONDONTWRITEBYTECODE=1 --setenv "RUST_LOG=${RUST_LOG:-warn}" \
	client dbus-run-session -- python3 /e2e/windows.py > "$share/log" 2>&1 || status=$?
grep '^PASS' "$share/log" || true
[ $status -eq 0 ] && echo "ALL PASSED" || { echo "FAIL. See $share"; tail -n 8 "$share/log"; }
exit $status
