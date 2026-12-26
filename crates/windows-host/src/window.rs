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
                HGDIOBJ, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
                MonitorFromWindow, SelectObject,
            },
        },
        Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow},
        UI::{
            HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi},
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
/// The most that the viewer takes, and that it can ask for.
const LARGEST: i32 = 8192;
/// How wide the edge of a picture is that leads to the border of its window.
const EDGE: i32 = 4;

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
        let minimized = IsIconic(window).as_bool() || is_coming_back(&info);
        let bar = title_bar(window).filter(|_| has_caption && !minimized);
        // Many apps draw their title bar themselves. Then what is theirs begins above
        // the end of Windows' own.
        let framed = bar.is_some_and(|bar| info.rcClient.top >= bar.bottom);
        let inside = match bar {
            // The menu bar and the scroll bars belong to the window.
            Some(bar) if framed => {
                let more = padding(window, &info);
                RECT {
                    left: info.rcWindow.left + info.cxWindowBorders as i32 + more,
                    top: if client_draws_bars {
                        bar.bottom + more
                    } else {
                        bar.top
                    },
                    right: info.rcWindow.right - info.cxWindowBorders as i32 - more,
                    bottom: info.rcWindow.bottom - info.cyWindowBorders as i32 - more,
                }
            }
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

/// How much wider the borders are than Windows says. It leaves out this part for windows
/// whose size the user cannot change, such as dialogs, and the thin line around them.
fn padding(window: HWND, info: &WINDOWINFO) -> i32 {
    // SAFETY: takes no pointers.
    let (padding, line) = unsafe {
        let dpi = GetDpiForWindow(window);
        let get = |what| GetSystemMetricsForDpi(what, dpi);
        (get(SM_CXPADDEDBORDER), get(SM_CXBORDER))
    };
    let left = info.rcClient.left - info.rcWindow.left - info.cxWindowBorders as i32;
    match left - padding {
        ..0 => 0,
        more if more == line => padding + line,
        // This belongs to the app, such as a sunken edge.
        _ => padding,
    }
}

/// The smallest size that a window can get, with its borders. Nothing if it does not answer.
pub fn smallest(window: HWND) -> Option<(i32, i32)> {
    const AT_MOST: u32 = 100;
    // SAFETY: takes no pointers.
    let usual = |width, height| unsafe {
        let dpi = GetDpiForWindow(window);
        POINT {
            x: GetSystemMetricsForDpi(width, dpi),
            y: GetSystemMetricsForDpi(height, dpi),
        }
    };
    // As when Windows itself asks. The app only changes what it wants to have otherwise.
    let mut info = MINMAXINFO {
        ptMaxSize: usual(SM_CXMAXIMIZED, SM_CYMAXIMIZED),
        ptMinTrackSize: usual(SM_CXMINTRACK, SM_CYMINTRACK),
        ptMaxTrackSize: usual(SM_CXMAXTRACK, SM_CYMAXTRACK),
        ..MINMAXINFO::default()
    };
    // SAFETY: Windows copies the structure to the app and back.
    let done = unsafe {
        let into = LPARAM((&raw mut info) as isize);
        let how = SMTO_ABORTIFHUNG;
        SendMessageTimeoutW(
            window,
            WM_GETMINMAXINFO,
            WPARAM(0),
            into,
            how,
            AT_MOST,
            None,
        )
    };
    let POINT { x, y } = info.ptMinTrackSize;
    (done.0 != 0 && x > 0 && y > 0).then_some((x, y))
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

/// Windows keeps minimized windows far outside of all screens. When one comes back, it is
/// no longer minimized a moment before it leaves that place and has an inside again.
fn is_coming_back(info: &WINDOWINFO) -> bool {
    const AWAY: i32 = -32000;
    let (outside, inside) = (info.rcWindow, info.rcClient);
    let is_empty = inside.right <= inside.left || inside.bottom <= inside.top;
    (outside.left, outside.top) == (AWAY, AWAY) && is_empty
}

/// The screen that has the most of a window.
fn screen_around(window: HWND) -> Rectangle {
    // SAFETY: takes no pointers.
    let monitor = unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST) };
    about(monitor).rcMonitor.into()
}

