#!/usr/bin/env bash
# Run the agent's tests as Windows programs, in Wine.
#
#   dev/windows/test.sh [cargo arguments]      default: test -p roamer-agent
#
# Wine lacks two socket options that Windows has and that quinn-udp insists on.
# So this works on a copy in target/wine with a changed quinn-udp. The program
# from build.sh never contains that change.
#
# Wine is not Windows. It has no Remote Desktop server, no other sessions and no
# real access control, so none of that is tested here.
set -euo pipefail
cd "$(dirname "$0")/../.."
[ $# -gt 0 ] || set -- test -p roamer-agent

copy=target/wine/src
mkdir -p "$copy"
rsync -a --delete --exclude /target --exclude /.git --exclude /quinn-udp ./ "$copy/"

version=$(sed -n '/^name = "quinn-udp"$/{n;s/version = "\(.*\)"/\1/p}' Cargo.lock)
if [ ! -e "$copy/quinn-udp/.done-$version" ]; then
	cargo fetch -q --locked
	rm -rf "$copy/quinn-udp"
	cp -r "${CARGO_HOME:-$HOME/.cargo}"/registry/src/*/quinn-udp-"$version" "$copy/quinn-udp"
	python3 -I - "$copy/quinn-udp/src/windows.rs" <<-'PY'
		import re, sys
		path = sys.argv[1]
		text = open(path).read()
		# Wine cannot say whether an IPv4 socket is only for IPv6.
		text, one = re.subn(r"if rc == -1 \{\s*return Err\(io::Error::last_os_error\(\)\);\s*\}\s*result != 0",
		                    "rc == -1 || result != 0", text)
		# Wine cannot tell how congested the network is.
		text, two = re.subn(r"(WinSock::IP(?:V6)?_RECVECN,\s*OPTION_ON,\s*\))\?;", r"\1.ok();", text)
		assert (one, two) == (1, 2), "quinn-udp has changed. Look at this script again"
		open(path, "w").write(text)
	PY
	touch "$copy/quinn-udp/.done-$version"
fi
sed -i 's/^members = \[/exclude = ["quinn-udp"]\n&/' "$copy/Cargo.toml"
printf '\n[patch.crates-io]\nquinn-udp = { path = "quinn-udp" }\n' >> "$copy/Cargo.toml"

exec "$copy/dev/windows/build.sh" "$@"
