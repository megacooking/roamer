#!/usr/bin/env bash
# Put roamer.exe and its viewer, FreeRDP, into one folder that can be copied to a
# Windows computer:
#
#   dev/windows/package.sh
#
# It ends up in target/roamer-windows. Needs what build.sh needs, and also python3,
# tar and zstd. The viewer is downloaded from MSYS2 on the first run.
#
# To move to newer versions, run this, and then the tests in dev/e2e again:
#
#   python3 -I dev/windows/viewer.py --update      (also needs objdump)
set -euo pipefail
cd "$(dirname "$0")/../.."
python3 -I dev/windows/viewer.py
dev/windows/build.sh build --release -p roamer-cli
cp target/windows/x86_64-pc-windows-gnu/release/roamer.exe target/roamer-windows/
cp LICENSE target/roamer-windows/
