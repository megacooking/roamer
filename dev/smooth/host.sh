#!/bin/sh
# Runs in the host container as its root: an agent with the game, as in dev/e2e/host.sh.
set -eu
become="unshare --user --map-user=1000 --map-group=1000"
as_dev() {
	$become env -i PATH="$PATH" LANG=C.UTF-8 USER=dev LOGNAME=dev HOME=/tmp/home XDG_RUNTIME_DIR=/run/user/1000 "$@"
}
install -d -m 700 /run/user/1000 /tmp/home
chmod 755 /run/user
cd /tmp/home
python3 /smooth/net.py host "$WAY" &
python3 /smooth/usage.py host &
apps=/tmp/home/.local/share/applications
as_dev mkdir -p "$apps"
printf '[Desktop Entry]\nType=Application\nName=Smooth\nExec=env STILL=%s python3 /smooth/game.py %s\n' "$STILL" "$GAME" > "$apps/smooth.desktop"
agent="/bin-host/roamer agent"
as_dev $agent publish smooth
as_dev $agent --compositor /bin-host/roamer-compositor encoder "$ENCODER" $ENCODER_SETTINGS
as_dev $agent pair | sed -n 's/Pairing code: //p' > /share/code
exec $become env -i PATH="$PATH" LANG=C.UTF-8 USER=dev LOGNAME=dev HOME=/tmp/home XDG_RUNTIME_DIR=/run/user/1000 \
	RUST_LOG="$HOST_LOG" $agent serve --listen 127.0.0.1:47600 --compositor /bin-host/roamer-compositor
