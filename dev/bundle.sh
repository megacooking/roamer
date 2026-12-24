#!/usr/bin/env bash
# Put the programs of Roamer and their licences into one folder, as the download has them.
#
#   dev/bundle.sh TARGET FOLDER PROGRAM...      for example:
#   dev/bundle.sh x86_64-unknown-linux-gnu Roamer target/release/roamer-gui ...
#
# The window finds the other programs beside itself, and installs them from there.
set -euo pipefail
target=${1:?missing target}
folder=${2:?missing folder}
shift 2
root=$(dirname "$0")/..
licences=$folder/licenses
mkdir -p "$licences"
cp "$@" "$folder/"
cp "$root/dist/licenses/"* "$licences/"
cp "$root/LICENSE" "$licences/ROAMER.txt"
packages=()
for program in "$@"; do
	name=$(basename "$program" .exe)
	case $name in
	roamer) packages+=(roamer-cli) ;;
	roamer-gui)
		packages+=("$name")
		cp "$root/crates/gui/fonts/OFL.txt" "$licences/FONT.txt"
		;;
	roamer-compositor)
		packages+=("$name")
		cp "$root/crates/compositor/LICENSE" "$licences/COMPOSITOR.txt"
		;;
	*) packages+=("$name") ;;
	esac
done
python=$(command -v python3 || command -v python)
"$python" "$root/dev/notices.py" "$target" "${packages[@]}" > "$licences/LIBRARIES.txt"
echo "commit ${GITHUB_SHA:-$(git -C "$root" rev-parse HEAD)}" > "$licences/SOURCE.txt"
