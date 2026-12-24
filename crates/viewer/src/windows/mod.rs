//! A Windows desktop.
//!
//! Every window of the host is one of Windows' own, so moving, snapping and the taskbar
//! work as with any other program. Windows draws them larger on a screen that is scaled,
//! as it does for all programs that do not do it themselves.

mod native;
mod sound;

use std::{
    cell::RefCell,
    collections::{BTreeMap, VecDeque},
    fs::File,
    io,
    os::windows::io::AsHandle,
    sync::mpsc::RecvTimeoutError,
    time::{Duration, Instant},
};

use anyhow::Context;
use roamer_protocol::{
    lanes::Message,
    stream::{self, Area, Content, Edge, Hello, Mode, Picture, ToHost},
};
use roamer_windows_desktop::{clipboard::Clipboard, h264};
use tracing::{debug, warn};

use self::native::{Helper, Pointer, Spec};
pub use self::sound::Playing;
use crate::{
    contents::Contents,
    host::{Host, Replies},
    session::{Asked, Desktop, Showing, Wanted, announce, toplevel_of},
    speakers::Speakers,
    video::{Colors, Picture as Decoded},
};

/// How long an app may wait here for what it pastes.
const PASTING: Duration = Duration::from_secs(5);
/// How long the host may take to draw another size, before a window gets the size of
/// what is in it.
const SETTLING: Duration = Duration::from_secs(2);

pub struct Decoder(h264::Decoder);

impl Decoder {
    pub fn new() -> Option<Self> {
        h264::Decoder::new().map(Self)
    }

    pub fn decode(&mut self, data: &[u8]) -> Option<Decoded<'_>> {
        let picture = self.0.decode(data)?;
        let [brightness, colors] = picture.planes.map(|plane| (plane, picture.stride));
        Some(Decoded {
            size: picture.size,
            brightness,
            colors: Colors::Mixed(colors),
        })
    }
}

/// What has happened. The numbers of the windows are those of the host.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Event {
    /// The host has said something, or has left.
    Host,
    /// Look again at what had to wait.
    Again,
    /// Somebody has copied something.
    Copied,
    /// Windows has lost what was in the window.
    Exposed(u32),
    /// The window that has the keyboard. Nothing if it is another program's.
    Active(Option<u32>),
    Sized(u32),
    /// The user has begun or ended to move or resize it.
    Dragged(u32, bool),
    Close(u32),
    Point(u32, f64, f64),
    /// How far the mouse has moved, while a game has the pointer.
    Push(f64, f64),
    Button(u32, bool),
    /// Something else hears of the pointer now.
    LostPointer,
    /// Down and right.
    Wheel(i32, i32),
    Key(u32, bool),
    KeyboardLayout,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Minimized,
    Shown(Mode),
}

pub struct Window {
    since: Instant,
    known: Option<stream::Window>,
    contents: Contents,
    /// Its contents have another size than before.
    is_resized: bool,
    local: Option<native::Window>,
    wanted: Wanted,
    asked: Asked,
    dragged: bool,
    minimized: bool,
    /// When the size of the window counts no more, but that of its contents.
    settles: Option<Instant>,
}

impl Showing for Window {
    fn new(since: Instant) -> Self {
        Self {
            since,
            known: None,
            contents: Contents::default(),
            is_resized: false,
            local: None,
            wanted: Wanted::default(),
            asked: Asked::default(),
            dragged: false,
            minimized: false,
            settles: None,
        }
    }

    fn since(&self) -> Instant {
        self.since
    }

    fn known(&self) -> Option<&stream::Window> {
        self.known.as_ref()
    }

    fn take(&mut self, picture: &Picture, data: &[u8]) -> bool {
        let before = self.contents.size;
        let is_new = self.contents.take(picture, data);
        self.is_resized |= self.contents.size != before;
        is_new
    }
}

