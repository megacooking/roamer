#!/usr/bin/env bash
# Build roamer-compositor in the container from:
#
#   dev/container/build-rootfs.sh host
#
#   dev/compositor/build.sh [cargo arguments]   default: build --release -p roamer-compositor
#
# The program ends up in target/host/release/roamer-compositor.
# With GPU=1 the tests can use this computer's GPU, and there are more of them.
# Rust and the crates are downloaded into the container on the first run.
set -euo pipefail
cd "$(dirname "$0")/../.."
[ $# -gt 0 ] || set -- build --release -p roamer-compositor
gpu=()
[ -z "${GPU:-}" ] || gpu=(--gpu)
exec dev/container/run.sh --user root --net host "${gpu[@]}" --bind "$PWD:/src" \
	--setenv RUSTUP_HOME=/opt/rustup --setenv CARGO_HOME=/opt/cargo \
	--setenv CARGO_TARGET_DIR=/src/target/host \
	host sh -ec '
		rustup toolchain list | grep -q stable || rustup -q toolchain install stable --profile minimal -c clippy
		cd /src
		exec cargo "$@"' sh "$@"
