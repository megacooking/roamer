//! Finds windows, takes pictures of them and changes them.

#![expect(unsafe_code, reason = "Windows has a C interface")]

use std::{ffi::c_void, ptr::null_mut, slice};

use roamer_protocol::stream::Mode;
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, POINT, RECT, WPARAM},
        Graphics::{
            Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
            Gdi::{
                BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection,
                DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, GetMonitorInfoW, HBITMAP, HDC,
                HGDIOBJ, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow, SelectObject,
            },
        },
        Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow},
        UI::{
            Input::KeyboardAndMouse::{INPUT, INPUT_MOUSE, SendInput},
            WindowsAndMessaging::*,
        },
    },
    core::BOOL,
};

use crate::{
    apps::Apps,
    pictures::{BYTES, Frame},
};

/// Also takes what an app draws with the GPU. It is not in the metadata of Windows' API.
const WITH_GPU: PRINT_WINDOW_FLAGS = PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT);
/// The most that the viewer takes.
const LARGEST: i32 = 8192;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rectangle {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl From<RECT> for Rectangle {
    fn from(it: RECT) -> Self {
        Self {
            x: it.left,
            y: it.top,
            width: it.right - it.left,
            height: it.bottom - it.top,
        }
    }
}

/// A window as Windows describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub window: HWND,
    pub process: u32,
    pub owner: Option<HWND>,
    /// A menu or a tooltip.
    pub popup: bool,
    /// It has the title bar of Windows, which the client's desktop draws instead.
    pub framed: bool,
    pub title: String,
    pub mode: Mode,
    pub minimized: bool,
    /// The user cannot change its size.
    pub fixed: bool,
    /// The whole window, and what the client sees of it.
    pub outside: Rectangle,
    pub inside: Rectangle,
}

/// The windows of the apps, with the front ones first. If the client's desktop draws no
/// title bars, those of Windows belong to the inside.
pub fn find(apps: &mut Apps, client_draws_bars: bool) -> Vec<Found> {
    let all = all();
    let found = all.into_iter().filter(|window| apps.have(*window));
    let found = found.filter_map(|window| describe(window, client_draws_bars));
    found.collect()
}

fn all() -> Vec<HWND> {
    unsafe extern "system" fn add(window: HWND, list: LPARAM) -> BOOL {
        // SAFETY: it is the list below, and nobody else uses it meanwhile.
        unsafe { (*(list.0 as *mut Vec<HWND>)).push(window) };
        true.into()
    }
    let mut list = Vec::new();
    // SAFETY: the list lives until the call returns.
    let _ = unsafe { EnumWindows(Some(add), LPARAM((&raw mut list) as isize)) };
    list
}

fn text(read: impl FnOnce(&mut [u16]) -> i32) -> String {
    let mut text = [0; 512];
    let length = read(&mut text);
    String::from_utf16_lossy(&text[..usize::try_from(length).unwrap_or_default()])
}

/// Nothing for what nobody can see.
fn describe(window: HWND, client_draws_bars: bool) -> Option<Found> {
    // SAFETY: a window can go at any time, and then these fail. The structures are as
    // large as they say.
    unsafe {
        if !IsWindowVisible(window).as_bool() || is_cloaked(window) {
            return None;
        }
        let mut info = WINDOWINFO {
            cbSize: size_of::<WINDOWINFO>() as u32,
            ..WINDOWINFO::default()
        };
        GetWindowInfo(window, &mut info).ok()?;
        let outside = Rectangle::from(info.rcWindow);
        let class = text(|text| GetClassNameW(window, text));
        let has = |wanted: WINDOW_EX_STYLE| info.dwExStyle.contains(wanted);
        // The shadow of a menu, or something else that is only drawn over others.
        if class == "SysShadow" || has(WS_EX_TRANSPARENT | WS_EX_LAYERED) {
            return None;
        }
        let owner = GetWindow(window, GW_OWNER).ok();
        let has_caption = info.dwStyle.contains(WS_CAPTION);
        let popup = !has_caption
            && (class == "#32768"
                || class == "tooltips_class32"
                || has(WS_EX_NOACTIVATE)
                || has(WS_EX_TOOLWINDOW));
        let minimized = IsIconic(window).as_bool();
        let bar = title_bar(window).filter(|_| has_caption && !minimized);
        // Many apps draw their title bar themselves. Then what is theirs begins above
        // the end of Windows' own.
        let framed = bar.is_some_and(|bar| info.rcClient.top >= bar.bottom);
        let inside = match bar {
            // The menu bar and the scroll bars belong to the window.
            Some(bar) if framed => RECT {
                left: info.rcWindow.left + info.cxWindowBorders as i32,
                top: if client_draws_bars {
                    bar.bottom
                } else {
                    bar.top
                },
                right: info.rcWindow.right - info.cxWindowBorders as i32,
                bottom: info.rcWindow.bottom - info.cyWindowBorders as i32,
            },
            _ if popup => info.rcWindow,
            _ => info.rcClient,
        };
        let inside = Rectangle::from(inside);
        let is_drawn = |length: i32| length > 1 && length <= LARGEST;
        if !minimized && !(is_drawn(inside.width) && is_drawn(inside.height)) {
            return None;
        }
        let mut process = 0;
        GetWindowThreadProcessId(window, Some(&mut process));
        Some(Found {
            window,
            process,
            owner,
            popup,
            framed: client_draws_bars && (framed || minimized && has_caption),
            title: text(|text| GetWindowTextW(window, text)),
            mode: if IsZoomed(window).as_bool() {
                Mode::Maximized
            } else if !popup && bar.is_none() && outside == screen_around(window) {
                Mode::Fullscreen
            } else {
                Mode::Normal
            },
            minimized,
            fixed: !info.dwStyle.contains(WS_THICKFRAME),
            outside,
            inside,
        })
    }
}

