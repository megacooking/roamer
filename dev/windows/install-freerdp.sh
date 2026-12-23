#!/usr/bin/env bash
# Run `roamer.exe install-freerdp` in Wine, for the tests in dev/e2e:
#
#   dev/windows/install-freerdp.sh
#
# The result stays in target/freerdp, until packages.lock changes. The first run
# downloads about 180 MB from MSYS2.
set -euo pipefail
cd "$(dirname "$0")/../.."
if cmp -s target/freerdp/packages.lock crates/client-core/src/freerdp/packages.lock; then
	exit
fi
dev/windows/build.sh build -q --release -p roamer-cli
rm -rf target/freerdp
mkdir -p target/freerdp
dev/container/run.sh --user root --net host --setenv WINEDEBUG=-all --setenv WINEPREFIX=/tmp/wine \
	--bind "$PWD/target/windows/x86_64-pc-windows-gnu/release:/roamer" --bind "$PWD/target/freerdp:/freerdp" \
	client sh -ec '
		wineboot --init > /dev/null 2>&1
		wine /roamer/roamer.exe install-freerdp
		cp /tmp/wine/drive_c/users/root/AppData/Local/roamer/data/freerdp/* /freerdp/'
