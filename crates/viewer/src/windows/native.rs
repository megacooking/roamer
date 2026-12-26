//! The calls into Windows for windows, the pointer and the keyboard.
//!
//! Windows calls back into [`procedure`] at any time, also from the middle of another
//! call. So that only tells [`super::happened`], which does the work once nothing else
//! is going on.

#![expect(unsafe_code, reason = "Windows has a C interface")]

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    io,
    ptr::null_mut,
    sync::{
        OnceLock,
        mpsc::{self, Sender},
    },
    thread,
    time::Duration,
};

use roamer_protocol::{
    icon::{self, Icon, Picture},
    keys, rate,
    stream::{Area, Edge, Mode, Screen},
};
use roamer_windows_desktop::screen::{self, Refresh};
use windows::{
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM},
        Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmFlush, DwmGetWindowAttribute},
        Graphics::Gdi::{
            AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
            COLOR_WINDOW, ClientToScreen, CreateBitmap, CreateCompatibleDC, CreateDIBSection,
            DIB_RGB_COLORS, DeleteDC, DeleteObject, EnumDisplayMonitors, FillRect, GetDC,
            GetMonitorInfoW, GetSysColorBrush, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST,
            MONITORINFO, MonitorFromRect, MonitorFromWindow, ReleaseDC, ScreenToClient,
            SelectObject, SetDIBitsToDevice, ValidateRect,
        },
        System::LibraryLoader::{GetModuleHandleW, GetProcAddress},
        UI::{
            HiDpi::{
                DPI_AWARENESS_CONTEXT_SYSTEM_AWARE, GetDpiForSystem,
                LogicalToPhysicalPointForPerMonitorDPI, SetThreadDpiAwarenessContext,
            },
            Input::{
                GetRawInputData, HRAWINPUT,
                KeyboardAndMouse::{
                    GetKeyState, GetKeyboardLayoutNameW, MAPVK_VK_TO_VSC_EX, MapVirtualKeyW,
                    ReleaseCapture, SetCapture, VK_CAPITAL, VK_F4, VK_MENU, VK_NUMLOCK, VK_SPACE,
                },
                MOUSE_MOVE_ABSOLUTE, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RID_INPUT,
                RIDEV_REMOVE, RIM_TYPEMOUSE, RegisterRawInputDevices,
            },
            Shell::SetCurrentProcessExplicitAppUserModelID,
            WindowsAndMessaging::*,
        },
    },
    core::{BOOL, HSTRING, PCWSTR, s, w},
};

use super::{Event, State};
use crate::contents::BYTES;

const LEFT: u32 = 0x110;
const RIGHT: u32 = 0x111;
const MIDDLE: u32 = 0x112;
const SIDE: u32 = 0x113;
const EXTRA: u32 = 0x114;

/// The icon of Roamer, for apps that have none.
const OWN: &[u8] = include_bytes!("../../../../dist/roamer.ico");
const CLASS: PCWSTR = w!("RoamerWindow");
/// There is something from the host.
const WAKE: u32 = WM_APP;
const REFRESHED: u32 = WM_APP + 1;
/// The edge of a window without a title bar where it can be resized.
const GRIP: i32 = 5;
const AGAIN: usize = 1;

/// What Windows wants to know at once.
#[derive(Clone, Copy, Default)]
struct About {
    id: u32,
    popup: bool,
    framed: bool,
    min: (i32, i32),
    max: (i32, i32),
}

/// The pointer in the windows.
pub enum Pointer {
    /// The arrow of the desktop.
    Default,
    Hidden,
    Drawn(Image),
}

thread_local! {
    static ABOUT: RefCell<HashMap<isize, About>> = RefCell::default();
    static POINTER: RefCell<Pointer> = const { RefCell::new(Pointer::Default) };
    /// The host moves the windows, also by their title bars.
    pub static PLACED_BY_HOST: Cell<bool> = const { Cell::new(false) };
    /// The last place of a mouse that says only where it is, as in virtual machines.
    static ABSOLUTE: Cell<Option<(i32, i32)>> = const { Cell::new(None) };
}

fn about(window: HWND) -> Option<About> {
    ABOUT.with_borrow(|all| all.get(&(window.0 as isize)).copied())
}

fn last_error() -> io::Error {
    io::Error::last_os_error()
}

/// The size of a rectangle.
fn size_of_rect(it: &RECT) -> (i32, i32) {
    (it.right - it.left, it.bottom - it.top)
}

// ---- The program ----

/// The window that nobody sees. It gets what belongs to none of the others.
#[derive(Clone, Copy)]
pub struct Helper(pub HWND);

// SAFETY: it is used from other threads only to send it a message, which is allowed.
unsafe impl Send for Helper {}

impl Helper {
    pub fn new() -> io::Result<Self> {
        // SAFETY: the class and its procedure live as long as the program.
        unsafe {
            let class = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(procedure),
                hInstance: GetModuleHandleW(None)?.into(),
                hIcon: own_icon(large_side()),
                hIconSm: own_icon(large_side() / 2),
                lpszClassName: CLASS,
                ..WNDCLASSEXW::default()
            };
            if RegisterClassExW(&class) == 0 {
                return Err(last_error());
            }
            let none = WINDOW_STYLE(0);
            let of = Some(HWND_MESSAGE);
            let window = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                CLASS,
                None,
                none,
                0,
                0,
                0,
                0,
                of,
                None,
                None,
                None,
            )?;
            Ok(Self(window))
        }
    }

    /// Can be called from every thread.
    pub fn wake(self) {
        // SAFETY: takes no pointers. If the window is gone, nobody has to wake up.
        let _ = unsafe { PostMessageW(Some(self.0), WAKE, WPARAM(0), LPARAM(0)) };
    }

    fn refreshed(self, number: usize) {
        // SAFETY: as above.
        let _ = unsafe { PostMessageW(Some(self.0), REFRESHED, WPARAM(number), LPARAM(0)) };
    }

    /// Sends [`Event::Again`] after this time.
    pub fn wake_after(self, time: Duration) {
        let time = u32::try_from(time.as_millis()).unwrap_or(u32::MAX).max(1);
        // SAFETY: takes no pointers. Without a timer, the next event does the work.
        unsafe { SetTimer(Some(self.0), AGAIN, time, None) };
    }
}