/// Windows hides windows of other desktops and of sleeping apps like that.
fn is_cloaked(window: HWND) -> bool {
    let mut cloaked = 0_u32;
    // SAFETY: the number is written here, and has the size that it says.
    let asked = unsafe {
        let into = (&raw mut cloaked).cast::<c_void>();
        DwmGetWindowAttribute(window, DWMWA_CLOAKED, into, size_of::<u32>() as u32)
    };
    asked.is_ok() && cloaked != 0
}

/// The screen that has the most of a window.
fn screen_around(window: HWND) -> Rectangle {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..MONITORINFO::default()
    };
    // SAFETY: the structure is as large as it says.
    unsafe {
        let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST);
        let _ = GetMonitorInfoW(monitor, &mut info);
    }
    info.rcMonitor.into()
}

fn title_bar(window: HWND) -> Option<RECT> {
    let mut bar = TITLEBARINFO {
        cbSize: size_of::<TITLEBARINFO>() as u32,
        ..TITLEBARINFO::default()
    };
    // SAFETY: the structure is as large as it says.
    unsafe { GetTitleBarInfo(window, &mut bar) }.ok()?;
    (bar.rcTitleBar.bottom > bar.rcTitleBar.top).then_some(bar.rcTitleBar)
}

// ---- Pictures ----

/// Where windows are drawn, as large as the last one.
#[derive(Default)]
pub struct Lens(Option<Canvas>);

struct Canvas {
    size: (i32, i32),
    context: HDC,
    bitmap: HBITMAP,
    before: HGDIOBJ,
    pixels: *const u8,
}

impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: all of it was made in `new`, and nothing uses it any more.
        unsafe {
            SelectObject(self.context, self.before);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.context);
        }
    }
}

impl Canvas {
    fn new(size: (i32, i32)) -> Option<Self> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size.0,
                // From the top to the bottom.
                biHeight: -size.1,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..BITMAPINFOHEADER::default()
            },
            ..BITMAPINFO::default()
        };
        let mut pixels = null_mut();
        // SAFETY: the bitmap keeps its pixels until it is deleted.
        unsafe {
            let bitmap =
                CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut pixels, None, 0).ok()?;
            let context = CreateCompatibleDC(None);
            let before = SelectObject(context, bitmap.into());
            Some(Self {
                size,
                context,
                bitmap,
                before,
                pixels: pixels.cast(),
            })
        }
    }
}

