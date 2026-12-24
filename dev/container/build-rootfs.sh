#!/usr/bin/env bash
# Build a rootless Debian root filesystem for development and tests.
#
#   dev/container/build-rootfs.sh host     Debian trixie, builds the compositor and runs the host
#   dev/container/build-rootfs.sh client   Debian sid, runs xfreerdp3 and roamer-viewer without a screen
#   dev/container/build-rootfs.sh windows  Debian trixie, builds the Windows agent and runs it in Wine
#
# Nothing is installed on the machine that runs this script. The only output is
# ${ROAMER_CACHE:-~/.cache/roamer}/<image>. Remove it with dev/container/clean.sh,
# because the files belong to subordinate user ids and a plain rm cannot delete them.
set -euo pipefail
PATH=$PATH:/usr/sbin:/sbin # chroot lives there, and Debian leaves it out of user PATHs

here=$(cd "$(dirname "$0")" && pwd)
image=${1:?usage: build-rootfs.sh host|client|windows}
cache=${ROAMER_CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/roamer}
packages=$here/packages-$image.txt
[ -r "$packages" ] || { echo "unknown image: $image" >&2; exit 2; }

case $image in
	host|windows) suite=trixie ;;
	client) suite=sid ;;
esac

target=$cache/$image
[ -e "$target" ] && { echo "$target already exists, run clean.sh first" >&2; exit 1; }
mkdir -p "$cache"

mmdebstrap=$(command -v mmdebstrap || true)
if [ -z "$mmdebstrap" ]; then
	# apt-get download only fetches the file. It does not change the system.
	tools=$cache/tools
	mkdir -p "$tools"
	(cd "$tools" && apt-get download mmdebstrap && dpkg-deb -x mmdebstrap_*.deb .)
	mmdebstrap=$tools/usr/bin/mmdebstrap
fi

tarball=$(mktemp -p "$cache" "$image.XXXXXX.tar")
trap 'rm -f "$tarball"' EXIT
include=$(grep -vE '^\s*(#|$)' "$packages" | paste -sd,)

# On Ubuntu mmdebstrap does not find the keys of Debian by itself.
keys=/usr/share/keyrings/debian-archive-keyring.gpg
[ -r $keys ] || { echo "$keys is missing. It is in the package debian-archive-keyring" >&2; exit 1; }

"$mmdebstrap" --mode=unshare --variant=apt --format=tar --keyring="$keys" \
	--aptopt='APT::Install-Recommends "false"' \
	--include="$include" \
	"$suite" "$tarball" "deb http://deb.debian.org/debian $suite main"

mkdir "$target"
unshare --map-auto --map-root-user tar -C "$target" --numeric-owner -xpf "$tarball" --exclude='./dev/*'
# This runs after the slow download so that a mistake here does not throw the download away.
unshare --map-auto --map-root-user chroot "$target" /bin/sh -ec '
	PATH=/usr/sbin:/usr/bin:/sbin:/bin
	useradd --create-home --uid 1000 --shell /bin/bash dev
	useradd --create-home --uid 1001 --shell /bin/bash other
'
echo "built $target"
