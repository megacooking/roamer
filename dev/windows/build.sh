#!/usr/bin/env bash
# Build roamer.exe and roamer-viewer.exe on Linux, in the container from:
#
#   dev/container/build-rootfs.sh windows
#
#   dev/windows/build.sh [cargo arguments]      default: build --release
#
# test.sh runs the tests in Wine.
# The programs end up in target/windows/x86_64-pc-windows-gnu/release.
# Rust and the crates are downloaded into the container on the first run.
set -euo pipefail
cd "$(dirname "$0")/../.."
[ $# -gt 0 ] || set -- build --release
exec dev/container/run.sh --user root --net host --bind "$PWD:/src" \
	--setenv RUSTUP_HOME=/opt/rustup --setenv CARGO_HOME=/opt/cargo \
	--setenv CARGO_BUILD_TARGET=x86_64-pc-windows-gnu --setenv CARGO_TARGET_DIR=/src/target/windows \
	--setenv CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUNNER=wine --setenv WINEDEBUG=-all \
	windows sh -ec '
		rustup toolchain list | grep -q stable || rustup -q toolchain install stable --profile minimal -c clippy
		rustup -q target add "$CARGO_BUILD_TARGET"
		if [ "$1" = test ] && [ ! -e ~/.wine/.complete ]; then
			# The container ends with its command. Wine would not be done by then.
			wineboot --init
			wineserver --wait
			touch ~/.wine/.complete
		fi
		cd /src
		exec cargo "$@"' sh "$@"