/// Says when the screen has shown what was drawn.
pub struct Refreshes {
    ask: Sender<usize>,
    last: Cell<usize>,
}

impl Refreshes {
    pub fn new(helper: Helper) -> io::Result<Self> {
        let (ask, asked) = mpsc::channel();
        let wait = move || {
            while let Ok(first) = asked.recv() {
                let number = asked.try_iter().last().unwrap_or(first);
                // It fails if nothing is put together there. Then nothing has to wait.
                // SAFETY: it takes nothing.
                let _ = unsafe { DwmFlush() };
                helper.refreshed(number);
            }
        };
        let thread = thread::Builder::new().name("refreshes".into());
        thread.spawn(wait)?;
        Ok(Self {
            ask,
            last: Cell::new(0),
        })
    }

    /// Something was drawn. Returns the number that [`Event::Refreshed`] will have, or more.
    pub fn ask(&self) -> usize {
        let number = self.last.get() + 1;
        self.last.set(number);
        let _ = self.ask.send(number);
        number
    }
}

/// Handles events until somebody calls [`stop`].
pub fn run() -> io::Result<()> {
    let mut message = MSG::default();
    loop {
        // SAFETY: the message is written here.
        match unsafe { GetMessageW(&mut message, None, 0, 0) }.0 {
            0 => return Ok(()),
            -1 => return Err(last_error()),
            // Nothing here takes text, so there is nothing to translate.
            // SAFETY: Windows has just given it to us.
            _ => unsafe { DispatchMessageW(&message) },
        };
    }
}

pub fn stop() {
    // SAFETY: takes no pointers.
    unsafe { PostQuitMessage(0) };
}

/// Windows puts the windows of one name together in the taskbar. It allows no spaces, and
/// not more than 128 characters.
pub fn name_program(app: &str) {
    let name = format!("Roamer.{app}").replace(' ', "-");
    let name = HSTRING::from(name.chars().take(128).collect::<String>());
    // SAFETY: the text lives long enough. Without a name, all are put together.
    let _ = unsafe { SetCurrentProcessExplicitAppUserModelID(&name) };
}

/// The size of the main screen.
pub fn screen() -> (i32, i32) {
    // SAFETY: takes no pointers.
    unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) }
}

/// Where the first of all monitors begins. For the host this is 0.
pub fn origin() -> (i32, i32) {
    // SAFETY: takes no pointers.
    unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
        )
    }
}

fn monitors() -> Vec<HMONITOR> {
    unsafe extern "system" fn add(which: HMONITOR, _: HDC, _: *mut RECT, all: LPARAM) -> BOOL {
        // SAFETY: it is the list below, which nobody else uses meanwhile.
        unsafe { &mut *(all.0 as *mut Vec<HMONITOR>) }.push(which);
        true.into()
    }
    let mut all: Vec<HMONITOR> = Vec::new();
    let list = LPARAM(&raw mut all as isize);
    // SAFETY: `add` gets the list only during this call.
    let _ = unsafe { EnumDisplayMonitors(None, None, Some(add), list) };
    all
}

/// How often the fastest monitor shows a new picture, in thousandths of a Hz.
pub fn fastest() -> u32 {
    let all = monitors().into_iter().map(screen::of_monitor);
    all.max().unwrap_or(rate::USUAL)
}

/// All monitors, the main one first.
pub fn screens() -> Vec<Screen> {
    let (left, top) = origin();
    let area = |it: RECT| {
        let (width, height) = size_of_rect(&it);
        [it.left - left, it.top - top, width, height]
    };
    let mut all: Vec<_> = monitors().into_iter().map(monitor).collect();
    all.sort_by_key(|it| it.dwFlags & MONITORINFOF_PRIMARY == 0);
    let screen = |it: MONITORINFO| Screen {
        area: area(it.rcMonitor),
        room: area(it.rcWork),
    };
    all.into_iter().map(screen).collect()
}

/// Where the pointer is.
pub fn pointer() -> (i32, i32) {
    let mut at = POINT::default();
    // SAFETY: the point is written here.
    let _ = unsafe { GetCursorPos(&mut at) };
    (at.x, at.y)
}

/// Where the pointer was at the last message.
pub fn pointer_then() -> (i32, i32) {
    // SAFETY: takes no pointers.
    let at = unsafe { GetMessagePos() } as isize;
    (low(at), high(at))
}

// ---- Windows ----

/// What a window is made of.
pub struct Spec<'a> {
    pub id: u32,
    pub title: &'a str,
    pub popup: bool,
    pub framed: bool,
    pub min: (i32, i32),
    pub max: (i32, i32),
    pub owner: Option<&'a Window>,
    /// Where it is on the screen. Windows chooses if there is nothing.
    pub place: Option<(i32, i32)>,
    pub size: (i32, i32),
}

pub struct Window {
    handle: HWND,
    popup: bool,
    /// The style and the place from before it had the whole screen.
    before: Option<(WINDOW_STYLE, WINDOWPLACEMENT)>,
    /// The large and the small one. They have to be there as long as it shows them.
    icons: [Option<Image>; 2],
}

impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: it was made by this thread. If the user is still dragging it, Windows
        // notices.
        let _ = unsafe { DestroyWindow(self.handle) };
        ABOUT.with_borrow_mut(|all| all.remove(&(self.handle.0 as isize)));
    }
}

