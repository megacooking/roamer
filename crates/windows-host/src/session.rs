//! One connection with a client.

#![expect(unsafe_code, reason = "Windows has a C interface")]

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    fs::File,
    time::{Duration, Instant},
};

use anyhow::{Context, bail};
use roamer_protocol::{
    lanes::Message,
    pipe::{Gone, Out, Pipe},
    stream::{self, CURSOR, Edge, Hello, Mode, ToClient, ToHost},
    video::Settings,
};
use roamer_windows_desktop::clipboard::{self, Clipboard};
use tracing::{debug, info, warn};
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        System::{
            DataExchange::GetClipboardOwner,
            LibraryLoader::GetModuleHandleW,
            Power::{
                ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
            },
            StationsAndDesktops::{
                CloseDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_SWITCHDESKTOP, OpenInputDesktop,
            },
        },
        UI::{
            Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent},
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext},
            WindowsAndMessaging::*,
        },
    },
    core::{PCWSTR, w},
};

use crate::{
    apps::Apps,
    camera::Camera,
    cursor::{self, Cursor},
    icons::Icons,
    input::Input,
    pictures::codec_for,
    sound::Sound,
    window::{self, Found, Rectangle},
};

const LEFT: u32 = 0x110;
const CLASS: PCWSTR = w!("RoamerSession");
/// There is something from the client.
const WAKE: u32 = WM_APP;
/// The clipboard has changed while something else was going on.
const COPIED: u32 = WM_APP + 1;
/// Windows has begun to drag a window.
const DRAGS: u32 = WM_APP + 2;
/// How often to look at the windows, in milliseconds.
const EVERY: u32 = 15;
/// How long an app may wait here for what it pastes.
const PASTING: Duration = Duration::from_secs(5);
/// How far the pointer moves before it is a drag, as Windows has it.
const DRAG: f64 = 4.0;
const DOUBLE_CLICK: Duration = Duration::from_millis(500);
/// How long a window may take to be maximized, or not to be any more.
const CHANGING: Duration = Duration::from_secs(2);

struct Shown {
    found: Found,
    told: Option<stream::Window>,
    /// It has got another mode, and may not be at its place yet.
    changing: bool,
    /// The smallest that the whole window can get, once that is known.
    smallest: Option<(i32, i32)>,
    /// What the client wants, until the window has the mode for it.
    wanted: Option<(stream::Size, Instant)>,
}

/// The user has pressed the button in a title bar that the app has drawn.
#[derive(Clone, Copy)]
struct Press {
    window: u32,
    at: (f64, f64),
    /// Nothing for the title bar itself.
    edge: Option<Edge>,
}

struct Session {
    pipe: Pipe,
    out: Out,
    apps: Apps,
    windows: BTreeMap<u32, Shown>,
    last_id: u32,
    client_draws_bars: bool,
    camera: Camera,
    sound: Sound,
    cursor: Cursor,
    icons: Icons,
    clipboard: Option<Clipboard>,
    input: Input,
    /// What the client has the keyboard in, and the number of its layout.
    focus: Option<u32>,
    layout: u32,
    pointed: Option<(u32, f64, f64)>,
    press: Option<Press>,
    /// The last click on a title bar.
    clicked: Option<(u32, Instant)>,
    /// The game that has the pointer.
    locked: Option<u32>,
}

thread_local! {
    static SESSION: RefCell<Option<Session>> = const { RefCell::new(None) };
    /// The window from [`helper`].
    static HELPER: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
}

