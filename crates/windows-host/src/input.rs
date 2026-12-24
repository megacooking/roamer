//! Types and clicks as the user of this computer would.
//!
//! Windows gives such input to whatever has the keyboard or is below the pointer. So
//! [`session`](crate::session) checks first that this is an app of the session, and
//! keys that would leave it are held back here.

#![expect(unsafe_code, reason = "Windows has a C interface")]

use std::collections::BTreeSet;

use roamer_protocol::keys;
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, WPARAM},
        UI::{
            Input::KeyboardAndMouse::{
                ACTIVATE_KEYBOARD_LAYOUT_FLAGS, GetKeyState, GetKeyboardLayout, HKL, INPUT,
                INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT,
                KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, KLF_NOTELLSHELL,
                KLF_SUBSTITUTE_OK, LoadKeyboardLayoutW, MOUSE_EVENT_FLAGS, MOUSEEVENTF_HWHEEL,
                MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN,
                MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
                MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT, SendInput,
                VIRTUAL_KEY, VK_CAPITAL, VK_NUMLOCK,
            },
            WindowsAndMessaging::{
                GetWindowThreadProcessId, PostMessageW, SetCursorPos, WM_INPUTLANGCHANGEREQUEST,
            },
        },
    },
    core::HSTRING,
};

const ESCAPE: u32 = 1;
const TAB: u32 = 15;
const CTRL: [u32; 2] = [29, 97];
const ALT: [u32; 2] = [56, 100];
const CAPS_LOCK: u32 = 58;
const NUM_LOCK: u32 = 69;
/// Keys that belong to Windows and not to an app: Print Screen, which copies all of the
/// screen, those that turn the computer off, the Windows keys, and those that start the
/// calculator, the mail program and so on.
const OF_WINDOWS: [u32; 15] = [
    99, 116, 125, 126, 140, 142, 143, 150, 155, 156, 157, 172, 217, 226, 171,
];

/// Whether Windows would take the key for itself and leave the app.
fn leaves_the_app(key: u32, held: &BTreeSet<u32>) -> bool {
    let is_held = |keys: [u32; 2]| keys.iter().any(|key| held.contains(key));
    OF_WINDOWS.contains(&key)
        || key == TAB && is_held(ALT)
        || key == ESCAPE && (is_held(ALT) || is_held(CTRL))
}

#[derive(Default)]
pub struct Input {
    /// What this has pressed and not let go of.
    keys: BTreeSet<u32>,
    buttons: BTreeSet<u32>,
    /// Windows with another keyboard layout than before.
    changed: Vec<(isize, isize)>,
}

impl Drop for Input {
    fn drop(&mut self) {
        self.release();
        for (window, layout) in self.changed.drain(..) {
            ask_for_layout(HWND(window as _), HKL(layout as _));
        }
    }
}

fn send(input: INPUT) {
    // SAFETY: the structure is as large as it says. Windows refuses it for windows of
    // administrators, and while the screen is locked.
    unsafe { SendInput(&[input], size_of::<INPUT>() as i32) };
}

fn send_mouse(flags: MOUSE_EVENT_FLAGS, data: i32, (dx, dy): (i32, i32)) {
    send(INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: data as u32,
                dwFlags: flags,
                ..MOUSEINPUT::default()
            },
        },
    });
}

fn send_key(key: u32, pressed: bool) {
    let Some((code, extended)) = keys::from_linux(key) else {
        return;
    };
    let mut flags = KEYEVENTF_SCANCODE;
    flags |= if pressed {
        KEYBD_EVENT_FLAGS(0)
    } else {
        KEYEVENTF_KEYUP
    };
    flags |= if extended {
        KEYEVENTF_EXTENDEDKEY
    } else {
        KEYBD_EVENT_FLAGS(0)
    };
    send(INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wScan: code.into(),
                dwFlags: flags,
                ..KEYBDINPUT::default()
            },
        },
    });
}

impl Input {
    /// Whether a drag is going on.
    pub fn has_button(&self) -> bool {
        !self.buttons.is_empty()
    }

    pub fn key(&mut self, key: u32, pressed: bool) {
        if !pressed {
            if self.keys.remove(&key) {
                send_key(key, false);
            }
        } else if !leaves_the_app(key, &self.keys) {
            self.keys.insert(key);
            send_key(key, true);
        }
    }

