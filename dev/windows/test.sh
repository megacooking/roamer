#!/usr/bin/env bash
# Run the tests of the agent and the client as Windows programs, in Wine.
#
#   dev/windows/test.sh [cargo arguments]      default: test for all but the compositor
#
# Wine lacks two socket options that Windows has and that quinn-udp insists on.
# So this works on a copy in target/wine with a changed quinn-udp. The program
# from build.sh never contains that change.
#
# Wine also cannot say who is signed in. In the copy, that is the list in the file
# C:\signed-in instead, with lines such as: 2 PC\name. Their token is that of the agent.
#
# Wine is not Windows. It has no Remote Desktop server, no sessions and no real
# access control, so none of that is tested here.
set -euo pipefail
cd "$(dirname "$0")/../.."
[ $# -gt 0 ] || set -- test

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
python3 -I - "$copy/crates/core/src/agent/windows/system.rs" <<-'PY'
	import sys
	path = sys.argv[1]
	text = open(path).read()
	for name in ("signed_in()", "sign_out(session: u32)"):
	    assert text.count(f"pub fn {name}") == 1, "system.rs has changed. Look at this script again"
	    text = text.replace(f"pub fn {name}", f"#[allow(dead_code)]\npub fn real_{name}")
	text += r"""
	const SIGNED_IN: &str = r"C:\signed-in";

	pub fn signed_in() -> io::Result<Vec<SignedIn>> {
	    let list = std::fs::read_to_string(SIGNED_IN).unwrap_or_default();
	    let entry = |line: &str| {
	        let (session, account) = line.split_once(' ').unwrap();
	        SignedIn { session: session.parse().unwrap(), account: account.parse().unwrap(), active: true }
	    };
	    Ok(list.lines().map(entry).collect())
	}

	pub fn sign_out(session: u32) -> io::Result<()> {
	    let list = std::fs::read_to_string(SIGNED_IN)?;
	    let stays = |line: &&str| !line.starts_with(&format!("{session} "));
	    std::fs::write(SIGNED_IN, list.lines().filter(stays).collect::<Vec<_>>().join("\n"))
	}
	"""
	open(path, "w").write(text)
PY
python3 -I - "$copy/crates/core/src/agent/windows/process.rs" <<-'PY'
	import sys
	path = sys.argv[1]
	text = open(path).read()
	old = "match unsafe { WTSQueryUserToken(session, &mut token) } {"
	assert text.count(old) == 1, "process.rs has changed. Look at this script again"
	# Everything in Wine runs as the same user.
	text = text.replace(old, "let _ = WTSQueryUserToken;\n    match unsafe { OpenProcessToken(GetCurrentProcess(), windows::Win32::Security::TOKEN_ALL_ACCESS, &mut token) } {")
	open(path, "w").write(text)
PY
python3 -I - "$copy/crates/windows-host/src/window.rs" <<-'PY'
	import sys
	path = sys.argv[1]
	text = open(path).read()
	old = "PrintWindow(window, canvas.context, WITH_GPU).as_bool()"
	assert text.count(old) == 1, "window.rs has changed. Look at this script again"
	# In Wine, only the program that has the window can do that. What shows on the screen
	# is good enough here.
	text = text.replace(old, "copy_from_screen(window, canvas.context, outside)")
	text += """
	unsafe fn copy_from_screen(window: HWND, to: HDC, place: Rectangle) -> bool {
	    use windows::Win32::Graphics::Gdi::{BitBlt, GetDC, ReleaseDC, SRCCOPY};
	    let _ = (window, PrintWindow, WITH_GPU);
	    unsafe {
	        let screen = GetDC(None);
	        let copied = BitBlt(to, 0, 0, place.width, place.height, Some(screen), place.x, place.y, SRCCOPY);
	        ReleaseDC(None, screen);
	        copied.is_ok()
	    }
	}
	"""
	open(path, "w").write(text)
PY
sed -i 's/^members = \[/exclude = ["quinn-udp"]\n&/' "$copy/Cargo.toml"
printf '\n[patch.crates-io]\nquinn-udp = { path = "quinn-udp" }\n' >> "$copy/Cargo.toml"

exec "$copy/dev/windows/build.sh" "$@"