/// Serves the client until it leaves. Calls `ready` before it waits for the client.
pub fn run(
    apps: Apps,
    settings: &Settings,
    from: File,
    to: File,
    ready: impl FnOnce(),
) -> anyhow::Result<()> {
    // SAFETY: takes no pointers. Otherwise Windows would tell sizes that are not those
    // on the screen.
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    if is_locked() {
        bail!("the PC is locked, and then Windows lets nobody use its apps. Unlock it there");
    }
    let window = helper().context("could not reach the desktop")?;
    let handle = window.0 as isize;
    let wake = move || {
        // SAFETY: takes no pointers. If the window is gone, nobody has to wake up.
        let _ = unsafe { PostMessageW(Some(HWND(handle as _)), WAKE, WPARAM(0), LPARAM(0)) };
    };
    let mut pipe = Pipe::on(from, to, wake)?;
    ready();
    let Some(hello) = hello(&mut pipe)? else {
        return Ok(());
    };
    let codec = codec_for(settings, &hello.decoders);
    info!(desktop = ?hello.desktop, hello.frames, %codec, "a viewer connects");
    let out = pipe.out.clone();
    let clipboard = Clipboard::of(window);
    let clipboard = clipboard.inspect_err(|error| warn!(%error, "there is no clipboard"));
    let mut session = Session {
        apps,
        windows: BTreeMap::new(),
        last_id: 0,
        client_draws_bars: hello.frames,
        camera: Camera::new(out.clone(), settings.clone(), codec, hello.refresh),
        sound: Sound::start(out.clone()),
        cursor: Cursor::default(),
        icons: Icons::start(out.clone())?,
        clipboard: clipboard.ok(),
        input: Input::default(),
        focus: None,
        layout: hello.keyboard_layout,
        pointed: None,
        press: None,
        clicked: None,
        locked: None,
        pipe,
        out,
    };
    session.look();
    SESSION.set(Some(session));
    HELPER.set(window);
    let drags = watch_drags();
    // SAFETY: takes no pointers. The screen does not go dark while somebody uses it from
    // elsewhere. This ends with the program.
    unsafe {
        SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED);
        SetTimer(Some(window), 1, EVERY, None);
    }
    wake();
    let mut message = MSG::default();
    // SAFETY: the message is written here, and comes from Windows.
    while unsafe { GetMessageW(&mut message, None, 0, 0) }.0 > 0 {
        // SAFETY: as above.
        unsafe { DispatchMessageW(&message) };
    }
    // SAFETY: it comes from this thread.
    let _ = unsafe { UnhookWinEvent(drags) };
    drop(SESSION.take());
    Ok(())
}

/// Nothing if the client has left before.
fn hello(pipe: &mut Pipe) -> anyhow::Result<Option<Hello>> {
    loop {
        match pipe.message() {
            Ok(Some(((stream::CONTROL, message), _))) => {
                return match serde_json::from_slice(&message)? {
                    ToHost::Hello(hello) => Ok(Some(hello)),
                    _ => bail!("the client did not say hello"),
                };
            }
            Ok(Some(_)) => bail!("the client did not say hello"),
            // The wake-up is in the queue of messages, which nobody reads yet.
            Ok(None) => std::thread::sleep(Duration::from_millis(2)),
            Err(Gone) => return Ok(None),
        }
    }
}

/// While the screen is locked, or asks for an administrator, another desktop has the
/// input, and only the system can open that.
fn is_locked() -> bool {
    // SAFETY: the desktop is closed again.
    unsafe {
        let desktop = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_SWITCHDESKTOP);
        let is_locked = desktop.is_err();
        if let Ok(desktop) = desktop {
            let _ = CloseDesktop(desktop);
        }
        is_locked
    }
}

/// A window that nobody sees, for what Windows has to say.
fn helper() -> windows::core::Result<HWND> {
    // SAFETY: the class and its procedure live as long as the program.
    unsafe {
        let class = WNDCLASSW {
            lpfnWndProc: Some(procedure),
            hInstance: GetModuleHandleW(None)?.into(),
            lpszClassName: CLASS,
            ..WNDCLASSW::default()
        };
        RegisterClassW(&class);
        let (style, more) = (WINDOW_STYLE(0), WINDOW_EX_STYLE(0));
        let of = Some(HWND_MESSAGE);
        CreateWindowExW(more, CLASS, None, style, 0, 0, 0, 0, of, None, None, None)
    }
}