fn style(popup: bool) -> (WINDOW_STYLE, WINDOW_EX_STYLE) {
    if popup {
        let quiet = WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_LAYERED;
        (WS_POPUP, quiet)
    } else {
        (WS_OVERLAPPEDWINDOW, WINDOW_EX_STYLE(0))
    }
}

/// The whole window around its contents.
fn around(about: &About, (width, height): (i32, i32), style: WINDOW_STYLE) -> RECT {
    let mut area = RECT {
        left: 0,
        top: 0,
        right: width,
        bottom: height,
    };
    if about.framed && !about.popup {
        // SAFETY: the rectangle is written here.
        let _ = unsafe { AdjustWindowRectEx(&mut area, style, false, WINDOW_EX_STYLE(0)) };
    }
    area
}

impl Window {
    /// How often its monitor shows a new picture, in thousandths of a Hz.
    pub fn refresh(&self, known: &mut Refresh) -> u32 {
        known.of(self.handle)
    }

    /// It is not shown yet.
    pub fn new(spec: &Spec) -> io::Result<Self> {
        let about = About {
            id: spec.id,
            popup: spec.popup,
            framed: spec.framed,
            min: spec.min,
            max: spec.max,
        };
        let (style, more) = style(spec.popup);
        let title = HSTRING::from(spec.title);
        let area = around(&about, spec.size, style);
        let (width, height) = size_of_rect(&area);
        let (x, y) = match spec.place {
            Some((x, y)) => (x + area.left, y + area.top),
            None => (CW_USEDEFAULT, CW_USEDEFAULT),
        };
        let owner = spec.owner.map(|owner| owner.handle);
        // SAFETY: the texts live long enough.
        let handle = unsafe {
            CreateWindowExW(
                more, CLASS, &title, style, x, y, width, height, owner, None, None, None,
            )
        }?;
        ABOUT.with_borrow_mut(|all| all.insert(handle.0 as isize, about));
        if !spec.framed {
            // Only now Windows can ask how much of it is the frame.
            let flags = SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE;
            // SAFETY: the window is ours.
            let _ = unsafe { SetWindowPos(handle, None, 0, 0, width, height, flags) };
        }
        Ok(Self {
            handle,
            popup: spec.popup,
            before: None,
            icons: [None, None],
        })
    }

    fn change(&self, change: impl FnOnce(&mut About)) {
        ABOUT.with_borrow_mut(|all| all.get_mut(&(self.handle.0 as isize)).map(change));
    }

    /// Without a picture, the window has the icon of its class.
    pub fn set_icon(&mut self, icon: &Icon) {
        let large = large_side();
        let sides = [(ICON_BIG, large), (ICON_SMALL, large / 2)];
        let new = sides.map(|(kind, side)| {
            let picture = icon.iter().find(|picture| picture.side() >= side);
            let image = picture.or(icon.last()).and_then(Image::of);
            let handle = image.as_ref().map_or(null_mut(), |image| image.0.0);
            let (kind, handle) = (WPARAM(kind as usize), LPARAM(handle as isize));
            // SAFETY: both the window and the icon are there.
            unsafe { SendMessageW(self.handle, WM_SETICON, Some(kind), Some(handle)) };
            image
        });
        // The old ones go only now.
        self.icons = new;
    }

    pub fn set_title(&self, title: &str) {
        // SAFETY: the text lives long enough.
        let _ = unsafe { SetWindowTextW(self.handle, &HSTRING::from(title)) };
    }

    pub fn set_limits(&self, min: (i32, i32), max: (i32, i32)) {
        self.change(|about| (about.min, about.max) = (min, max));
    }

    pub fn set_framed(&self, framed: bool) {
        let size = self.size();
        self.change(|about| about.framed = framed);
        self.resize(size);
    }

    pub fn show(&self) {
        let how = if self.popup {
            SW_SHOWNOACTIVATE
        } else {
            SW_SHOW
        };
        // SAFETY: the window is ours.
        unsafe {
            let _ = ShowWindow(self.handle, how);
            if !self.popup {
                // The user has just started it. Windows may still refuse.
                let _ = SetForegroundWindow(self.handle);
            }
        }
    }

    pub fn state(&self) -> State {
        // SAFETY: the window is ours.
        unsafe {
            if IsIconic(self.handle).as_bool() {
                State::Minimized
            } else if self.before.is_some() {
                State::Shown(Mode::Fullscreen)
            } else if IsZoomed(self.handle).as_bool() {
                State::Shown(Mode::Maximized)
            } else {
                State::Shown(Mode::Normal)
            }
        }
    }

    pub fn minimize(&self) {
        // SAFETY: the window is ours.
        let _ = unsafe { ShowWindow(self.handle, SW_MINIMIZE) };
    }

    pub fn unminimize(&self) {
        // SAFETY: the window is ours.
        let _ = unsafe { ShowWindow(self.handle, SW_RESTORE) };
    }

    pub fn set_mode(&mut self, mode: Mode) {
        if self.state() == State::Shown(mode) {
            return;
        }
        // SAFETY: the window is ours, and the structures are as large as they say.
        unsafe {
            if let Some((style, place)) = self.before.take() {
                SetWindowLongPtrW(self.handle, GWL_STYLE, style.0 as isize);
                let _ = SetWindowPlacement(self.handle, &place);
            }
            match mode {
                Mode::Normal => {
                    let _ = ShowWindow(self.handle, SW_RESTORE);
                }
                Mode::Maximized => {
                    let _ = ShowWindow(self.handle, SW_MAXIMIZE);
                }
                Mode::Fullscreen => {
                    let mut place = WINDOWPLACEMENT {
                        length: size_of::<WINDOWPLACEMENT>() as u32,
                        ..WINDOWPLACEMENT::default()
                    };
                    let _ = GetWindowPlacement(self.handle, &mut place);
                    let style = GetWindowLongPtrW(self.handle, GWL_STYLE);
                    self.before = Some((WINDOW_STYLE(style as u32), place));
                    let bare = WS_POPUP | WS_VISIBLE;
                    SetWindowLongPtrW(self.handle, GWL_STYLE, bare.0 as isize);
                    let near = MonitorFromWindow(self.handle, MONITOR_DEFAULTTONEAREST);
                    let all = monitor(near).rcMonitor;
                    let (width, height) = size_of_rect(&all);
                    let _ = SetWindowPos(
                        self.handle,
                        Some(HWND_TOP),
                        all.left,
                        all.top,
                        width,
                        height,
                        SWP_FRAMECHANGED,
                    );
                }
            }
        }
    }