impl Window {
    fn size(&self) -> (i32, i32) {
        let (width, height) = self.contents.size;
        (width as i32, height as i32)
    }

    fn owner(&self) -> Option<u32> {
        self.known.as_ref()?.owner
    }

    /// Gives the window the size of what is in it, unless the user or Windows has chosen
    /// the size.
    fn fit(&self) {
        let is_free = self.wanted.mode == Mode::Normal && !self.wanted.snapped;
        if let Some(local) = &self.local
            && is_free
            && !self.dragged
            && !self.minimized
            && local.size() != self.size()
        {
            local.resize(self.size());
        }
    }
}

struct App {
    host: Host,
    /// What came from the host while an app waited for something else.
    early: VecDeque<(Message, Instant)>,
    helper: Helper,
    windows: BTreeMap<u32, Window>,
    speakers: Speakers,
    announced: bool,
    clipboard: Option<Clipboard>,
    /// Answers of the host that nobody waits for any more.
    late: usize,
    /// The window that has the keyboard, which is never a popup.
    focus: Option<u32>,
    told_focus: Option<u32>,
    keys: Vec<u32>,
    buttons: Vec<u32>,
    locks: Option<(bool, bool)>,
    at: Option<(u32, f64, f64)>,
    /// The window whose game wants the pointer, and whether it has it.
    locked: Option<u32>,
    is_locked: bool,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    static EVENTS: RefCell<VecDeque<Event>> = const { RefCell::new(VecDeque::new()) };
}

/// Whether this desktop can show the windows.
pub fn check() -> anyhow::Result<()> {
    Helper::new().map(drop).context("there is no desktop")
}

/// Shows the windows until the host ends the connection.
pub fn show(app: String) -> anyhow::Result<()> {
    native::name_program(&app);
    let helper = Helper::new().context("there is no desktop")?;
    let from: File = io::stdin().as_handle().try_clone_to_owned()?.into();
    let to: File = io::stdout().as_handle().try_clone_to_owned()?.into();
    let host = Host::on(from, to, move || helper.wake())?;
    let clipboard = Clipboard::of(helper.0);
    let clipboard = clipboard.inspect_err(|error| warn!(%error, "there is no clipboard"));
    let mut app = App {
        host,
        early: VecDeque::new(),
        helper,
        windows: BTreeMap::new(),
        speakers: Speakers::default(),
        announced: false,
        clipboard: clipboard.ok(),
        late: 0,
        focus: None,
        told_focus: None,
        keys: Vec::new(),
        buttons: Vec::new(),
        locks: None,
        at: None,
        locked: None,
        is_locked: false,
    };
    let (width, height) = native::screen();
    let short = |length: i32| u16::try_from(length).unwrap_or(u16::MAX);
    let hello = Hello {
        desktop: (short(width), short(height)),
        keymap: None,
        keyboard_layout: native::keyboard_layout(),
        frames: true,
        video: false,
    };
    let has_clipboard = app.clipboard.is_some();
    app.hello(hello, has_clipboard);
    app.tell_copied();
    APP.set(Some(app));
    let ended = native::run();
    // Windows calls the procedure of the windows while they go.
    drop(APP.take());
    ended.context("lost the desktop")
}

/// Does what follows from an event, now or once the one before is done.
fn happened(event: Event) {
    EVENTS.with_borrow_mut(|events| events.push_back(event));
    APP.with(|app| {
        // Otherwise this comes from the middle of the loop below.
        let Ok(mut app) = app.try_borrow_mut() else {
            return;
        };
        let Some(app) = app.as_mut() else { return };
        while let Some(event) = EVENTS.with_borrow_mut(VecDeque::pop_front) {
            app.follow_event(event);
        }
        app.settle();
    });
}

/// An app of this computer pastes what the host has, and waits.
fn render(format: u32) {
    APP.with(|app| {
        if let Ok(mut app) = app.try_borrow_mut()
            && let Some(app) = app.as_mut()
        {
            app.render(format);
        }
    });
}