/// Windows tells this thread about drags while it waits for messages.
fn watch_drags() -> HWINEVENTHOOK {
    unsafe extern "system" fn tell(
        _: HWINEVENTHOOK,
        _: u32,
        window: HWND,
        _: i32,
        _: i32,
        _: u32,
        _: u32,
    ) {
        let window = WPARAM(window.0 as usize);
        // SAFETY: takes no pointers.
        let _ = unsafe { PostMessageW(Some(HELPER.get()), DRAGS, window, LPARAM(0)) };
    }
    let start = EVENT_SYSTEM_MOVESIZESTART;
    let how = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
    // SAFETY: the function lives as long as the program.
    let hook = unsafe { SetWinEventHook(start, start, None, Some(tell), 0, 0, how) };
    if hook.is_invalid() {
        warn!("Windows does not say when it drags a window");
    }
    hook
}

unsafe extern "system" fn procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let work: fn(&mut Session, usize) = match message {
        WAKE => |session, _| session.listen(),
        WM_TIMER => |session, _| session.look(),
        WM_CLIPBOARDUPDATE | COPIED => |session, _| session.tell_copied(),
        WM_RENDERFORMAT => |session, format| session.render(format as u32),
        DRAGS => |session, window| session.take_drag(HWND(window as _)),
        // SAFETY: it goes back to Windows as it came.
        _ => return unsafe { DefWindowProcW(window, message, wparam, lparam) },
    };
    let is_done = SESSION.with(|session| {
        let Ok(mut session) = session.try_borrow_mut() else {
            return false;
        };
        if let Some(session) = session.as_mut() {
            work(session, wparam.0);
        }
        true
    });
    // It has come from the middle of another call.
    let again = match message {
        WAKE => Some(WAKE),
        WM_CLIPBOARDUPDATE | COPIED => Some(COPIED),
        DRAGS => Some(DRAGS),
        _ => None,
    };
    if let Some(again) = again.filter(|_| !is_done) {
        // SAFETY: takes no pointers.
        let _ = unsafe { PostMessageW(Some(window), again, wparam, LPARAM(0)) };
    }
    LRESULT(0)
}

/// Where a point of a window is on the screen, in one direction. A window that has only
/// been minimized has no length.
fn place_in(start: i32, way: f64, length: i32) -> i32 {
    start.saturating_add((way.floor() as i32).clamp(0, (length - 1).max(0)))
}

impl Session {
    // ---- What the apps do ----

    /// Looks at the desktop, and tells the client what is new.
    fn look(&mut self) {
        let found = window::find(&mut self.apps, self.client_draws_bars);
        let known = self.windows.iter();
        let known = known.map(|(id, it)| (it.found.window.0, *id));
        let known: BTreeMap<_, _> = known.collect();
        let mut windows = BTreeMap::new();
        for mut found in found {
            let id = known.get(&found.window.0).copied().unwrap_or_else(|| {
                self.last_id += 1;
                self.last_id
            });
            let old = self.windows.remove(&id);
            if let Some(old) = old.as_ref().filter(|_| found.minimized) {
                // Windows puts it somewhere else meanwhile, and says less about it.
                (found.inside, found.outside) = (old.found.inside, old.found.outside);
                (found.framed, found.mode) = (old.found.framed, old.found.mode);
            }
            if old.is_none() && found.minimized && !found.popup {
                // Nobody could bring it back, because the client shows no window without a
                // picture.
                found.set_minimized(false);
            }
            let (told, mut smallest, mut wanted, changing) = match old {
                Some(old) => {
                    // The borders change with the mode, so the size has to wait for them.
                    let is_still = (old.found.mode, old.found.outside, old.found.inside)
                        == (found.mode, found.outside, found.inside);
                    let wanted = old.wanted.filter(|(wanted, since)| {
                        let is_ready = is_still && found.mode == wanted.mode && !found.minimized;
                        if is_ready {
                            found.set_size(wanted.size);
                        }
                        !is_ready && since.elapsed() < CHANGING
                    });
                    let has_changed = old.found.mode != found.mode;
                    let changing = has_changed || old.changing && !is_still;
                    (old.told, old.smallest, wanted, changing)
                }
                None => (None, None, None, true),
            };
            if found.minimized {
                wanted = None;
            } else if smallest.is_none() && !found.popup && !found.fixed {
                // An app that does not answer is not asked again.
                smallest = Some(window::smallest(found.window).unwrap_or_default());
            }
            let shown = Shown {
                found,
                told,
                changing,
                smallest,
                wanted,
            };
            windows.insert(id, shown);
        }
        for gone in std::mem::replace(&mut self.windows, windows).into_keys() {
            self.out.tell(&ToClient::Gone(gone));
        }
        self.describe();
        let seen = self.windows.iter().filter(|(_, it)| !it.found.minimized);
        let targets = seen.map(|(id, it)| (*id, it.found.target())).collect();
        self.camera.aim(&targets);
        let processes = self.windows.values().map(|it| it.found.process);
        self.sound.follow(processes.collect::<BTreeSet<_>>());
        let windows = self.windows.iter().filter(|(_, it)| !it.found.popup);
        let windows = windows.map(|(id, it)| (*id, it.found.window.0 as isize, it.found.process));
        self.icons.follow(windows.collect());
        if self.pointed.is_some()
            && let Some(cursor) = self.cursor.next()
        {
            self.out.send(CURSOR, cursor);
        }
        let front = window::front().and_then(|front| self.id_of(front));
        let locked = front.filter(|_| cursor::is_taken());
        if std::mem::replace(&mut self.locked, locked) != locked {
            self.out.tell(&ToClient::Lock(locked));
        }
    }

