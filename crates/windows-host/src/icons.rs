//! The icons of the windows, for the client's taskbar.
//!
//! Windows does not say when an app changes one. So a thread of its own asks now and then,
//! which also keeps an app that hangs from holding up anything else.

#![expect(unsafe_code, reason = "Windows has a C interface")]

use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    sync::mpsc::{self, RecvTimeoutError, Sender},
    thread,
    time::{Duration, Instant},
};

use roamer_protocol::{
    icon::{self, Icon, Picture, SIDES, Writer},
    pipe::Out,
    stream::ICON,
};
use tracing::{debug, warn};
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, WPARAM},
        Graphics::Gdi::DeleteObject,
        UI::{Shell::SHDefExtractIconW, WindowsAndMessaging::*},
    },
    core::HSTRING,
};

use crate::{
    apps::{open, program},
    cursor::drawn,
};

const EVERY: Duration = Duration::from_secs(1);
/// How long an app may take to say which icon it has, in milliseconds.
const ANSWER: u32 = 100;

/// A window with its number, its handle and its process.
type Asked = (u32, isize, u32);

pub struct Icons {
    asked: BTreeSet<Asked>,
    windows: Sender<BTreeSet<Asked>>,
}

/// What a window has now.
#[derive(Default)]
struct Known {
    icon: Option<Icon>,
    /// Where it is from, so that a file is not read again for the same icon.
    file: Option<(String, i32)>,
}

impl Icons {
    /// Ends when this is dropped.
    pub fn start(out: Out) -> io::Result<Self> {
        let (windows, changes) = mpsc::channel::<BTreeSet<Asked>>();
        let run = move || {
            let mut asked = BTreeSet::new();
            let mut known: BTreeMap<u32, Known> = BTreeMap::new();
            let mut writer = Writer::default();
            let mut next = Instant::now();
            loop {
                let left = next.saturating_duration_since(Instant::now());
                let new: &BTreeSet<Asked> = match changes.recv_timeout(left) {
                    Ok(windows) => {
                        known.retain(|id, _| windows.iter().any(|(other, ..)| other == id));
                        asked = windows;
                        &asked
                            .iter()
                            .filter(|(id, ..)| !known.contains_key(id))
                            .copied()
                            .collect()
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        next = Instant::now() + EVERY;
                        &asked
                    }
                    Err(RecvTimeoutError::Disconnected) => return,
                };
                for (id, window, process) in new {
                    let known = known.entry(*id).or_default();
                    let icon = known.look(HWND(*window as _), *process);
                    if known.icon.as_ref() != Some(&icon) {
                        debug!(id, sizes = icon.len(), "an icon");
                        out.send(ICON, writer.write(*id, &icon));
                        known.icon = Some(icon);
                    }
                }
            }
        };
        thread::Builder::new().name("icons".to_owned()).spawn(run)?;
        let asked = BTreeSet::new();
        Ok(Self { asked, windows })
    }

    /// The windows that are there now.
    pub fn follow(&mut self, windows: BTreeSet<Asked>) {
        if self.asked != windows {
            self.asked.clone_from(&windows);
            if self.windows.send(windows).is_err() {
                warn!("nobody looks for icons any more");
            }
        }
    }
}

impl Known {
    fn look(&mut self, window: HWND, process: u32) -> Icon {
        let all = handles(window).into_iter().map(|icon| (icon, source(icon)));
        // What Windows shows for apps without an icon is not theirs.
        let own = all.filter(|(_, source)| !source.as_ref().is_some_and(is_of_windows));
        let own: Vec<_> = own.collect();
        let draw = || own.iter().filter_map(|(icon, _)| picture(*icon)).collect();
        let source = own.first().and_then(|(_, source)| source.clone());
        let mut pictures: Vec<_> = if source.is_some() { Vec::new() } else { draw() };
        let of_program = || {
            open(process)
                .and_then(|it| program(&it))
                .map(|path| (path, 0))
        };
        let file = source.or_else(|| pictures.is_empty().then(of_program).flatten());
        if file.is_some()
            && file == self.file
            && let Some(icon) = &self.icon
        {
            return icon.clone();
        }
        self.file.clone_from(&file);
        if let Some(file) = &file {
            // Only the file has all sizes.
            pictures = extract(file);
            if pictures.is_empty() {
                pictures = draw();
            }
        }
        icon::fit(&pictures)
    }
}

/// The large and the small icon, with that of the window before that of its class.
fn handles(window: HWND) -> Vec<HICON> {
    let ask = |kind: u32| {
        let mut icon = 0;
        let how = SMTO_ABORTIFHUNG | SMTO_BLOCK;
        let (kind, none) = (WPARAM(kind as usize), LPARAM(0));
        let answer = Some(&raw mut icon);
        // SAFETY: the answer is written before this returns, or never.
        unsafe { SendMessageTimeoutW(window, WM_GETICON, kind, none, how, ANSWER, answer) };
        icon
    };
    // SAFETY: takes no pointers. If the window has gone, it gives nothing.
    let of_class = |which| unsafe { GetClassLongPtrW(window, which) };
    let of_window = [ask(ICON_BIG), ask(ICON_SMALL2)];
    let all = match of_window {
        [0, 0] => [of_class(GCLP_HICON), of_class(GCLP_HICONSM)],
        some => some,
    };
    let there = all.into_iter().filter(|icon| *icon != 0);
    there.map(|icon| HICON(icon as _)).collect()
}

