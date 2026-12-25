#!/usr/bin/env bash
# Run a command inside a container image as an unprivileged user.
#
#   dev/container/run.sh [options] <host|client> <command> [args...]
#
#   --user NAME      dev (default), other, or root (root of the container, not of this machine)
#   --net host|none  none (default) gives the container a private loopback and nothing else
#   --bind SRC:DST   bind mount SRC read-write at DST. Repeatable.
#   --setenv K=V     set an environment variable. Repeatable.
#   --gpu            pass the GPU render nodes, and the driver of NVIDIA for encoding video.
#                    Only --user root can open them, because it maps to your own user id.
#
# The container never sees this machine's runtime directory, D-Bus, X11 or Wayland sockets.
# All containers of an image share its files. Every Xvfb :0 writes its keymap to the same file
# in /var/lib/xkb, and ends if another one deletes it. So each container has its own there.
set -euo pipefail

user=dev net=none
extra=()
while [[ ${1:-} == --* ]]; do
	case $1 in
		--user) user=$2; shift 2 ;;
		--net) net=$2; shift 2 ;;
		--bind) extra+=(--bind "${2%%:*}" "${2#*:}"); shift 2 ;;
		--gpu)
			extra+=(--dev-bind /dev/dri /dev/dri --ro-bind /sys /sys)
			# The driver of NVIDIA has to be the one that the kernel has loaded.
			for file in /dev/nvidia{0,ctl,-uvm} /usr/lib/x86_64-linux-gnu/lib{cuda,nvidia-encode,nvcuvid}.so.1; do
				[ ! -e "$file" ] || extra+=(--dev-bind "$(realpath "$file")" "$file")
			done
			shift ;;
		--setenv) extra+=(--setenv "${2%%=*}" "${2#*=}"); shift 2 ;;
		*) echo "unknown option $1" >&2; exit 2 ;;
	esac
done
image=${1:?missing image}; shift
cache=${ROAMER_CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/roamer}
root=$cache/$image

case $user in
	root) uid=0 home=/root ;;
	dev) uid=1000 home=/home/dev ;;
	other) uid=1001 home=/home/other ;;
	*) echo "unknown user $user" >&2; exit 2 ;;
esac
case $net in
	host) extra+=(--ro-bind /etc/resolv.conf /etc/resolv.conf) ;;
	none) extra+=(--unshare-net) ;;
	*) echo "unknown net $net" >&2; exit 2 ;;
esac

exec unshare --map-auto --map-root-user \
	bwrap --bind "$root" / --dev /dev --proc /proc --tmpfs /run --tmpfs /tmp \
	--tmpfs /var/lib/xkb \
	--perms 1777 --dir /tmp/.X11-unix \
	--perms 0755 --dir /run/user --perms 0700 --dir "/run/user/$uid" --chmod 1777 /tmp \
	--unshare-pid --unshare-ipc --unshare-uts --hostname "roamer-$image" --die-with-parent --new-session \
	--cap-add ALL --clearenv --setenv PATH /usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin \
	--setenv HOME "$home" --setenv USER "$user" --setenv LOGNAME "$user" --setenv LANG C.UTF-8 \
	--setenv XDG_RUNTIME_DIR "/run/user/$uid" \
	--setenv GST_PLUGIN_FEATURE_RANK x264enc:NONE,openh264enc:MAX \
	"${extra[@]}" \
	/bin/sh -c 'uid=$1; shift; [ "$uid" = 0 ] && cd && exec "$@"; chown "$uid:$uid" "$XDG_RUNTIME_DIR"; cd "$HOME"; exec setpriv --reuid "$uid" --regid "$uid" --clear-groups --inh-caps=-all --bounding-set=-all --no-new-privs "$@"' sh "$uid" "$@"