/// What the taskbar leaves free on the screen that is nearest to a point.
pub fn room_around((x, y): (i32, i32)) -> Rectangle {
    // SAFETY: takes no pointers.
    let monitor = unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST) };
    about(monitor).rcWork.into()
}

fn about(monitor: HMONITOR) -> MONITORINFO {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..MONITORINFO::default()
    };
    // SAFETY: the structure is as large as it says.
    let _ = unsafe { GetMonitorInfoW(monitor, &mut info) };
    info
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

/// How far a maximized window has to go from this place to keep its size.
///
/// Windows 11 gives a maximized window its usual size again if it is about where it usually
/// is. It does not if the left or the upper edge is on the screen. The right edge there is
/// also enough, but only for a window that already has its size. No documentation says
/// this, it was measured.
fn way_to_keep_size(
    new: Rectangle,
    screen: Rectangle,
    is_good: impl Fn((i32, i32)) -> bool,
) -> (i32, i32) {
    if new.x > screen.x || new.y > screen.y {
        return (0, 0);
    }
    let down = (0, screen.y + 1 - new.y);
    let right = (screen.x + 1 - new.x, 0);
    let left = ((screen.x + screen.width - new.x - new.width).min(0), 0);
    let short = if down.1 <= right.0 {
        [down, right, left]
    } else {
        [right, down, left]
    };
    short
        .into_iter()
        .find(|way| is_good(*way))
        .unwrap_or(short[0])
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

    /// Gives the inside another place or size. A maximized window may have to go somewhere
    /// else, if possible to where this holds for the way from there. Returns that way.
    pub fn place(&self, inside: Rectangle, is_good: impl Fn((i32, i32)) -> bool) -> (i32, i32) {
        let (outside, old) = (self.outside, self.inside);
        let new = Rectangle {
            x: inside.x - (old.x - outside.x),
            y: inside.y - (old.y - outside.y),
            width: inside.width + outside.width - old.width,
            height: inside.height + outside.height - old.height,
        };
        let mut flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS;
        let all = screen();
        // Windows makes a maximized window as large as this screen without its taskbar, and
        // no window larger than all screens. But it is the screen of the client that counts.
        // Without this message, neither Windows nor the app looks at the size.
        let is_maximized = self.mode == Mode::Maximized;
        if is_maximized || new.width > all.width || new.height > all.height {
            flags |= SWP_NOSENDCHANGING;
        }
        let go = |(x, y): (i32, i32)| {
            let (x, y) = (new.x + x, new.y + y);
            // SAFETY: takes no pointers. If the window is gone, it fails.
            let _ = unsafe { SetWindowPos(self.window, None, x, y, new.width, new.height, flags) };
        };
        if !is_maximized {
            go((0, 0));
            return (0, 0);
        }
        let screen = screen_around(self.window);
        let way = way_to_keep_size(new, screen, is_good);
        if new.x + way.0 <= screen.x && new.y + way.1 <= screen.y {
            // Windows allows this only from a place where the window has its size already.
            go((screen.x + 1 - new.x, way.1));
        }
        go(way);
        way
    }

    /// Gives the inside another size. The client may say any number.
    pub fn set_size(&self, (width, height): (i32, i32)) {
        let inside = Rectangle {
            width: width.clamp(1, LARGEST),
            height: height.clamp(1, LARGEST),
            ..self.inside
        };
        self.place(inside, |_| true);
    }

    /// The smallest inside, if the whole window cannot get smaller than this.
    pub fn smallest_inside(&self, (width, height): (i32, i32)) -> (i32, i32) {
        let (outside, inside) = (self.outside, self.inside);
        let width = width - (outside.width - inside.width);
        let height = height - (outside.height - inside.height);
        (width.max(1), height.max(1))
    }

    /// Where the pointer goes for a place in the window. The user changes the size of a
    /// window at borders that Windows does not draw, so they are not in the picture. If the
    /// client's desktop has no borders for it either, the edges of the picture lead there.
    pub fn onto_borders(&self, (x, y): (i32, i32)) -> (i32, i32) {
        if self.framed || self.popup || self.fixed || self.mode != Mode::Normal {
            return (x, y);
        }
        let (outside, inside) = (self.outside, self.inside);
        let along = |at: i32, (start, length): (i32, i32), (first, all): (i32, i32)| {
            let (end, last) = (start + length - 1, first + all - 1);
            // The middle of the border.
            let (before, after) = ((start - first) / 2, (last - end) / 2);
            if at < start + EDGE && before > 0 {
                start - before
            } else if at > end - EDGE && after > 0 {
                end + after
            } else {
                at
            }
        };
        (
            along(x, (inside.x, inside.width), (outside.x, outside.width)),
            along(y, (inside.y, inside.height), (outside.y, outside.height)),
        )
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
            System::LibraryLoader::{GetModuleHandleW, GetProcAddress},
        },
        core::{s, w},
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

    /// Checks that the whole picture of a window has the color of its background, from the
    /// moment at which this pixel has it.
    ///
    /// The CI has got pictures of a new window without one right pixel, and of a larger one
    /// that were black where it had grown. The camera soon takes another one, so this does
    /// too. It stops before the 5 seconds after which Windows takes a window for hung that
    /// reads no messages.
    fn assert_whole_picture(found: &Found, (x, y): (usize, usize)) {
        let color = [0x20, 0x40, 0xC0, 255];
        let size = (found.inside.width, found.inside.height);
        let mut lens = Lens::default();
        let mut wrong = None;
        let start = Instant::now();
        let frame = loop {
            let frame = lens.take(&found.target()).expect("a picture");
            assert_eq!((frame.width as i32, frame.height as i32), size);
            let pixel = frame.pixels.as_chunks::<BYTES>().0[y * frame.width + x];
            if pixel == color {
                break frame;
            }
            wrong = Some(pixel);
            let waited = start.elapsed();
            let is_early = waited < Duration::from_secs(3);
            assert!(
                is_early,
                "after {waited:?}, {x}, {y} of {size:?} is still {pixel:?}"
            );
            thread::sleep(Duration::from_millis(5));
        };
        let waited = start.elapsed();
        println!(
            "a right picture of {size:?} came after {waited:?}, the last wrong one had {wrong:?}"
        );
        let pixels = frame.pixels.as_chunks::<BYTES>().0.iter().enumerate();
        let other = pixels.filter(|(_, pixel)| **pixel != color);
        let other = other.map(|(at, pixel)| (at % frame.width, at / frame.width, pixel));
        let other: Vec<_> = other.collect();
        let (count, first, last) = (other.len(), other.first(), other.last());
        assert_eq!(
            count, 0,
            "wrong parts of {size:?}, from {first:?} to {last:?}"
        );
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
        let middle = (size.0 as usize / 2, size.1 as usize / 2);
        assert_whole_picture(&found, middle);

        // Like this for about a millisecond while it comes back from being minimized.
        let how = SWP_NOZORDER | SWP_NOACTIVATE;
        // SAFETY: takes no pointers.
        unsafe { SetWindowPos(window, None, -32000, -32000, 160, 28, how) }.unwrap();
        let found = describe(window, true).expect("it is still a window of the app");
        assert!(found.minimized && found.framed);
        // SAFETY: takes no pointers.
        unsafe { DestroyWindow(window) }.unwrap();
    }

    /// Keeps a maximized window as large as this screen without the taskbar, as Chromium does.
    unsafe extern "system" fn stubborn(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        // SAFETY: with this message, Windows gives this structure. The rest goes back to
        // Windows as it came.
        unsafe {
            if message == WM_WINDOWPOSCHANGING && IsZoomed(window).as_bool() {
                (*(lparam.0 as *mut WINDOWPOS)).flags |= SWP_NOSIZE | SWP_NOMOVE;
            }
            DefWindowProcW(window, message, wparam, lparam)
        }
    }

    #[test]
    fn a_maximized_window_can_be_as_large_as_the_screen_of_the_client() {
        // SAFETY: the class and its procedure live as long as the program.
        let created = unsafe {
            let class = WNDCLASSW {
                lpfnWndProc: Some(stubborn),
                hbrBackground: CreateSolidBrush(COLORREF(0x20_40_C0)),
                lpszClassName: w!("RoamerStubborn"),
                ..WNDCLASSW::default()
            };
            assert_ne!(RegisterClassW(&class), 0);
            let (more, name) = (WINDOW_EX_STYLE(0), w!("RoamerStubborn"));
            let style = WS_OVERLAPPEDWINDOW | WS_VISIBLE;
            CreateWindowExW(
                more, name, None, style, 40, 50, 400, 300, None, None, None, None,
            )
        };
        let Ok(window) = created else {
            return println!("there is no screen here");
        };
        let look = || describe(window, true).unwrap();
        let free = look();
        let smallest = free.smallest_inside(smallest(window).expect("an answer"));
        assert!(
            smallest.0 > 1 && smallest.0 < free.inside.width,
            "{smallest:?}"
        );
        // SAFETY: takes no pointers.
        let _ = unsafe { ShowWindow(window, SW_MAXIMIZE) };
        let screen = screen();
        // Its pictures of windows that leave the screen are black.
        // SAFETY: the library is always there, and both names end with a zero.
        let is_wine = unsafe {
            let library = GetModuleHandleW(w!("ntdll.dll")).unwrap();
            GetProcAddress(library, s!("wine_get_version")).is_some()
        };
        for size in [(screen.width, screen.height), (screen.width + 500, 200)] {
            look().set_size(size);
            let now = look();
            assert_eq!((now.inside.width, now.inside.height), size);
            assert_eq!(now.mode, Mode::Maximized);
            if is_wine {
                continue;
            }
            // Also what is beyond the end of this screen has to be in the picture.
            // SAFETY: takes no pointers.
            let _ = unsafe { UpdateWindow(window) };
            assert_whole_picture(&now, (size.0 as usize - 1, size.1 as usize - 1));
        }
        // SAFETY: takes no pointers.
        let _ = unsafe { ShowWindow(window, SW_RESTORE) };
        assert_eq!(look().inside, free.inside);
        // SAFETY: takes no pointers.
        unsafe { DestroyWindow(window) }.unwrap();
    }

    #[test]
    fn a_maximized_window_leaves_the_place_where_it_would_lose_its_size() {
        let area = |x, y, width, height| Rectangle {
            x,
            y,
            width,
            height,
        };
        let screen = area(0, 0, 1920, 1080);
        let way = |x, y, is_good: &dyn Fn((i32, i32)) -> bool| {
            way_to_keep_size(area(x, y, 1936, 1096), screen, is_good)
        };
        assert_eq!(way(-8, -8, &|_| true), (0, 9));
        assert_eq!(way(-8, 1, &|_| true), (0, 0));
        assert_eq!(way(1, -200, &|_| true), (0, 0));
        // The pointer is at the lower end of the window, and then also at the right one.
        assert_eq!(way(-8, -57, &|(_, y)| y <= 0), (9, 0));
        assert_eq!(way(-8, -57, &|(x, y)| x <= 0 && y <= 0), (-8, 0));
        assert_eq!(way(-8, -57, &|_| false), (9, 0));
    }

    #[test]
    fn the_edges_of_a_picture_lead_to_the_borders() {
        let area = |x, y, width, height| Rectangle {
            x,
            y,
            width,
            height,
        };
        let mut found = Found {
            window: HWND::default(),
            process: 0,
            owner: None,
            popup: false,
            framed: false,
            title: String::new(),
            mode: Mode::Normal,
            minimized: false,
            fixed: false,
            // As Edge has it. There is no border at the top.
            outside: area(100, 100, 416, 308),
            inside: area(108, 100, 400, 300),
        };
        for (from, to) in [
            ((108, 200), (104, 200)),
            ((112, 200), (112, 200)),
            ((507, 399), (511, 403)),
            ((503, 395), (503, 395)),
            ((300, 100), (300, 100)),
        ] {
            assert_eq!(found.onto_borders(from), to, "{from:?}");
        }
        found.mode = Mode::Maximized;
        assert_eq!(found.onto_borders((108, 200)), (108, 200));
        (found.mode, found.framed) = (Mode::Normal, true);
        assert_eq!(found.onto_borders((108, 200)), (108, 200));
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
