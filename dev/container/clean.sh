#!/usr/bin/env bash
# Delete the container images and the Weston build that build-rootfs.sh and build-weston.sh made.
set -euo pipefail
cache=${ROAMER_CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/roamer}
[ -d "$cache" ] || exit 0
exec unshare --map-auto --map-root-user rm -rf --one-file-system -- "$cache"
