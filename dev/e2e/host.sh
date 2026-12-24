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
compositor=/bin-host/roamer-compositor
if [ -n "${SNAPPING:-}" ]; then
	compositor=/tmp/compositor
	printf '#!/bin/sh\n[ "$1" = encoders ] || set -- "$@" --snapping %s\nexec /bin-host/roamer-compositor "$@"\n' "$SNAPPING" > $compositor
	chmod 755 $compositor
fi
printf '[Desktop Entry]\nType=Application\nName=Tone\nExec=xterm -T Tone -e python3 /e2e/tone.py\n' > "$apps/tone.desktop"
printf '[Desktop Entry]\nType=Application\nName=Runner\nExec=xterm -T Runner -e python3 /e2e/runner.py\n' > "$apps/runner.desktop"
for name in wayland x11; do
	printf '[Desktop Entry]\nType=Application\nName=Game\nExec=python3 /e2e/game.py %s\n' $name > "$apps/game-$name.desktop"
done
as_dev $agent publish tone runner game-wayland game-x11 org.xfce.mousepad debian-xterm org.gnome.TextEditor org.gnome.Terminal
as_dev $agent --compositor $compositor encoder "$ENCODER"
as_dev $agent apps
as_dev $agent pair | sed -n 's/Pairing code: //p' > /share/code
as_dev $agent serve --listen 127.0.0.1:47600 --compositor $compositor $AGENT_OPTIONS &
exec python3 /e2e/check.py