impl Lens {
    /// Takes a picture of the inside. Nothing if the window is gone or does not answer.
    pub fn take(&mut self, found: &Target) -> Option<Frame> {
        let (outside, inside) = (found.outside, found.inside);
        let size = (outside.width, outside.height);
        if self.0.as_ref().is_none_or(|canvas| canvas.size != size) {
            self.0 = Canvas::new(size);
        }
        let canvas = self.0.as_ref()?;
        let window = HWND(found.window as _);
        // SAFETY: the canvas is as large as the window was a moment ago, and Windows
        // cuts off what does not fit.
        let all = unsafe {
            if IsHungAppWindow(window).as_bool()
                || !PrintWindow(window, canvas.context, WITH_GPU).as_bool()
            {
                return None;
            }
            let _ = GdiFlush();
            slice::from_raw_parts(canvas.pixels, size.0 as usize * size.1 as usize * BYTES)
        };
        let (left, top) = (inside.x - outside.x, inside.y - outside.y);
        let (width, height) = (inside.width as usize, inside.height as usize);
        if left < 0 || top < 0 || left + inside.width > size.0 || top + inside.height > size.1 {
            return None;
        }
        let mut pixels = Vec::with_capacity(width * height * BYTES);
        for row in all.chunks_exact(size.0 as usize * BYTES).skip(top as usize) {
            let start = left as usize * BYTES;
            pixels.extend(&row[start..start + width * BYTES]);
            if pixels.len() == pixels.capacity() {
                break;
            }
        }
        for pixel in pixels.as_chunks_mut::<BYTES>().0 {
            // Windows leaves anything there.
            pixel[3] = 255;
        }
        Some(Frame {
            width,
            height,
            pixels,
        })
    }
}

/// What [`Lens`] has to know. It can go to another thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Target {
    pub window: isize,
    pub outside: Rectangle,
    pub inside: Rectangle,
}

impl Found {
    pub fn target(&self) -> Target {
        Target {
            window: self.window.0 as isize,
            outside: self.outside,
            inside: self.inside,
        }
    }

    // ---- Changes ----

    /// Gives the inside another place or size.
    pub fn place(&self, inside: Rectangle) {
        let (outside, old) = (self.outside, self.inside);
        let flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS;
        // SAFETY: takes no pointers. If the window is gone, it fails.
        let _ = unsafe {
            SetWindowPos(
                self.window,
                None,
                inside.x - (old.x - outside.x),
                inside.y - (old.y - outside.y),
                inside.width + outside.width - old.width,
                inside.height + outside.height - old.height,
                flags,
            )
        };
    }

    pub fn set_mode(&self, mode: Mode) {
        let how = match mode {
            Mode::Maximized => SW_MAXIMIZE,
            Mode::Normal | Mode::Fullscreen => SW_RESTORE,
        };
        // SAFETY: takes no pointers.
        let _ = unsafe { ShowWindowAsync(self.window, how) };
    }

    pub fn set_minimized(&self, minimized: bool) {
        let how = if minimized { SW_MINIMIZE } else { SW_RESTORE };
        // SAFETY: takes no pointers.
        let _ = unsafe { ShowWindowAsync(self.window, how) };
    }

    /// The app decides what happens.
    pub fn close(&self) {
        // SAFETY: takes no pointers.
        let _ = unsafe { PostMessageW(Some(self.window), WM_CLOSE, WPARAM(0), LPARAM(0)) };
    }

    /// What the app has at a place of the screen: one of Windows' `HT` numbers.
    pub fn part_at(&self, (x, y): (i32, i32)) -> u32 {
        // Newer apps have their title bar in a window of its own inside of this one.
        // SAFETY: takes no pointers. A window can go at any time, and then these fail.
        let mut window = unsafe { WindowFromPoint(POINT { x, y }) };
        while window != self.window {
            // SAFETY: as above.
            let (style, above) = unsafe {
                let style = GetWindowLongPtrW(window, GWL_STYLE) as u32;
                (WINDOW_STYLE(style), GetAncestor(window, GA_PARENT))
            };
            if above.is_invalid() || above == unsafe { GetDesktopWindow() } {
                break;
            }
            match part_of(window, (x, y)) {
                HTTRANSPARENT => window = above,
                // This one moves inside of the app, as a document does.
                _ if style.contains(WS_CAPTION) || style.contains(WS_THICKFRAME) => {
                    return HTCLIENT;
                }
                part => return part as u32,
            }
        }
        part_of(self.window, (x, y)) as u32
    }
}

fn part_of(window: HWND, (x, y): (i32, i32)) -> i32 {
    const AT_MOST: u32 = 200;
    let place = LPARAM(((y as u16 as isize) << 16) | x as u16 as isize);
    let mut part = 0;
    // SAFETY: the number is written here.
    unsafe {
        let how = SMTO_ABORTIFHUNG;
        let nothing = WPARAM(0);
        let into = Some(&raw mut part);
        SendMessageTimeoutW(window, WM_NCHITTEST, nothing, place, how, AT_MOST, into);
    }
    part as i32
}

/// Whether an app has not answered for some seconds.
pub fn is_hung(window: isize) -> bool {
    // SAFETY: takes no pointers.
    unsafe { IsHungAppWindow(HWND(window as _)) }.as_bool()
}

