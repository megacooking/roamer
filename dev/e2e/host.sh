#!/bin/sh
# Runs in the host container as its root: starts the agent as a normal user,
# with no desktop at all, and then answers what the client part asks for.
set -eu
as_dev() {
	setpriv --reuid 1000 --regid 1000 --clear-groups --inh-caps=-all --bounding-set=-all --no-new-privs \
		env -i PATH="$PATH" LANG=C.UTF-8 USER=dev LOGNAME=dev HOME=/tmp/home XDG_RUNTIME_DIR=/run/user/1000 "$@"
}
agent=/bin-debug/roamer-agent
# A new home every time. Apps remember things from one run to the next.
install -d -o 1000 -g 1000 -m 700 /run/user/1000 /tmp/home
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
as_dev $agent publish tone org.xfce.mousepad debian-xterm org.gnome.TextEditor org.gnome.Terminal
as_dev $agent apps
as_dev $agent pair | sed -n 's/Pairing code: //p' > /share/code
as_dev $agent serve --listen 127.0.0.1:47600 --compositor /bin-host/roamer-compositor $AGENT_OPTIONS &
exec python3 /e2e/check.py