    fn id_of(&self, window: HWND) -> Option<u32> {
        let mut all = self.windows.iter();
        all.find(|(_, it)| it.found.window == window)
            .map(|(id, _)| *id)
    }

    fn describe(&mut self) {
        let mut news = Vec::new();
        for (id, it) in &self.windows {
            let Found { inside, .. } = it.found;
            let owner = it.found.owner.and_then(|owner| self.id_of(owner));
            let owner = owner.or_else(|| {
                let of_menu = || self.id_of(window::owner_of_menu(it.found.window)?);
                it.found.popup.then(of_menu).flatten()
            });
            let (min, max) = if it.found.fixed {
                let size = (inside.width, inside.height);
                (size, size)
            } else {
                let smallest = it.smallest.filter(|size| *size != (0, 0));
                let min = smallest.map(|size| it.found.smallest_inside(size));
                (min.unwrap_or_default(), (0, 0))
            };
            let now = stream::Window {
                id: *id,
                owner: owner.filter(|owner| owner != id),
                popup: it.found.popup,
                framed: it.found.framed,
                place: (inside.x, inside.y),
                title: it.found.title.clone(),
                mode: it.found.mode,
                minimized: it.found.minimized,
                min,
                max,
            };
            if it.told.as_ref() != Some(&now) {
                news.push(now);
            }
        }
        // A menu is of no use before its window.
        news.sort_by_key(|window| window.popup);
        for window in news {
            self.out.tell(&ToClient::Window(window.clone()));
            if let Some(it) = self.windows.get_mut(&window.id) {
                it.told = Some(window);
            }
        }
    }

    // ---- What the client says ----

    fn listen(&mut self) {
        loop {
            match self.pipe.message() {
                Ok(Some((message, _))) => self.message(message),
                Ok(None) => return,
                // SAFETY: takes no pointers.
                Err(Gone) => return unsafe { PostQuitMessage(0) },
            }
        }
    }