/// Whether a window of this process is a part of the desktop itself. The program that shows
/// folders also has the taskbar and the desktop, and from there everything can be started.
/// So only its folders count as an app, with their dialogs and menus.
pub fn is_of_desktop(window: HWND, process: u32) -> bool {
    let mut desktop = 0;
    // SAFETY: the number is written here. Without a desktop, it stays 0.
    unsafe { GetWindowThreadProcessId(GetShellWindow(), Some(&mut desktop)) };
    if process != desktop {
        return false;
    }
    let is_folder = |window: HWND| {
        // SAFETY: a window can go at any time, and then these fail.
        let above = |window: &HWND| unsafe { GetWindow(*window, GW_OWNER) }.ok();
        std::iter::successors(Some(window), above)
            .any(|window| text(|text| unsafe { GetClassNameW(window, text) }) == "CabinetWClass")
    };
    !is_folder(window) && !owner_of_menu(window).is_some_and(is_folder)
}

/// The window that belongs to nobody, and has the one at this place in it.
pub fn at((x, y): (i32, i32)) -> HWND {
    // SAFETY: takes no pointers.
    unsafe { GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT) }
}

/// The window that gets the keys.
pub fn front() -> Option<HWND> {
    // SAFETY: takes no pointers.
    Some(unsafe { GetForegroundWindow() }).filter(|window| !window.is_invalid())
}

/// Puts a window before all others, and gives it the keys.
pub fn bring_to_front(window: HWND) {
    // Windows lets only the program do this that had the last input.
    let nothing = INPUT {
        r#type: INPUT_MOUSE,
        ..INPUT::default()
    };
    // SAFETY: the structure is as large as it says.
    unsafe {
        SendInput(&[nothing], size_of::<INPUT>() as i32);
        let _ = SetForegroundWindow(window);
    }
}

/// Whether a window is another one, or a dialog or a menu of it.
pub fn belongs_to(window: HWND, other: HWND) -> bool {
    // SAFETY: takes no pointers.
    let above = |window: &HWND| unsafe { GetWindow(*window, GW_OWNER) }.ok();
    std::iter::successors(Some(window), above).any(|window| window == other)
}

/// The window that a menu hangs on, if it does not say so itself.
pub fn owner_of_menu(menu: HWND) -> Option<HWND> {
    let mut info = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..GUITHREADINFO::default()
    };
    // SAFETY: the structure is as large as it says.
    unsafe {
        let thread = GetWindowThreadProcessId(menu, None);
        GetGUIThreadInfo(thread, &mut info).ok()?;
        let owner = [info.hwndMenuOwner, info.hwndActive];
        let owner = owner.into_iter().find(|owner| !owner.is_invalid())?;
        Some(GetAncestor(owner, GA_ROOT))
    }
}

/// All screens together.
pub fn screen() -> Rectangle {
    // SAFETY: takes no pointers.
    let get = |what| unsafe { GetSystemMetrics(what) };
    Rectangle {
        x: get(SM_XVIRTUALSCREEN),
        y: get(SM_YVIRTUALSCREEN),
        width: get(SM_CXVIRTUALSCREEN),
        height: get(SM_CYVIRTUALSCREEN),
    }
}

#[cfg(test)]
mod tests {
    use std::{
        thread,
        time::{Duration, Instant},
    };

    use windows::{
        Win32::{
            Foundation::{COLORREF, LRESULT},
            Graphics::Gdi::{CreateSolidBrush, UpdateWindow},
        },
        core::w,
    };

    use super::*;

    unsafe extern "system" fn procedure(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        // SAFETY: it goes back to Windows as it came.
        unsafe { DefWindowProcW(window, message, wparam, lparam) }
    }

    #[test]
    fn the_desktop_belongs_to_no_app() {
        // SAFETY: takes no pointers.
        let shell = unsafe { GetShellWindow() };
        let mut process = 0;
        // SAFETY: the number is written here.
        if unsafe { GetWindowThreadProcessId(shell, Some(&mut process)) } == 0 {
            return println!("there is no desktop here");
        }
        assert!(is_of_desktop(shell, process));
        assert!(!is_of_desktop(shell, std::process::id()));
    }

