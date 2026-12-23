#!/usr/bin/env bash
# Build the patched Weston that the Linux backend runs, and install it under a private prefix.
#
#   weston/build.sh [prefix]      default prefix: /opt/weston
#
# Run it as a user that can write the prefix. It never touches a Weston from the distribution.
# To undo it, delete the prefix. docs/linux-host.md lists the packages it needs.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
prefix=${1:-/opt/weston}
work=${WESTON_WORK:-${XDG_CACHE_HOME:-$HOME/.cache}/remote-app-suite/weston-src}

repo=https://github.com/microsoft/weston-mirror.git
port=01dc3633d5a9e5a6f443c2c1a647d44efcec8ecf  # user/benhill/freerdp-3x-port, 2026-05-19
fixes=7fbf69314f8a74450c265650232f66f59a4e0630 # working, 2026-09-10

mkdir -p "$work"
cd "$work"
[ -d .git ] || git init -q
for commit in "$port" "$fixes"; do
	git cat-file -e "$commit^{commit}" 2>/dev/null || git fetch -q "$repo" "$commit"
done

export GIT_AUTHOR_NAME=remote-app-suite GIT_AUTHOR_EMAIL=ras@localhost
export GIT_COMMITTER_NAME=remote-app-suite GIT_COMMITTER_EMAIL=ras@localhost
git checkout -q --force --detach "$port"
git am -q --keep-cr "$here"/patches/0001-*.patch
# Patch 0001 already holds the one hunk that conflicts, so keeping our side loses nothing.
git merge -q -X ours -m "Merge fixes from working" "$fixes"
find "$here/patches" -name "*.patch" ! -name "0001-*" | sort | xargs git am -q --keep-cr

# Bake in the library path. LD_LIBRARY_PATH would leak into every app that Weston starts.
export LDFLAGS="-Wl,-rpath,$prefix/lib -Wl,-rpath,$prefix/lib/weston"

rm -rf build
meson setup build --prefix="$prefix" --libdir=lib --buildtype=release -Db_ndebug=false \
	-Dbackend-default=rdp -Dbackend-rdp=true \
	-Dbackend-drm=false -Dbackend-drm-screencast-vaapi=false -Dbackend-headless=false \
	-Dbackend-wayland=false -Dbackend-x11=false -Dbackend-fbdev=false \
	-Drenderer-gl=false -Dxwayland=true -Dweston-launch=false -Dlauncher-logind=false \
	-Dscreenshare=false -Dsystemd=false -Dwslgd=false -Dremoting=false -Dpipewire=false \
	-Dshell-rdprail=true -Dshell-desktop=true -Dshell-fullscreen=false \
	-Dshell-ivi=false -Dshell-kiosk=false \
	-Dcolor-management-lcms=false -Dcolor-management-colord=false \
	-Ddemo-clients=false -Dsimple-clients=[] -Dtools=[] \
	-Dresize-pool=false -Dwcap-decode=false -Dtest-junit-xml=false
ninja -C build
ninja -C build install
echo "installed $prefix/bin/weston"