impl App {
    fn follow_event(&mut self, event: Event) {
        match event {
            Event::Host => self.listen(),
            Event::Again => {}
            Event::Copied => self.tell_copied(),
            Event::Exposed(id) => self.draw_all(id),
            Event::Active(window) => self.activate(window),
            Event::Sized(id) => self.sized(id),
            Event::Dragged(id, dragged) => {
                if let Some(window) = self.windows.get_mut(&id) {
                    window.dragged = dragged;
                    window.settles = (!dragged).then(|| Instant::now() + SETTLING);
                }
                self.sized(id);
            }
            Event::Close(id) => self.tell(&ToHost::Close(id)),
            Event::Point(id, x, y) => {
                if !self.is_locked && self.at.replace((id, x, y)) != Some((id, x, y)) {
                    self.tell(&ToHost::Point(id, x, y));
                }
            }
            Event::Push(x, y) => {
                if self.is_locked {
                    self.tell(&ToHost::Push(x, y));
                }
            }
            Event::Button(code, pressed) => {
                self.tell_focus();
                self.buttons.retain(|button| *button != code);
                if pressed {
                    self.buttons.push(code);
                }
                self.tell(&ToHost::Button(code, pressed));
                if self.buttons.is_empty() {
                    native::release_pointer();
                }
            }
            Event::LostPointer => self.release_buttons(),
            Event::Wheel(down, right) => self.tell(&ToHost::Wheel { down, right }),
            Event::Key(code, pressed) => {
                self.tell_focus();
                self.keys.retain(|key| *key != code);
                if pressed {
                    self.keys.push(code);
                }
                self.tell(&ToHost::Key(code, pressed));
                self.tell_locks();
            }
            Event::KeyboardLayout => {
                self.tell(&ToHost::KeyboardLayout(native::keyboard_layout()));
                // The host has forgotten them with the old layout.
                self.locks = None;
                self.tell_locks();
            }
        }
    }

    fn tell(&self, message: &ToHost) {
        self.host.replies.tell(message);
    }

    fn listen(&mut self) {
        while let Some((message, arrived)) = self.early.pop_front() {
            self.message(message, arrived);
        }
        loop {
            match self.host.messages.try_recv() {
                Ok((message, arrived)) => self.message(message, arrived),
                Err(std::sync::mpsc::TryRecvError::Empty) => return,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => return native::stop(),
            }
        }
    }

    // ---- The keyboard and the pointer ----

    fn activate(&mut self, window: Option<u32>) {
        self.focus = window;
        if window.is_none() {
            self.release_buttons();
            for key in std::mem::take(&mut self.keys) {
                self.tell(&ToHost::Key(key, false));
            }
        } else {
            self.tell_locks();
        }
        self.hold_pointer();
    }

    fn release_buttons(&mut self) {
        for button in std::mem::take(&mut self.buttons) {
            self.tell(&ToHost::Button(button, false));
        }
    }

    fn tell_locks(&mut self) {
        let locks = native::locks();
        if self.locks.replace(locks) != Some(locks) {
            let (caps, num) = locks;
            let layout = 0;
            self.tell(&ToHost::Locks { caps, num, layout });
        }
    }

    fn tell_focus(&mut self) {
        let focus = self.focus;
        if focus == self.told_focus {
            return;
        }
        let is_minimized = |id| {
            let known = self.windows.get(&id).and_then(Window::known);
            known.is_some_and(|known| known.minimized)
        };
        if let Some(id) = focus.filter(|id| is_minimized(*id)) {
            self.tell(&ToHost::Minimized(id, false));
        }
        self.tell(&ToHost::Focus(focus));
        self.told_focus = focus;
    }