    /// With the numbers of Linux.
    pub fn button(&mut self, button: u32, pressed: bool) {
        let is_new = if pressed {
            self.buttons.insert(button)
        } else {
            self.buttons.remove(&button)
        };
        let (down, up, data) = match button {
            0x110 => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, 0),
            0x111 => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, 0),
            0x112 => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, 0),
            0x113 => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, 1),
            0x114 => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, 2),
            _ => return,
        };
        if is_new {
            send_mouse(if pressed { down } else { up }, data, (0, 0));
        }
    }

    /// Lets go of everything.
    pub fn release(&mut self) {
        for key in std::mem::take(&mut self.keys) {
            send_key(key, false);
        }
        for button in self.buttons.clone() {
            self.button(button, false);
        }
    }

    pub fn wheel(down: i32, right: i32) {
        // Windows counts up.
        if down != 0 {
            send_mouse(MOUSEEVENTF_WHEEL, -down, (0, 0));
        }
        if right != 0 {
            send_mouse(MOUSEEVENTF_HWHEEL, right, (0, 0));
        }
    }

    pub fn point((x, y): (i32, i32)) {
        // SAFETY: takes no pointers.
        let _ = unsafe { SetCursorPos(x, y) };
    }

    /// Moves the mouse itself, for games.
    pub fn push(x: i32, y: i32) {
        send_mouse(MOUSEEVENTF_MOVE, 0, (x, y));
    }

    pub fn locks(&mut self, caps: bool, num: bool) {
        for (key, code, wanted) in [(VK_CAPITAL, CAPS_LOCK, caps), (VK_NUMLOCK, NUM_LOCK, num)] {
            let VIRTUAL_KEY(key) = key;
            // SAFETY: takes no pointers.
            let is_on = unsafe { GetKeyState(key.into()) } & 1 != 0;
            // While it is down, the user is only just changing it.
            if is_on != wanted && !self.keys.contains(&code) {
                send_key(code, true);
                send_key(code, false);
            }
        }
    }

    /// Lets a window use the client's layout. The number is that of Windows, and 0 if
    /// the client does not know it.
    pub fn use_layout(&mut self, window: HWND, number: u32) {
        if number == 0 {
            return;
        }
        let name = HSTRING::from(format!("{number:08X}"));
        // SAFETY: the name lives long enough.
        unsafe {
            let flags = ACTIVATE_KEYBOARD_LAYOUT_FLAGS(KLF_NOTELLSHELL.0 | KLF_SUBSTITUTE_OK.0);
            let Ok(new) = LoadKeyboardLayoutW(&name, flags) else {
                return;
            };
            let old = GetKeyboardLayout(GetWindowThreadProcessId(window, None));
            if new == old {
                return;
            }
            let window_number = window.0 as isize;
            if !self.changed.iter().any(|(it, _)| *it == window_number) {
                self.changed.push((window_number, old.0 as isize));
            }
            ask_for_layout(window, new);
        }
    }
}

fn ask_for_layout(window: HWND, layout: HKL) {
    let layout = LPARAM(layout.0 as isize);
    // SAFETY: takes no pointers.
    let _ = unsafe { PostMessageW(Some(window), WM_INPUTLANGCHANGEREQUEST, WPARAM(0), layout) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_key_leaves_the_app() {
        let held = |keys: &[u32]| keys.iter().copied().collect::<BTreeSet<_>>();
        let (delete, shift, letter) = (111, 42, 30);
        for (key, held_keys) in [(125, &[][..]), (99, &[]), (TAB, &[56]), (TAB, &[42, 100])] {
            assert!(leaves_the_app(key, &held(held_keys)), "{key}");
        }
        // The Start menu and the Task Manager.
        assert!(leaves_the_app(ESCAPE, &held(&[29])));
        assert!(leaves_the_app(ESCAPE, &held(&[97, shift])));
        for key in [ESCAPE, TAB, letter, delete] {
            assert!(!leaves_the_app(key, &held(&[shift])), "{key}");
        }
        assert!(!leaves_the_app(TAB, &held(&[29])));
    }
}