    fn message(&mut self, (lane, message): Message) {
        if lane != stream::CONTROL {
            return debug!(lane, "nobody waits for this");
        }
        let message = match serde_json::from_slice(&message) {
            Ok(message) => message,
            // A newer client may say more.
            Err(error) => return warn!(%error, "ignored a message"),
        };
        let is_input = matches!(
            message,
            ToHost::Key(..) | ToHost::Button(..) | ToHost::Wheel { .. } | ToHost::Point(..)
        );
        match message {
            ToHost::Hello(_) => {}
            ToHost::Shown(shown) => self.camera.shown(shown),
            ToHost::LeftOut(id) => self.camera.left_out(id),
            ToHost::Refresh(id, refresh) if self.windows.contains_key(&id) => {
                self.camera.set_refresh(id, refresh);
            }
            ToHost::Refresh(..) => {}
            ToHost::Renew { window, cannot } => {
                warn!(window, ?cannot, "the viewer could not decode a window");
                self.camera.renew(window, cannot);
            }
            ToHost::Heard(bytes) => self.sound.heard(bytes),
            ToHost::Key(key, pressed) => {
                if !pressed || self.has_keyboard() {
                    self.input.key(key, pressed);
                }
            }
            ToHost::Locks { caps, num, .. } => {
                if self.has_keyboard() {
                    self.input.locks(caps, num);
                }
            }
            ToHost::KeyboardLayout(number) => {
                self.layout = number;
                self.use_layout();
            }
            ToHost::Point(id, x, y) => self.point(id, x, y),
            ToHost::Push(x, y) => {
                if self.locked.is_some() {
                    Input::push(x.round() as i32, y.round() as i32);
                }
            }
            ToHost::Button(button, pressed) => self.button(button, pressed),
            ToHost::Wheel { down, right } => {
                if self.is_ready_for_pointer() {
                    Input::wheel(down, right);
                }
            }
            ToHost::Focus(focus) => {
                self.focus = focus;
                match focus {
                    Some(id) => self.bring_to_front(id),
                    None => self.input.release(),
                }
            }
            ToHost::Size(wanted) => self.resize(&wanted),
            ToHost::Minimized(id, minimized) => {
                if let Some(it) = self.windows.get(&id) {
                    it.found.set_minimized(minimized);
                }
            }
            ToHost::Close(id) => {
                if let Some(it) = self.windows.get(&id) {
                    it.found.close();
                }
            }
            ToHost::Copied(contents) => {
                if let Some(clipboard) = &self.clipboard
                    && (!contents.is_empty() || clipboard.is_ours())
                {
                    clipboard.announce(&contents);
                }
            }
            ToHost::Paste(content) => {
                let is_theirs = self.has_copied();
                let clipboard = self.clipboard.as_ref().filter(|_| is_theirs);
                self.out
                    .clipboard(clipboard.and_then(|it| it.read(content)));
            }
            // This host never says that it places the windows of the client.
            ToHost::Grab(..)
            | ToHost::Pointer(..)
            | ToHost::Placed { .. }
            | ToHost::Frame(..)
            | ToHost::Screens(_) => {}
        }
        if is_input {
            self.camera.hurry();
        }
    }

    fn resize(&mut self, wanted: &stream::Size) {
        let Some(it) = self.windows.get_mut(&wanted.window) else {
            return;
        };
        let found = &it.found;
        // A game chooses its size itself.
        if found.fixed || found.mode == Mode::Fullscreen {
            return;
        }
        it.wanted = None;
        // Only an app can make itself fullscreen. So this only gives it the size.
        if wanted.mode == Mode::Fullscreen {
            return found.set_size(wanted.size);
        }
        if found.mode == wanted.mode && !it.changing {
            return found.set_size(wanted.size);
        }
        if found.mode != wanted.mode {
            found.set_mode(wanted.mode);
        }
        it.wanted = Some((*wanted, Instant::now()));
    }

    // ---- The keyboard ----

    /// Whether the keys go to an app of the session. Somebody at the PC may have gone to
    /// another window, and then this brings the app back first.
    fn has_keyboard(&mut self) -> bool {
        if window::front().is_some_and(|front| self.apps.have(front)) {
            return true;
        }
        if let Some(focus) = self.focus {
            self.bring_to_front(focus);
        }
        let is_ours = window::front().is_some_and(|front| self.apps.have(front));
        if !is_ours {
            debug!("held back a key, because another program has the keyboard");
        }
        is_ours
    }