    /// The size of the contents.
    pub fn size(&self) -> (i32, i32) {
        let mut area = RECT::default();
        // SAFETY: the rectangle is written here.
        let _ = unsafe { GetClientRect(self.handle, &mut area) };
        size_of_rect(&area)
    }

    pub fn resize(&self, size: (i32, i32)) {
        let Some(about) = about(self.handle) else {
            return;
        };
        let (width, height) = size_of_rect(&around(&about, size, style(about.popup).0));
        let flags = SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED;
        // SAFETY: the window is ours.
        let _ = unsafe { SetWindowPos(self.handle, None, 0, 0, width, height, flags) };
    }

    pub fn move_to(&self, (x, y): (i32, i32)) {
        let flags = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
        // SAFETY: the window is ours.
        let _ = unsafe { SetWindowPos(self.handle, None, x, y, 0, 0, flags) };
    }

    /// Moves it so that its contents begin here.
    pub fn move_contents_to(&self, (x, y): (i32, i32)) {
        let ((left, top), _) = self.whole();
        let now = self.place();
        self.move_to((left + x - now.0, top + y - now.1));
    }

    /// The place and the size with the frame.
    pub fn whole(&self) -> ((i32, i32), (i32, i32)) {
        let mut area = RECT::default();
        // SAFETY: the rectangle is written here.
        let _ = unsafe { GetWindowRect(self.handle, &mut area) };
        ((area.left, area.top), size_of_rect(&area))
    }

    /// How far the frame that the user sees reaches beyond the contents: left, top, right
    /// and bottom. Windows counts more, because some of it cannot be seen.
    pub fn frame(&self) -> [i32; 4] {
        let ((left, top), (width, height)) = self.whole();
        let (mut start, mut end) = (
            POINT { x: left, y: top },
            POINT {
                x: left + width,
                y: top + height,
            },
        );
        let mut seen = RECT::default();
        // SAFETY: the points and the rectangle are written here, and it is as large as it
        // says.
        let is_known = unsafe {
            LogicalToPhysicalPointForPerMonitorDPI(Some(self.handle), &mut start).as_bool()
                && LogicalToPhysicalPointForPerMonitorDPI(Some(self.handle), &mut end).as_bool()
                && DwmGetWindowAttribute(
                    self.handle,
                    DWMWA_EXTENDED_FRAME_BOUNDS,
                    (&raw mut seen).cast(),
                    size_of::<RECT>() as u32,
                )
                .is_ok()
        };
        // That is in real pixels, but Windows may draw this window larger than it is.
        let real = (end.x - start.x).max(1);
        let hidden = |length: i32| {
            let length = (length * width + real / 2) / real;
            if is_known { length.max(0) } else { 0 }
        };
        let (x, y) = self.place();
        let size = self.size();
        [
            x - left - hidden(seen.left - start.x),
            y - top - hidden(seen.top - start.y),
            left + width - x - size.0 - hidden(end.x - seen.right),
            top + height - y - size.1 - hidden(end.y - seen.bottom),
        ]
    }

    /// Takes it from the edges of the screen.
    pub fn unsnap(&self) {
        // SAFETY: the window is ours.
        let _ = unsafe { ShowWindow(self.handle, SW_SHOWNORMAL) };
    }

