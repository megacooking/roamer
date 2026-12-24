#!/usr/bin/env bash
# Build the programs for Windows on Linux, in the container from:
#
#   dev/container/build-rootfs.sh windows
#
#   dev/windows/build.sh [cargo arguments]      default: build --release
#
# test.sh runs the tests in Wine.
# The programs end up in target/windows/x86_64-pc-windows-gnu/release.
# A release of the window, with -p roamer-gui, needs target/shaders from shaders.py.
# Rust and the crates are downloaded into the container on the first run.
set -euo pipefail
cd "$(dirname "$0")/../.."
[ $# -gt 0 ] || set -- build --release
shaders=()
[ ! -d target/shaders ] || shaders=(--setenv GPUI_SHADERS_DIR=/src/target/shaders)
exec dev/container/run.sh --user root --net host --bind "$PWD:/src" \
	--setenv RUSTUP_HOME=/opt/rustup --setenv CARGO_HOME=/opt/cargo \
	--setenv CARGO_BUILD_TARGET=x86_64-pc-windows-gnu --setenv CARGO_TARGET_DIR=/src/target/windows \
	--setenv CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUNNER=wine --setenv WINEDEBUG=-all \
	"${shaders[@]}" windows sh -ec '
		# Only cargo may write to the output, because others read it.
		exec 3>&1 >&2
		rustup toolchain list | grep -q stable || rustup -q toolchain install stable --profile minimal -c clippy
		rustup -q target add "$CARGO_BUILD_TARGET"
		if [ "$1" = test ] && [ ! -e ~/.wine/.complete ]; then
			# The container ends with its command. Wine would not be done by then.
			wineboot --init
			wineserver --wait
			touch ~/.wine/.complete
		fi
		cd /src
		exec cargo "$@" >&3 3>&-' sh "$@"
