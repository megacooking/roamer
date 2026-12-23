#!/usr/bin/env bash
# Delete the container images and the Weston build that build-rootfs.sh and build-weston.sh made.
set -euo pipefail
cache=${RAS_CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/remote-app-suite}
[ -d "$cache" ] || exit 0
exec unshare --map-auto --map-root-user rm -rf --one-file-system -- "$cache"