    /// Lies above all others, and lets every click through.
    pub fn float(&self) {
        let more = style(true).1 | WS_EX_TRANSPARENT | WS_EX_TOPMOST;
        let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
        // SAFETY: the window is ours.
        unsafe {
            SetWindowLongPtrW(self.handle, GWL_EXSTYLE, more.0 as isize);
            let _ = SetWindowPos(self.handle, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
        }
    }

    /// Where its contents begin on the screen.
    pub fn place(&self) -> (i32, i32) {
        let mut at = POINT::default();
        // SAFETY: the point is written here.
        let _ = unsafe { ClientToScreen(self.handle, &mut at) };
        (at.x, at.y)
    }

    /// Whether the user has snapped it to an edge of the screen.
    pub fn is_snapped(&self) -> bool {
        type IsArranged = unsafe extern "system" fn(HWND) -> BOOL;
        static IS_ARRANGED: OnceLock<Option<IsArranged>> = OnceLock::new();
        let find = || {
            // SAFETY: the documentation wants it to be found like this, because Windows
            // before 1903 lacks it. It has this type.
            unsafe {
                let user32 = GetModuleHandleW(w!("user32.dll")).ok()?;
                let it = GetProcAddress(user32, s!("IsWindowArranged"))?;
                Some(std::mem::transmute::<
                    unsafe extern "system" fn() -> isize,
                    IsArranged,
                >(it))
            }
        };
        let is_arranged = IS_ARRANGED.get_or_init(find);
        // SAFETY: the window is ours.
        is_arranged.is_some_and(|it| unsafe { it(self.handle) }.as_bool())
    }

    /// Lets Windows move the window with the pointer, as if the user had its title bar.
    /// `pressed` is where the pointer was when the button went down.
    pub fn start_drag(&self, edge: Option<Edge>, pressed: (i32, i32)) {
        let what = match edge {
            None => HTCAPTION,
            Some(Edge::Left) => HTLEFT,
            Some(Edge::Right) => HTRIGHT,
            Some(Edge::Top) => HTTOP,
            Some(Edge::Bottom) => HTBOTTOM,
            Some(Edge::TopLeft) => HTTOPLEFT,
            Some(Edge::TopRight) => HTTOPRIGHT,
            Some(Edge::BottomLeft) => HTBOTTOMLEFT,
            Some(Edge::BottomRight) => HTBOTTOMRIGHT,
        };
        // Windows takes hold of the window where the pointer is now. The app takes a while
        // to ask for this, and the pointer has gone on, so the window has to catch up first.
        // Windows itself puts a snapped or maximized one under the pointer.
        // SAFETY: the window is ours.
        let is_free = !self.is_snapped() && !unsafe { IsZoomed(self.handle) }.as_bool();
        let (x, y) = pointer();
        if edge.is_none() && is_free {
            let ((left, top), _) = self.whole();
            self.move_to((left + x - pressed.0, top + y - pressed.1));
        }
        // SAFETY: it only gets a message. It does not wait for the end of the drag.
        unsafe {
            let _ = ReleaseCapture();
            let place = LPARAM(((y as u16 as isize) << 16) | x as u16 as isize);
            let what = WPARAM(what as usize);
            let _ = PostMessageW(Some(self.handle), WM_NCLBUTTONDOWN, what, place);
        }
    }

    /// Takes these areas of a picture that is as wide as `width`.
    pub fn draw(&self, pixels: &[u8], (width, height): (i32, i32), areas: &[Area]) {
        if self.popup {
            return self.draw_popup(pixels, (width, height));
        }
        // SAFETY: the areas lie in the picture, and every one begins at its own row. The
        // header says how many rows are left.
        unsafe {
            let screen = GetDC(Some(self.handle));
            for area in areas {
                let [x, y, wide, high] = area.map(i32::from);
                let start = y as usize * width as usize * BYTES;
                let info = info(width, high);
                SetDIBitsToDevice(
                    screen,
                    x,
                    y,
                    wide as u32,
                    high as u32,
                    x,
                    0,
                    0,
                    high as u32,
                    pixels[start..].as_ptr().cast(),
                    &info,
                    DIB_RGB_COLORS,
                );
            }
            ReleaseDC(Some(self.handle), screen);
        }
    }

    /// Fills what the picture does not reach.
    pub fn fill_around(&self, (width, height): (i32, i32)) {
        let (right, bottom) = self.size();
        let side = |left, top| RECT {
            left,
            top,
            right,
            bottom,
        };
        // SAFETY: the brush belongs to Windows.
        unsafe {
            let screen = GetDC(Some(self.handle));
            for area in [side(width, 0), side(0, height)] {
                if area.left < area.right && area.top < area.bottom {
                    FillRect(screen, &area, GetSysColorBrush(COLOR_WINDOW));
                }
            }
            ReleaseDC(Some(self.handle), screen);
        }
    }

    /// Menus have round corners and shadows, which let the desktop shine through.
    fn draw_popup(&self, pixels: &[u8], (width, height): (i32, i32)) {
        let size = SIZE {
            cx: width,
            cy: height,
        };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
            ..BLENDFUNCTION::default()
        };
        // SAFETY: the bitmap is as large as the picture, and everything that is made
        // here is deleted.
        unsafe {
            let mut memory = null_mut();
            let info = info(width, height);
            let bitmap = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut memory, None, 0);
            let Ok(bitmap) = bitmap else { return };
            std::ptr::copy_nonoverlapping(pixels.as_ptr(), memory.cast(), pixels.len());
            let source = CreateCompatibleDC(None);
            let old = SelectObject(source, bitmap.into());
            let _ = UpdateLayeredWindow(
                self.handle,
                None,
                None,
                Some(&size),
                Some(source),
                Some(&POINT::default()),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            SelectObject(source, old);
            let _ = DeleteDC(source);
            let _ = DeleteObject(bitmap.into());
        }
    }

    /// Keeps the pointer in the middle of the window, for a game.
    pub fn hold_pointer(&self) {
        let ((x, y), (width, height)) = (self.place(), self.size());
        let (x, y) = (x + width / 2, y + height / 2);
        let middle = RECT {
            left: x,
            top: y,
            right: x + 1,
            bottom: y + 1,
        };
        // SAFETY: the rectangle lives long enough.
        let _ = unsafe { ClipCursor(Some(&middle)) };
        listen_to_mouse(true);
    }
}

/// The windows hear of the pointer only while it is over them.
pub fn release_pointer() {
    // SAFETY: takes no pointers. If none of the windows has it, that is fine.
    let _ = unsafe { ReleaseCapture() };
}

pub fn let_go_of_pointer() {
    // SAFETY: takes no pointers.
    let _ = unsafe { ClipCursor(None) };
    listen_to_mouse(false);
}

/// Whether to hear how the mouse itself moves.
fn listen_to_mouse(listen: bool) {
    ABSOLUTE.set(None);
    let mouse = RAWINPUTDEVICE {
        usUsagePage: 1,
        usUsage: 2,
        dwFlags: if listen {
            Default::default()
        } else {
            RIDEV_REMOVE
        },
        // It goes to the window that has the keyboard.
        hwndTarget: HWND::default(),
    };
    // SAFETY: the structure is as large as it says.
    let _ = unsafe { RegisterRawInputDevices(&[mouse], size_of::<RAWINPUTDEVICE>() as u32) };
}

fn info(width: i32, height: i32) -> BITMAPINFO {
    BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            // From the top to the bottom.
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..BITMAPINFOHEADER::default()
        },
        ..BITMAPINFO::default()
    }
}