    /// Also shows whether Windows gives other programs what it gives this one, because
    /// the test does not draw anything itself.
    #[test]
    fn a_picture_has_the_inside_of_a_window() {
        // SAFETY: the class and its procedure live as long as the program.
        let created = unsafe {
            let class = WNDCLASSW {
                lpfnWndProc: Some(procedure),
                hbrBackground: CreateSolidBrush(COLORREF(0x20_40_C0)),
                lpszClassName: w!("RoamerTest"),
                ..WNDCLASSW::default()
            };
            assert_ne!(RegisterClassW(&class), 0);
            let (style, more) = (WS_OVERLAPPEDWINDOW | WS_VISIBLE, WS_EX_TOPMOST);
            let (name, title) = (w!("RoamerTest"), w!("Some title"));
            CreateWindowExW(
                more, name, title, style, 40, 50, 400, 300, None, None, None, None,
            )
        };
        // dev/windows/build.sh has none. The CI makes sure that it does not end here.
        let Ok(window) = created else {
            return println!("there is no screen here");
        };
        // SAFETY: takes no pointers.
        let _ = unsafe { UpdateWindow(window) };
        let found = describe(window, true).unwrap();
        assert_eq!((found.title.as_str(), found.framed), ("Some title", true));
        assert!(!found.popup && !found.fixed && found.mode == Mode::Normal);
        let mut client = RECT::default();
        // SAFETY: the structure is written here.
        unsafe { GetClientRect(window, &mut client) }.unwrap();
        let size = (found.inside.width, found.inside.height);
        assert_eq!(size, (client.right, client.bottom));
        let color = [0x20, 0x40, 0xC0, 255];
        let mut lens = Lens::default();
        let mut wrong = None;
        let start = Instant::now();
        // The CI has got pictures of this new window without one right pixel. The camera
        // soon takes another one, so this does too. It stops before the 5 seconds after
        // which Windows takes a window for hung that reads no messages.
        let frame = loop {
            let frame = lens.take(&found.target()).expect("a picture");
            assert_eq!((frame.width as i32, frame.height as i32), size);
            let middle = frame.height / 2 * frame.width + frame.width / 2;
            let middle = frame.pixels.as_chunks::<BYTES>().0[middle];
            if middle == color {
                break frame;
            }
            wrong = Some(middle);
            let waited = start.elapsed();
            let is_early = waited < Duration::from_secs(3);
            assert!(is_early, "after {waited:?}, the middle is still {middle:?}");
            thread::sleep(Duration::from_millis(5));
        };
        let waited = start.elapsed();
        println!("a right picture came after {waited:?}, the last wrong one had {wrong:?}");
        let pixels = frame.pixels.as_chunks::<BYTES>().0.iter().enumerate();
        let other = pixels.filter(|(_, pixel)| **pixel != color);
        let other = other.map(|(at, pixel)| (at % frame.width, at / frame.width, pixel));
        let other: Vec<_> = other.collect();
        let (count, first, last) = (other.len(), other.first(), other.last());
        assert_eq!(count, 0, "wrong edges, from {first:?} to {last:?}");
    }

    unsafe extern "system" fn bar(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match message {
            WM_NCHITTEST => LRESULT(HTCAPTION as isize),
            // SAFETY: it goes back to Windows as it came.
            _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
        }
    }

    #[test]
    fn a_title_bar_can_be_a_window_inside_of_the_app() {
        let create = |name, procedure, (style, more), (x, y), above| {
            // SAFETY: the class and its procedure live as long as the program.
            unsafe {
                let class = WNDCLASSW {
                    lpfnWndProc: procedure,
                    lpszClassName: name,
                    ..WNDCLASSW::default()
                };
                RegisterClassW(&class);
                CreateWindowExW(
                    more, name, None, style, x, y, 300, 100, above, None, None, None,
                )
            }
        };
        let (child, plain) = (WS_CHILD | WS_VISIBLE, WINDOW_EX_STYLE(0));
        let style = (WS_POPUP | WS_VISIBLE, WS_EX_TOPMOST);
        let window = create(w!("RoamerApp"), Some(procedure), style, (500, 50), None);
        let Ok(window) = window else {
            return println!("there is no screen here");
        };
        let inside = |style| {
            let at = (0, 0);
            create(w!("RoamerBar"), Some(bar), (style, plain), at, Some(window)).unwrap()
        };
        let found = describe(window, true).unwrap();
        let place = (550, 80);
        assert_eq!(found.part_at(place), HTCLIENT);
        let in_app = inside(child);
        assert_eq!(found.part_at(place), HTCAPTION);
        // SAFETY: takes no pointers.
        unsafe { DestroyWindow(in_app) }.unwrap();
        // A document has a title bar, but not that of the app.
        inside(child | WS_CAPTION);
        assert_eq!(found.part_at(place), HTCLIENT);
    }
}