/// The file that an icon was loaded from, and its number there. Nothing if the app has
/// made it, or if it has a name instead of a number.
fn source(icon: HICON) -> Option<(String, i32)> {
    let mut info = ICONINFOEXW {
        cbSize: size_of::<ICONINFOEXW>() as u32,
        ..ICONINFOEXW::default()
    };
    // SAFETY: the structure is as large as it says, and the bitmaps are deleted again.
    unsafe {
        GetIconInfoExW(icon, &mut info).ok().ok()?;
        let _ = DeleteObject(info.hbmMask.into());
        let _ = DeleteObject(info.hbmColor.into());
    }
    let length = info.szModName.iter().position(|it| *it == 0)?;
    let path = String::from_utf16_lossy(&info.szModName[..length]);
    // Icons in a file have numbers below 0 where the others count from the first one.
    let number = -i32::from(info.wResID);
    (length > 0 && number != 0).then_some((path, number))
}

fn is_of_windows((path, _): &(String, i32)) -> bool {
    let name = path.rsplit(['\\', '/']).next().unwrap_or_default();
    // Windows leaves out the ending, and Wine does not.
    ["user32", "user32.dll"]
        .iter()
        .any(|own| name.eq_ignore_ascii_case(own))
}

/// Loads each of the sizes that clients need.
fn extract((path, number): &(String, i32)) -> Vec<Picture> {
    let path = HSTRING::from(path.as_str());
    let load = |side: u16| {
        let mut icon = HICON::default();
        // SAFETY: the path lives long enough, and the icon is written here. It is ours, so
        // it is destroyed.
        unsafe {
            let into = Some(&raw mut icon);
            SHDefExtractIconW(&path, *number, 0, into, None, side.into())
                .ok()
                .ok()?;
            let picture = (!icon.is_invalid()).then(|| picture(icon)).flatten();
            let _ = DestroyIcon(icon);
            picture
        }
    };
    SIDES.into_iter().filter_map(load).collect()
}

fn picture(icon: HICON) -> Option<Picture> {
    let icon = drawn(icon)?;
    let row = icon.size.0 as usize * 4;
    let pixels: Vec<u8> = icon
        .pixels
        .chunks_exact(row)
        .rev()
        .flatten()
        .copied()
        .collect();
    Picture::new(icon.size, &pixels)
}

#[cfg(test)]
mod tests {
    use windows::core::w;

    use super::*;

    /// One of the pictures in Roamer's own icon.
    fn icon(number: usize) -> HICON {
        let all = include_bytes!("../../../dist/roamer.ico");
        let entry = &all[6 + number * 16..][..16];
        let at = |at: usize| u32::from_le_bytes(entry[at..at + 4].try_into().unwrap()) as usize;
        let picture = &all[at(12)..][..at(8)];
        // SAFETY: Windows only reads the bytes. The icon goes with the test.
        let icon =
            unsafe { CreateIconFromResourceEx(picture, true, 0x0003_0000, 0, 0, LR_DEFAULTCOLOR) };
        icon.unwrap()
    }

    #[test]
    fn the_icon_of_a_window_is_found_and_that_of_windows_is_not() {
        let (style, more) = (WS_OVERLAPPEDWINDOW, WINDOW_EX_STYLE(0));
        // SAFETY: the class is one of Windows' own, and the window goes with the test.
        let window = unsafe {
            let class = w!("STATIC");
            let of = Some(HWND_MESSAGE);
            CreateWindowExW(more, class, None, style, 0, 0, 9, 9, of, None, None, None)
        };
        let window = window.unwrap();
        let mut known = Known::default();
        let mut look = |large: HICON, small: HICON| {
            for (kind, icon) in [(ICON_BIG, large), (ICON_SMALL, small)] {
                let (kind, icon) = (WPARAM(kind as usize), LPARAM(icon.0 as isize));
                // SAFETY: both are there.
                unsafe { SendMessageW(window, WM_SETICON, Some(kind), Some(icon)) };
            }
            let icon = known.look(window, std::process::id());
            known.icon = Some(icon.clone());
            icon
        };
        // The tests have no icon of their own either.
        assert!(look(HICON::default(), HICON::default()).is_empty());
        let shown = look(icon(2), icon(0));
        let sides: Vec<_> = shown.iter().map(Picture::side).collect();
        assert_eq!(sides, [16, 32, 48]);
        for picture in shown.iter() {
            let side = usize::from(picture.side());
            let pixel = |x: usize, y: usize| &picture.pixels()[(y * side + x) * 4..][..4];
            // The corner is clear, and left of the letter it is nearly black.
            assert_eq!(pixel(0, 0)[3], 0, "{side}");
            assert_eq!(pixel(side / 5, side / 2), [23, 23, 23, 255], "{side}");
        }
        // SAFETY: it is Windows' own.
        let none = unsafe { LoadIconW(None, IDI_APPLICATION) }.unwrap();
        assert!(look(none, none).is_empty());
    }

    #[test]
    fn icons_of_windows_are_not_those_of_an_app() {
        let source = |path: &str| (path.to_owned(), -1);
        assert!(is_of_windows(&source(r"C:\Windows\System32\USER32.dll")));
        assert!(is_of_windows(&source("USER32")));
        assert!(is_of_windows(&source("user32.dll")));
        assert!(!is_of_windows(&source(r"C:\Apps\my-user32.dll")));
    }
}