    /// Gives the pointer to the game that wants it, while that has the keyboard.
    fn hold_pointer(&mut self) {
        let wanted = self.locked.filter(|locked| self.focus == Some(*locked));
        let window = wanted.and_then(|wanted| self.windows.get(&wanted)?.local.as_ref());
        match window {
            Some(window) => window.hold_pointer(),
            None if self.is_locked => native::let_go_of_pointer(),
            None => {}
        }
        self.is_locked = window.is_some();
    }

    // ---- The clipboard ----

    fn tell_copied(&self) {
        if let Some(clipboard) = self.clipboard.as_ref().filter(|it| !it.is_ours()) {
            self.tell(&ToHost::Copied(clipboard.contents()));
        }
    }

    fn render(&mut self, format: u32) {
        let Some(content) = roamer_windows_desktop::clipboard::content_of(format) else {
            return;
        };
        self.tell(&ToHost::Paste(content));
        let until = Instant::now() + PASTING;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            match self.host.messages.recv_timeout(left) {
                Ok(((stream::CLIPBOARD, _), _)) if self.late > 0 => self.late -= 1,
                Ok(((stream::CLIPBOARD, answer), _)) => {
                    match answer.split_first() {
                        Some((1, data)) => Clipboard::render(format, data),
                        _ => debug!("the host has nothing to paste"),
                    }
                    break;
                }
                Ok(other) => self.early.push_back(other),
                Err(RecvTimeoutError::Timeout) => {
                    warn!("the host is too slow with what is pasted");
                    self.late += 1;
                    break;
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        self.helper.wake();
    }

    // ---- The windows ----

    /// The window that a popup hangs on. Some X11 apps do not say which it is.
    fn owner(&self, id: u32) -> Option<&Window> {
        let owner = self.windows.get(&id)?.owner().or(self.focus);
        self.windows.get(&owner.filter(|owner| *owner != id)?)
    }

    /// Where a popup belongs on the screen, with all of it to be seen.
    fn place_of_popup(&self, id: u32) -> Option<(i32, i32)> {
        let (window, owner) = (self.windows.get(&id)?, self.owner(id)?);
        let start = owner.local.as_ref()?.place();
        let (at, from) = (window.known.as_ref()?.place, owner.known.as_ref()?.place);
        let place = (start.0 + at.0 - from.0, start.1 + at.1 - from.1);
        Some(inside(place, window.size()))
    }

    /// In the middle of its owner, as Windows does it with dialogs.
    fn place_of_dialog(owner: &Window, size: (i32, i32)) -> Option<(i32, i32)> {
        let local = owner.local.as_ref()?;
        let (at, room) = (local.place(), local.size());
        let place = (at.0 + (room.0 - size.0) / 2, at.1 + (room.1 - size.1) / 2);
        Some(inside(place, size))
    }

    fn sized(&mut self, id: u32) {
        let Some(window) = self.windows.get_mut(&id) else {
            return;
        };
        let Some(local) = &window.local else { return };
        let is_minimized = match local.state() {
            State::Minimized => true,
            State::Shown(mode) => {
                window.wanted = Wanted {
                    size: local.size(),
                    mode,
                    snapped: mode == Mode::Normal && local.is_snapped(),
                };
                false
            }
        };
        if std::mem::replace(&mut window.minimized, is_minimized) != is_minimized {
            self.host.replies.tell(&ToHost::Minimized(id, is_minimized));
        }
        if self.is_locked && self.locked == Some(id) {
            self.hold_pointer();
        }
    }

    fn draw_all(&self, id: u32) {
        if let Some(window) = self.windows.get(&id)
            && let Some(local) = &window.local
        {
            let (width, height) = window.size();
            let whole = [0, 0, width as u16, height as u16];
            local.draw(&window.contents.pixels, window.size(), &[whole]);
            local.fill_around(window.size());
        }
    }

    /// Does what waits for the end of the events.
    fn settle(&mut self) {
        self.tell_focus();
        let mut next: Option<Duration> = None;
        for (id, window) in &mut self.windows {
            let Some(known) = window.known.as_ref().filter(|known| !known.popup) else {
                continue;
            };
            let now = (window.size(), known.mode);
            if window.local.is_none() || window.minimized {
                continue;
            }
            let again = window
                .asked
                .ask(*id, window.wanted, now, &self.host.replies);
            let settles = window
                .settles
                .map(|at| at.saturating_duration_since(Instant::now()));
            if settles == Some(Duration::ZERO) {
                window.settles = None;
                window.fit();
            }
            let settles = settles.filter(|left| !left.is_zero());
            next = next.into_iter().chain(again).chain(settles).min();
        }
        if let Some(next) = next {
            self.helper.wake_after(next);
        }
    }
}

/// Moves something, so that all of it is on one screen.
fn inside((x, y): (i32, i32), (width, height): (i32, i32)) -> (i32, i32) {
    let [left, top, right, bottom] = native::room_near((x, y), (width, height));
    let fit = |at: i32, length: i32, start: i32, end: i32| at.min(end - length).max(start);
    (fit(x, width, left, right), fit(y, height, top, bottom))
}

impl Desktop for App {
    type Window = Window;

    fn replies(&self) -> &Replies {
        &self.host.replies
    }

    fn speakers(&mut self) -> &mut Speakers {
        &mut self.speakers
    }

    fn windows(&mut self) -> &mut BTreeMap<u32, Window> {
        &mut self.windows
    }

    fn know(&mut self, new: stream::Window) {
        let id = new.id;
        let window = self.windows.entry(id);
        let window = window.or_insert_with(|| Window::new(Instant::now()));
        let old = window.known.replace(new.clone());
        self.show(id);
        let place = new.popup.then(|| self.place_of_popup(id)).flatten();
        let Some(window) = self.windows.get_mut(&id) else {
            return;
        };
        let (Some(old), Some(local)) = (old, &mut window.local) else {
            return;
        };
        if new.popup {
            if let Some(place) = place.filter(|_| old.place != new.place) {
                local.move_to(place);
            }
            return;
        }
        if old.title != new.title {
            local.set_title(&new.title);
        }
        if (old.min, old.max) != (new.min, new.max) {
            local.set_limits(new.min, new.max);
        }
        if old.framed != new.framed {
            local.set_framed(new.framed);
        }
        if !old.minimized && new.minimized {
            local.minimize();
        }
        // Otherwise the host only follows the desktop.
        if old.mode != new.mode && window.wanted.mode != new.mode {
            local.set_mode(new.mode);
        }
    }

    fn show(&mut self, id: u32) {
        let Some(window) = self.windows.get(&id) else {
            return;
        };
        let Some(known) = &window.known else { return };
        if window.local.is_some() || window.contents.pixels.is_empty() {
            return;
        }
        let size = window.size();
        let (place, owner) = if known.popup {
            let Some(place) = self.place_of_popup(id) else {
                return debug!(id, "a popup waits for its window");
            };
            let owner = toplevel_of(&self.windows, id);
            let owner = if owner == id { self.focus } else { Some(owner) };
            (Some(place), owner)
        } else {
            let owner = known.owner.filter(|owner| *owner != id);
            let of = owner.and_then(|owner| self.windows.get(&owner));
            (of.and_then(|of| Self::place_of_dialog(of, size)), owner)
        };
        let owner = owner.and_then(|owner| self.windows.get(&owner)?.local.as_ref());
        let made = native::Window::new(&Spec {
            id,
            title: &known.title,
            popup: known.popup,
            framed: known.framed,
            min: known.min,
            max: known.max,
            owner,
            place,
            size,
        });
        let mut local = match made {
            Ok(local) => local,
            Err(error) => return warn!(%error, "could not make a window"),
        };
        debug!(id, popup = known.popup, "a new window");
        let mode = known.mode;
        if mode != Mode::Normal {
            local.set_mode(mode);
        }
        let window = self.windows.get_mut(&id).expect("it is there");
        window.is_resized = false;
        window.wanted = Wanted::default();
        window.local.insert(local).show();
        self.draw_all(id);
        announce(&mut self.announced);
        // Their pictures may have come first.
        let of_this = |window: &Window| window.owner() == Some(id) && window.local.is_none();
        let waiting = self.windows.iter().filter(|(_, window)| of_this(window));
        let waiting: Vec<_> = waiting.map(|(id, _)| *id).collect();
        for id in waiting {
            self.show(id);
        }
    }

    fn hide(&mut self, id: u32) {
        if self.windows.get(&id).is_none_or(|it| it.local.is_none()) {
            return;
        }
        // Windows takes away what belongs to a window with it.
        let of_this = |window: &Window| window.local.is_some() && window.owner() == Some(id);
        let owned = self.windows.iter().filter(|(_, window)| of_this(window));
        let owned: Vec<_> = owned.map(|(id, _)| *id).collect();
        for owned in &owned {
            self.hide(*owned);
        }
        if let Some(window) = self.windows.get_mut(&id) {
            window.local = None;
        }
        self.focus.take_if(|focus| *focus == id);
        if self.locked == Some(id) {
            self.hold_pointer();
        }
        for owned in owned {
            // A dialog can outlive its window, but a menu cannot.
            let known = self.windows.get(&owned).and_then(Window::known);
            if known.is_some_and(|known| !known.popup) {
                self.show(owned);
            }
        }
    }

    fn draw(&mut self, id: u32, areas: &[Area]) {
        let Some(window) = self.windows.get_mut(&id) else {
            return;
        };
        if std::mem::take(&mut window.is_resized) && !window.asked.is(window.size()) {
            window.fit();
        }
        if let Some(local) = &window.local {
            local.draw(&window.contents.pixels, window.size(), areas);
        }
    }

    fn start_move(&mut self, id: u32) {
        self.start_drag(id, None);
    }

    fn start_resize(&mut self, id: u32, edge: Edge) {
        self.start_drag(id, Some(edge));
    }

    fn lock(&mut self, window: Option<u32>) {
        self.locked = window;
        self.hold_pointer();
    }

    fn take_cursor(&mut self, message: &[u8]) {
        let pointer = message.split_first_chunk::<8>().map(|(header, pixels)| {
            let number = |at: usize| u16::from_le_bytes([header[at], header[at + 1]]);
            let size = (number(0).into(), number(2).into());
            match size {
                (0, _) | (_, 0) => Some(Pointer::HIDDEN),
                size => Pointer::drawn(size, (number(4).into(), number(6).into()), pixels),
            }
        });
        pointer.flatten().unwrap_or(Pointer::DEFAULT).set();
    }

    fn copied_there(&mut self, contents: Vec<Content>) {
        debug!(?contents, "copied on the host");
        if let Some(clipboard) = &self.clipboard
            && (!contents.is_empty() || clipboard.is_ours())
        {
            clipboard.announce(&contents);
        }
    }

    fn paste_there(&mut self, content: Content) {
        let clipboard = self.clipboard.as_ref().filter(|it| !it.is_ours());
        let data = clipboard.and_then(|clipboard| clipboard.read(content));
        self.host.replies.clipboard(data);
    }

    fn pasted_here(&mut self, _: Vec<u8>) {
        // Whoever asked for it has given up.
        self.late = self.late.saturating_sub(1);
    }
}

impl App {
    fn start_drag(&mut self, id: u32, edge: Option<Edge>) {
        const LEFT: u32 = 0x110;
        // The user may have let go already.
        if self.buttons.contains(&LEFT)
            && let Some(window) = self.windows.get(&id)
            && let Some(local) = &window.local
        {
            local.start_drag(edge);
            // Windows has the pointer from here on, and never says that the button is up.
            self.release_buttons();
        }
    }
}