    fn bring_to_front(&mut self, id: u32) {
        let Some(it) = self.windows.get(&id) else {
            return;
        };
        let window = it.found.window;
        // A dialog of the window may have the keyboard.
        if window::front().is_none_or(|front| !window::belongs_to(front, window)) {
            window::bring_to_front(window);
        }
        self.use_layout();
    }

    fn use_layout(&mut self) {
        let front = window::front().filter(|front| self.apps.have(*front));
        if let Some(front) = front {
            self.input.use_layout(front, self.layout);
        }
    }

    // ---- The pointer ----

    /// Where a point of a window is on the screen.
    fn on_screen(&self, (id, x, y): (u32, f64, f64)) -> Option<(i32, i32)> {
        let found = &self.windows.get(&id)?.found;
        let inside = found.inside;
        let place = (
            place_in(inside.x, x, inside.width),
            place_in(inside.y, y, inside.height),
        );
        // While the app drags something, the edges are its own.
        let is_free = !self.input.has_button();
        Some(if is_free {
            found.onto_borders(place)
        } else {
            place
        })
    }

    fn point(&mut self, id: u32, x: f64, y: f64) {
        self.pointed = Some((id, x, y));
        if let Some(press) = self.press {
            let far = |a: f64, b: f64| (a - b).abs() >= DRAG;
            if far(x, press.at.0) || far(y, press.at.1) {
                self.press = None;
                self.out.tell(&match press.edge {
                    None => ToClient::Move(press.window),
                    Some(edge) => ToClient::Resize(press.window, edge),
                });
            }
            return;
        }
        if let Some(place) = self.on_screen((id, x, y)) {
            Input::point(self.reach(id, place));
        }
    }

    /// The window can be larger than the screen here, but the pointer cannot leave that, and
    /// a part of it can be below the taskbar, which gets the clicks there. So the window
    /// moves instead.
    fn reach(&self, id: u32, (x, y): (i32, i32)) -> (i32, i32) {
        let is_dragging = self.input.has_button();
        let shown = self.windows.get(&id);
        // A fullscreen app is above the taskbar, and so is a menu.
        let is_above = |found: &Found| found.popup || found.mode == Mode::Fullscreen;
        let room = if is_dragging || shown.is_none_or(|it| is_above(&it.found)) {
            window::screen()
        } else {
            window::room_around((x, y))
        };
        let into = |at: i32, start: i32, length: i32| at.clamp(start, start + length - 1);
        let reached = (into(x, room.x, room.width), into(y, room.y, room.height));
        if reached != (x, y)
            && !is_dragging
            && let Some(Shown { found, .. }) = shown
        {
            let inside = Rectangle {
                x: found.inside.x + reached.0 - x,
                y: found.inside.y + reached.1 - y,
                ..found.inside
            };
            let after = |way: (i32, i32)| (reached.0 + way.0, reached.1 + way.1);
            let is_in_room = |way| {
                let (x, y) = after(way);
                (into(x, room.x, room.width), into(y, room.y, room.height)) == (x, y)
            };
            return after(found.place(inside, is_in_room));
        }
        reached
    }

    /// Whether what is below the pointer belongs to the apps. If another window covers
    /// it, this brings the right one to the front.
    fn is_ready_for_pointer(&mut self) -> bool {
        let Some(pointed) = self.pointed else {
            return false;
        };
        let Some(place) = self.on_screen(pointed) else {
            return false;
        };
        let place = self.reach(pointed.0, place);
        // Somebody at the PC may have moved it.
        Input::point(place);
        if self.apps.have(window::at(place)) {
            return true;
        }
        self.bring_to_front(pointed.0);
        let is_ours = self.apps.have(window::at(place));
        if !is_ours {
            debug!("held back a click, because another program is in the way");
        }
        is_ours
    }