fn monitor(which: HMONITOR) -> MONITORINFO {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..MONITORINFO::default()
    };
    // SAFETY: the structure is as large as it says.
    let _ = unsafe { GetMonitorInfoW(which, &mut info) };
    info
}

/// The room for windows on the monitor that is nearest: left, top, right and bottom.
pub fn room_near((x, y): (i32, i32), (width, height): (i32, i32)) -> [i32; 4] {
    let area = RECT {
        left: x,
        top: y,
        right: x + width,
        bottom: y + height,
    };
    // SAFETY: the rectangle lives long enough.
    let near = unsafe { MonitorFromRect(&area, MONITOR_DEFAULTTONEAREST) };
    let work = monitor(near).rcWork;
    [work.left, work.top, work.right, work.bottom]
}

// ---- Pictures of Windows ----

/// An icon or a pointer.
pub struct Image(HICON);

impl Drop for Image {
    fn drop(&mut self) {
        // SAFETY: nobody uses it any more, and it was not loaded from a program.
        let _ = unsafe { DestroyIcon(self.0) };
    }
}

impl Image {
    /// The rows go from the top to the bottom, and Windows multiplies the colors with the
    /// opacity itself. Only a pointer has a tip.
    fn new((width, height): (i32, i32), tip: Option<(u32, u32)>, pixels: &[u8]) -> Option<Self> {
        let count = usize::try_from(width).ok()? * usize::try_from(height).ok()?;
        let pixels = pixels.get(..count * BYTES)?;
        let (x, y) = tip.unwrap_or_default();
        // SAFETY: both bitmaps have as many bytes as their size asks for, and Windows
        // copies them.
        unsafe {
            let color = CreateBitmap(width, height, 1, 32, Some(pixels.as_ptr().cast()));
            let nothing = vec![0_u8; (width as usize).div_ceil(16) * 2 * height as usize];
            let mask = CreateBitmap(width, height, 1, 1, Some(nothing.as_ptr().cast()));
            let icon = CreateIconIndirect(&ICONINFO {
                fIcon: tip.is_none().into(),
                xHotspot: x,
                yHotspot: y,
                hbmMask: mask,
                hbmColor: color,
            });
            let _ = DeleteObject(color.into());
            let _ = DeleteObject(mask.into());
            Some(Self(icon.ok()?))
        }
    }

    fn of(picture: &Picture) -> Option<Self> {
        let side = i32::from(picture.side());
        Self::new((side, side), None, &picture.straight())
    }
}

/// How large an icon is in the list of Alt+Tab, in pixels of the main screen. In a title
/// bar it is half as large.
fn large_side() -> u16 {
    // SAFETY: takes no pointers. This thread sees the real scale of the screen until it is
    // told to do as before.
    let scale = unsafe {
        let before = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_SYSTEM_AWARE);
        let scale = GetDpiForSystem();
        SetThreadDpiAwarenessContext(before);
        scale
    };
    u16::try_from(32 * scale / 96).unwrap_or(32)
}

/// It lasts as long as the program. Without one, Windows takes its own.
fn own_icon(side: u16) -> HICON {
    let find = || {
        let (_, entries) = OWN.split_at_checked(6)?;
        let number = |at: &[u8]| Some(u32::from_le_bytes(at.try_into().ok()?) as usize);
        let mut entries = entries.as_chunks::<16>().0.iter().take(usize::from(OWN[4]));
        let larger = |entry: &&[u8; 16]| u16::from(entry[0]) >= side;
        let entry = entries.clone().find(larger).or(entries.next_back())?;
        let (length, start) = (number(&entry[8..12])?, number(&entry[12..])?);
        let picture = OWN.get(start..start + length)?;
        // SAFETY: Windows only reads the bytes. The number is the version of the format.
        unsafe { CreateIconFromResourceEx(picture, true, 0x0003_0000, 0, 0, LR_DEFAULTCOLOR) }.ok()
    };
    find().unwrap_or_default()
}

// ---- The pointer ----

impl Pointer {
    /// The rows go from the bottom to the top, as in all bitmaps of Windows.
    pub fn drawn((width, height): (i32, i32), tip: (u32, u32), pixels: &[u8]) -> Option<Self> {
        let count = usize::try_from(width).ok()? * usize::try_from(height).ok()?;
        let rows = pixels.get(..count * BYTES)?;
        let rows = rows.chunks_exact(width as usize * BYTES).rev();
        let mut pixels = rows.flatten().copied().collect::<Vec<u8>>();
        icon::divide(&mut pixels);
        Image::new((width, height), Some(tip), &pixels).map(Self::Drawn)
    }

    /// All windows show it from here on.
    pub fn set(self) {
        // The old one must not go before the new one is there.
        let _old = POINTER.replace(self);
        // SAFETY: takes no pointers.
        let is_over = unsafe {
            let mut at = POINT::default();
            let _ = GetCursorPos(&mut at);
            about(WindowFromPoint(at)).is_some()
        };
        if is_over {
            show_pointer();
        }
    }
}

fn show_pointer() {
    POINTER.with_borrow(|pointer| {
        // SAFETY: the pointer is there as long as it is in use.
        unsafe {
            SetCursor(match pointer {
                Pointer::Default => LoadCursorW(None, IDC_ARROW).ok(),
                Pointer::Hidden => None,
                Pointer::Drawn(image) => Some(HCURSOR(image.0.0)),
            });
        }
    });
}

// ---- The keyboard ----

/// The number of its layout.
pub fn keyboard_layout() -> u32 {
    let mut name = [0; 9];
    // SAFETY: the name has the length that Windows needs.
    let named = unsafe { GetKeyboardLayoutNameW(&mut name) };
    let name = String::from_utf16_lossy(&name[..8]);
    named.map_or(0, |()| u32::from_str_radix(&name, 16).unwrap_or_default())
}

