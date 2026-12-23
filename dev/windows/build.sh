#!/usr/bin/env bash
# Build roamer-agent.exe on Linux, in the container from:
#
#   dev/container/build-rootfs.sh windows
#
#   dev/windows/build.sh [cargo arguments]      default: build --release -p roamer-agent
#
# The program ends up in target/x86_64-pc-windows-gnu/release/roamer-agent.exe.
# Rust and the crates are downloaded into the container on the first run.
set -euo pipefail
cd "$(dirname "$0")/../.."
[ $# -gt 0 ] || set -- build --release -p roamer-agent
exec dev/container/run.sh --user root --net host --bind "$PWD:/src" \
	--setenv RUSTUP_HOME=/opt/rustup --setenv CARGO_HOME=/opt/cargo \
	--setenv CARGO_BUILD_TARGET=x86_64-pc-windows-gnu \
	windows sh -ec '
		rustup toolchain list | grep -q stable || rustup -q toolchain install stable --profile minimal -c clippy
		rustup -q target add "$CARGO_BUILD_TARGET"
		cd /src
		exec cargo "$@"' sh "$@"