    fn button(&mut self, button: u32, pressed: bool) {
        if !pressed {
            match self.press.take().filter(|_| button == LEFT) {
                Some(press) => self.click_title_bar(press),
                None => self.input.button(button, false),
            }
            return;
        }
        // In a game, the pointer is wherever the game has it.
        if self.locked.is_none() && !self.is_ready_for_pointer() {
            return;
        }
        self.press = (button == LEFT).then(|| self.press_title_bar()).flatten();
        if self.press.is_none() {
            self.input.button(button, true);
        }
    }

    /// If the app draws its title bar, the client's desktop drags the window.
    fn press_title_bar(&mut self) -> Option<Press> {
        let (id, x, y) = self.pointed.filter(|_| self.locked.is_none())?;
        let place = self.on_screen((id, x, y))?;
        let found = &self.windows.get(&id)?.found;
        if found.framed || found.popup {
            return None;
        }
        let edge = match found.part_at(place) {
            HTCAPTION => None,
            HTLEFT => Some(Edge::Left),
            HTRIGHT => Some(Edge::Right),
            HTTOP => Some(Edge::Top),
            HTBOTTOM => Some(Edge::Bottom),
            HTTOPLEFT => Some(Edge::TopLeft),
            HTTOPRIGHT => Some(Edge::TopRight),
            HTBOTTOMLEFT => Some(Edge::BottomLeft),
            HTBOTTOMRIGHT => Some(Edge::BottomRight),
            _ => return None,
        };
        self.bring_to_front(id);
        Some(Press {
            window: id,
            at: (x, y),
            edge,
        })
    }

    /// Some apps begin a drag themselves, wherever the user has pressed. The client's
    /// desktop takes that over, too. Otherwise Windows snaps the window on this screen.
    fn take_drag(&mut self, window: HWND) {
        let Some(id) = self.id_of(window) else { return };
        // Without a button, somebody at the PC drags it. For a change of its size,
        // nobody says which edge it is, and that does not snap to the side.
        if !self.input.has_button() || self.windows[&id].found.popup || cursor::is_for_size() {
            return;
        }
        debug!(id, "takes a drag over from Windows");
        self.input.button(LEFT, false);
        self.out.tell(&ToClient::Move(id));
    }

    /// Two clicks make the window as large as the screen, or small again.
    fn click_title_bar(&mut self, press: Press) {
        let now = Instant::now();
        let before = self.clicked.replace((press.window, now));
        let is_second =
            before.is_some_and(|(id, at)| id == press.window && now - at < DOUBLE_CLICK);
        if is_second && press.edge.is_none() {
            self.clicked = None;
            if let Some(Shown { found, .. }) = self.windows.get(&press.window)
                && !found.fixed
            {
                found.set_mode(match found.mode {
                    Mode::Normal => Mode::Maximized,
                    Mode::Maximized | Mode::Fullscreen => Mode::Normal,
                });
            }
        }
    }

    // ---- The clipboard ----

    /// Whether an app of the session has copied what is there. What others copy is
    /// private.
    fn has_copied(&mut self) -> bool {
        // SAFETY: takes no pointers.
        let owner = unsafe { GetClipboardOwner() };
        owner.is_ok_and(|owner| self.apps.have(owner))
    }

    fn tell_copied(&mut self) {
        if self.has_copied()
            && let Some(clipboard) = &self.clipboard
        {
            self.out.tell(&ToClient::Copied(clipboard.contents()));
        }
    }

    /// An app pastes what the client has, and waits.
    fn render(&mut self, format: u32) {
        let Some(content) = clipboard::content_of(format) else {
            return;
        };
        self.out.tell(&ToClient::Paste(content));
        match self.pipe.pasted(PASTING) {
            Some(data) => Clipboard::render(format, &data),
            None => debug!("the client has nothing to paste"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_point_stays_in_its_window() {
        assert_eq!(place_in(100, 5.7, 50), 105);
        assert_eq!(place_in(100, -3.0, 50), 100);
        assert_eq!(place_in(100, 1e300, 50), 149);
        // Minimized, and never seen before.
        assert_eq!(place_in(-32_000, 5.0, 0), -32_000);
    }
}