/// Whether Caps Lock and Num Lock are on.
pub fn locks() -> (bool, bool) {
    // SAFETY: takes no pointers.
    let is_on = |key: i32| unsafe { GetKeyState(key) } & 1 != 0;
    (is_on(VK_CAPITAL.0.into()), is_on(VK_NUMLOCK.0.into()))
}

/// Which key it is, for Linux.
fn key(message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<u32> {
    let mut code = (lparam.0 >> 16 & 0xFF) as u8;
    let mut extended = lparam.0 >> 24 & 1 != 0;
    if code == 0 {
        // From a program, such as a keyboard on the screen.
        // SAFETY: takes no pointers.
        let found = unsafe { MapVirtualKeyW(wparam.0 as u32, MAPVK_VK_TO_VSC_EX) };
        (code, extended) = (found as u8, found >> 8 != 0);
    }
    match (code, extended) {
        // Windows has these two the other way around.
        (0x45, false) => return Some(119),
        (0x45, true) => return Some(69),
        // Windows adds a left Ctrl to AltGr, which nobody has pressed.
        (0x1D, false) if is_followed_by_alt_gr(message) => return None,
        _ => {}
    }
    keys::to_linux((code, extended))
}

fn is_followed_by_alt_gr(message: u32) -> bool {
    let mut next = MSG::default();
    // SAFETY: the message is written here, and stays in the queue.
    unsafe {
        let now = GetMessageTime();
        let found = PeekMessageW(&mut next, None, WM_KEYFIRST, WM_KEYLAST, PM_NOREMOVE);
        let is_down = |message| matches!(message, WM_KEYDOWN | WM_SYSKEYDOWN);
        found.as_bool()
            && next.time as i32 == now
            && is_down(next.message) == is_down(message)
            && next.wParam.0 == usize::from(VK_MENU.0)
            && next.lParam.0 >> 24 & 1 != 0
    }
}

// ---- What Windows says ----

fn low(value: isize) -> i32 {
    i32::from(value as u16 as i16)
}

fn high(value: isize) -> i32 {
    low(value >> 16)
}

/// How far the mouse has moved.
fn movement(input: LPARAM) -> Option<(f64, f64)> {
    let mut data = RAWINPUT::default();
    let mut size = size_of::<RAWINPUT>() as u32;
    // SAFETY: the structure has room for everything about a mouse, and says whether it
    // is about one.
    let mouse = unsafe {
        let input = HRAWINPUT(input.0 as _);
        let header = size_of::<RAWINPUTHEADER>() as u32;
        let into = Some((&raw mut data).cast());
        if GetRawInputData(input, RID_INPUT, into, &mut size, header) == u32::MAX
            || data.header.dwType != RIM_TYPEMOUSE.0
        {
            return None;
        }
        data.data.mouse
    };
    let (mut x, mut y) = (mouse.lLastX, mouse.lLastY);
    if mouse.usFlags.0 & MOUSE_MOVE_ABSOLUTE.0 != 0 {
        // It says where it is on a screen of 65536 by 65536.
        let last = ABSOLUTE.replace(Some((x, y))).unwrap_or((x, y));
        let (width, height) = screen();
        let part = |way: i32, length: i32| (i64::from(way) * i64::from(length) / 65536) as i32;
        (x, y) = (part(x - last.0, width), part(y - last.1, height));
    }
    ((x, y) != (0, 0)).then_some((x.into(), y.into()))
}

/// Where a window without a title bar can be resized.
fn grip(window: HWND, lparam: LPARAM) -> u32 {
    let mut area = RECT::default();
    // SAFETY: the window is ours, and the rectangle is written here.
    let is_fixed = unsafe {
        let _ = GetWindowRect(window, &mut area);
        IsZoomed(window).as_bool()
            || GetWindowLongPtrW(window, GWL_STYLE) as u32 & WS_THICKFRAME.0 == 0
    };
    if is_fixed {
        return HTCLIENT;
    }
    let (x, y) = (low(lparam.0), high(lparam.0));
    let (left, right) = (x < area.left + GRIP, x >= area.right - GRIP);
    match (y < area.top + GRIP, y >= area.bottom - GRIP) {
        (true, _) if left => HTTOPLEFT,
        (true, _) if right => HTTOPRIGHT,
        (true, _) => HTTOP,
        (_, true) if left => HTBOTTOMLEFT,
        (_, true) if right => HTBOTTOMRIGHT,
        (_, true) => HTBOTTOM,
        _ if left => HTLEFT,
        _ if right => HTRIGHT,
        _ => HTCLIENT,
    }
}

/// Tells Windows how small and how large the window can be.
///
/// # Safety
///
/// `lparam` must come with `WM_GETMINMAXINFO`.
unsafe fn limit(about: &About, lparam: LPARAM) {
    // SAFETY: the caller promises it.
    let info = unsafe { &mut *(lparam.0 as *mut MINMAXINFO) };
    let whole = |size| size_of_rect(&around(about, size, WS_OVERLAPPEDWINDOW));
    let (width, height) = whole(about.min);
    if about.min.0 > 0 {
        info.ptMinTrackSize.x = width;
    }
    if about.min.1 > 0 {
        info.ptMinTrackSize.y = height;
    }
    let (width, height) = whole(about.max);
    if about.max.0 > 0 {
        info.ptMaxTrackSize.x = width;
    }
    if about.max.1 > 0 {
        info.ptMaxTrackSize.y = height;
    }
}

/// Returns what Windows wants to hear, or nothing if it knows better itself.
///
/// # Safety
///
/// Only for what Windows sends.
unsafe fn answer(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    let happened = super::happened;
    const DONE: Option<LRESULT> = Some(LRESULT(0));
    let Some(about) = about(window) else {
        // It is the helper, or a window that is only just being made.
        match message {
            WAKE => happened(Event::Host),
            REFRESHED => happened(Event::Refreshed(wparam.0)),
            WM_TIMER => {
                // SAFETY: the window is ours.
                let _ = unsafe { KillTimer(Some(window), wparam.0) };
                happened(Event::Again);
            }
            WM_CLIPBOARDUPDATE => happened(Event::Copied),
            WM_RENDERFORMAT => super::render(wparam.0 as u32),
            _ => return None,
        }
        return DONE;
    };
    let id = about.id;
    let place = || (f64::from(low(lparam.0)), f64::from(high(lparam.0)));
    let button = |code, pressed| {
        // SAFETY: the window is ours. While a button is down, the window hears of the
        // pointer also outside of it.
        unsafe {
            if pressed {
                SetCapture(window);
            }
        }
        let (x, y) = place();
        happened(Event::Point(id, x, y));
        happened(Event::Button(code, pressed));
    };
    let side = || match wparam.0 >> 16 & 0xFFFF {
        1 => SIDE,
        _ => EXTRA,
    };
    match message {
        WM_LBUTTONDOWN => button(LEFT, true),
        WM_LBUTTONUP => button(LEFT, false),
        WM_RBUTTONDOWN => button(RIGHT, true),
        WM_RBUTTONUP => button(RIGHT, false),
        WM_MBUTTONDOWN => button(MIDDLE, true),
        WM_MBUTTONUP => button(MIDDLE, false),
        WM_XBUTTONDOWN => button(side(), true),
        WM_XBUTTONUP => button(side(), false),
        WM_NCLBUTTONDOWN if wparam.0 == HTCAPTION as usize && PLACED_BY_HOST.get() => {
            let mut at = POINT {
                x: low(lparam.0),
                y: high(lparam.0),
            };
            // SAFETY: the window is ours, and the point is written here.
            unsafe {
                let _ = SetForegroundWindow(window);
                SetCapture(window);
                let _ = ScreenToClient(window, &mut at);
            }
            happened(Event::Grab(id, at.x.into(), at.y.into()));
        }
        WM_MOUSEMOVE => {
            let (x, y) = place();
            happened(Event::Point(id, x, y));
        }
        // Up is more than 0, but down is what the host counts.
        WM_MOUSEWHEEL => happened(Event::Wheel(-high(wparam.0 as isize), 0)),
        WM_MOUSEHWHEEL => happened(Event::Wheel(0, high(wparam.0 as isize))),
        WM_CAPTURECHANGED => happened(Event::LostPointer),
        WM_INPUT => {
            if let Some((x, y)) = movement(lparam) {
                happened(Event::Push(x, y));
            }
            // Windows has to clean up.
            return None;
        }
        WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP => {
            let pressed = matches!(message, WM_KEYDOWN | WM_SYSKEYDOWN);
            let is = |key: u16| wparam.0 == usize::from(key);
            let with_alt = message == WM_SYSKEYDOWN && lparam.0 >> 29 & 1 != 0;
            if with_alt && (is(VK_F4.0) || is(VK_SPACE.0)) {
                // It closes the window, or opens the menu of its title bar.
                return None;
            }
            let is_repeated = pressed && lparam.0 >> 30 & 1 != 0;
            if !is_repeated && let Some(key) = key(message, wparam, lparam) {
                happened(Event::Key(key, pressed));
            }
        }
        WM_INPUTLANGCHANGE => {
            happened(Event::KeyboardLayout);
            return None;
        }
        WM_ACTIVATE => {
            let is_active = wparam.0 & 0xFFFF != 0;
            let other = HWND(lparam.0 as _);
            // Another of our windows says so itself.
            if is_active || self::about(other).is_none() {
                happened(Event::Active(is_active.then_some(id)));
            }
            return None;
        }
        // The window that a menu belongs to keeps the keyboard.
        WM_MOUSEACTIVATE if about.popup => return Some(LRESULT(MA_NOACTIVATE as isize)),
        WM_SIZE => happened(Event::Sized(id)),
        WM_MOVE => happened(Event::Again),
        WM_DISPLAYCHANGE | WM_SETTINGCHANGE => {
            happened(Event::Screens);
            return None;
        }
        WM_ENTERSIZEMOVE => happened(Event::Dragged(id, true)),
        WM_EXITSIZEMOVE => happened(Event::Dragged(id, false)),
        // The app decides whether it closes.
        WM_CLOSE => happened(Event::Close(id)),
        WM_ERASEBKGND => return Some(LRESULT(1)),
        WM_PAINT => {
            // SAFETY: the window is ours. All of it is drawn again.
            let _ = unsafe { ValidateRect(Some(window), None) };
            happened(Event::Exposed(id));
        }
        WM_SETCURSOR if low(lparam.0) == HTCLIENT as i32 => {
            show_pointer();
            return Some(LRESULT(1));
        }
        WM_GETMINMAXINFO => {
            // SAFETY: it came with this message.
            unsafe { limit(&about, lparam) };
        }
        WM_NCCALCSIZE if !about.framed && !about.popup => {
            // SAFETY: the window is ours. In both cases a rectangle is the first thing
            // there.
            unsafe {
                if IsZoomed(window).as_bool() {
                    // Windows makes it larger than the screen, to hide the frame.
                    let near = MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST);
                    *(lparam.0 as *mut RECT) = monitor(near).rcWork;
                }
            }
        }
        WM_NCHITTEST if !about.framed && !about.popup => {
            return Some(LRESULT(grip(window, lparam) as isize));
        }
        _ => return None,
    }
    DONE
}

unsafe extern "system" fn procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: it comes from Windows, and goes back there as it came.
    unsafe {
        answer(window, message, wparam, lparam)
            .unwrap_or_else(|| DefWindowProcW(window, message, wparam, lparam))
    }
}
