#!/bin/sh
# Runs in the host container as its root: starts the agent as a normal user,
# with no desktop at all, and then answers what the client part asks for.
set -eu
become="setpriv --reuid 1000 --regid 1000 --clear-groups --inh-caps=-all --bounding-set=-all --no-new-privs"
owner=1000
if [ -n "${GPU:-}" ]; then
	# Only this container's root may open the GPU. Seen from inside, it is not root.
	become="unshare --user --map-user=1000 --map-group=1000"
	owner=0
fi
as_dev() {
	$become env -i PATH="$PATH" LANG=C.UTF-8 USER=dev LOGNAME=dev HOME=/tmp/home XDG_RUNTIME_DIR=/run/user/1000 "$@"
}
agent="/bin-debug/roamer agent"
# A new home every time. Apps remember things from one run to the next.
install -d -o $owner -g $owner -m 700 /run/user/1000 /tmp/home
chmod 755 /run/user
cd /tmp/home

if as_root=$($agent --state /tmp/root-state serve 2>&1); then
	echo "FAIL the agent runs as root"
else
	echo "$as_root" > /share/as-root
fi
python3 /e2e/relay.py host &
apps=/tmp/home/.local/share/applications
as_dev mkdir -p "$apps"
printf '[Desktop Entry]\nType=Application\nName=Tone\nExec=xterm -T Tone -e python3 /e2e/tone.py\n' > "$apps/tone.desktop"
printf '[Desktop Entry]\nType=Application\nName=Runner\nExec=xterm -T Runner -e python3 /e2e/runner.py\n' > "$apps/runner.desktop"
for name in wayland x11; do
	printf '[Desktop Entry]\nType=Application\nName=Game\nExec=python3 /e2e/game.py %s\n' $name > "$apps/game-$name.desktop"
done
printf '[Desktop Entry]\nType=Application\nName=Counter\nExec=python3 /e2e/counter.py\n' > "$apps/counter.desktop"
as_dev python3 /e2e/icon.py files
as_dev $agent publish icons no-icon tone runner counter game-wayland game-x11 org.xfce.mousepad debian-xterm org.gnome.TextEditor org.gnome.Terminal
if [ "$PART" = sync ]; then
	for mode in late never release; do
		printf '[Desktop Entry]\nType=Application\nName=Sync\nExec=/bin-host/roamer-test-sync %s\n' $mode > "$apps/sync-$mode.desktop"
	done
	printf '[Desktop Entry]\nType=Application\nName=Cube\nExec=vkcube --wsi wayland\n' > "$apps/cube-wayland.desktop"
	printf '[Desktop Entry]\nType=Application\nName=Cube\nExec=vkcube --wsi xcb\n' > "$apps/cube-x11.desktop"
	as_dev $agent publish sync-late sync-never sync-release cube-wayland cube-x11
	# So it says who syncs explicitly.
	HOST_LOG=info,roamer_compositor=debug
fi
as_dev $agent --compositor /bin-host/roamer-compositor encoder "$ENCODER" $ENCODER_SETTINGS
as_dev $agent snapping ${SNAPPING:-}
as_dev $agent apps
as_dev $agent pair | sed -n 's/Pairing code: //p' > /share/code
as_dev ${HOST_LOG:+RUST_LOG=$HOST_LOG} $agent serve --listen 127.0.0.1:47600 --compositor /bin-host/roamer-compositor $AGENT_OPTIONS &
exec python3 /e2e/check.py
