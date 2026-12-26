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
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::Context;
use roamer_protocol::{
    icon::{self, Icon},
    pipe::{Gone, Out, Pipe},
    stream::{self, Area, Content, Edge, FRAME_COLOR, FRAME_WIDTH, Hello, Mode, Screen, ToHost},
    video::Codec,
};
use roamer_windows_desktop::{clipboard::Clipboard, screen::Refresh, video};
use tracing::{debug, warn};

use self::native::{Helper, Pointer, Refreshes, Spec};
pub use self::sound::Playing;
use crate::{
    contents::{Canvas, lock},
    decoders::{Place, decoders},
    decoding::{Decoding, Made},
    pacing::Pacing,
    session::{Asked, Desktop, Showing, Wanted, announce, toplevel_of},
    speakers::Speakers,
    video::{Broken, Colors, Decode, Picture as Decoded},
};

/// How long an app may wait here for what it pastes.
const PASTING: Duration = Duration::from_secs(5);
/// How long the host may take to draw another size, before a window gets the size of
/// what is in it.
const SETTLING: Duration = Duration::from_secs(2);
/// The left button, for Linux.
const LEFT: u32 = 0x110;
/// No screen is larger.
const LARGEST: i32 = 16384;

pub struct Decoder {
    it: video::Decoder,
    codec: Codec,
    place: Place,
}

impl Decoder {
    pub fn new(codec: Codec, place: Place, size: (u16, u16)) -> Option<Self> {
        let it = video::Decoder::new(codec, place == Place::Gpu, size)?;
        Some(Self { it, codec, place })
    }
}

impl Decode for Decoder {
    fn decode(&mut self, data: &[u8]) -> Result<Option<Decoded<'_>>, Broken> {
        let Some(picture) = self.it.decode(data).map_err(|_| Broken)? else {
            return Ok(None);
        };
        let [brightness, colors] = picture.planes.map(|plane| (plane, picture.stride));
        Ok(Some(Decoded {
            size: picture.size,
            brightness,
            colors: Colors::Mixed(colors),
        }))
    }

    fn name(&self) -> String {
        match self.place {
            Place::Gpu => format!("{} on the graphics card, with Direct3D", self.codec),
            Place::Cpu => format!("{} on the CPU", self.codec),
        }
    }
}

/// What has happened. The numbers of the windows are those of the host.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Event {
    /// The host has said something, or has left.
    Host,
    /// Look again at what had to wait.
    Again,
    /// The screen has shown what was drawn. See [`Refreshes::ask`].
    Refreshed(usize),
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
    /// The left button went down on the title bar, here in the window.
    Grab(u32, f64, f64),
    /// The monitors may have changed.
    Screens,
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

/// The pixels of a whole window, and the areas that are new.
type Waiting = (Vec<u8>, Vec<Area>);

pub struct Window {
    since: Instant,
    known: Option<stream::Window>,
    /// The size of what is in it.
    contents: (usize, usize),
    /// Without a picture, it has that of Roamer.
    icon: Icon,
    canvas: Arc<Mutex<Canvas>>,
    pacing: Pacing<Waiting>,
    /// What the screen shows next. See [`Refreshes::ask`].
    refresh: usize,
    /// What the host knows of its screen, in thousandths of a Hz. See [`ToHost::Refresh`].
    rate: u32,
    /// Its contents have another size than before.
    is_resized: bool,
    local: Option<native::Window>,
    wanted: Wanted,
    asked: Asked,
    dragged: bool,
    minimized: bool,
    /// When the size of the window counts no more, but that of its contents.
    settles: Option<Instant>,
    /// What the host knows of the frame. See [`ToHost::Frame`].
    frame: [i32; 4],
    /// It goes to the place that the host says next, even if that is no other than before.
    obeys: bool,
}

impl Showing for Window {
    fn new(since: Instant) -> Self {
        Self {
            since,
            known: None,
            contents: (0, 0),
            icon: Icon::default(),
            canvas: Arc::default(),
            pacing: Pacing::default(),
            refresh: 0,
            rate: 0,
            is_resized: false,
            local: None,
            wanted: Wanted::default(),
            asked: Asked::default(),
            dragged: false,
            minimized: false,
            settles: None,
            frame: [0; 4],
            obeys: false,
        }
    }

    fn since(&self) -> Instant {
        self.since
    }

    fn known(&self) -> Option<&stream::Window> {
        self.known.as_ref()
    }

    fn take(&mut self, made: Made) -> Vec<Area> {
        self.canvas = made.canvas;
        if std::mem::replace(&mut self.contents, made.size) != made.size {
            self.is_resized = true;
            self.pacing.clear();
        }
        made.new
    }
}

impl Window {
    fn size(&self) -> (i32, i32) {
        let (width, height) = self.contents;
        (width as i32, height as i32)
    }

    fn draw(&self, areas: &[Area]) {
        let canvas = lock(&self.canvas);
        // Otherwise it already has another size, and will be drawn with it soon.
        if let Some(local) = &self.local
            && canvas.size == self.contents
        {
            local.draw(&canvas.pixels, self.size(), areas);
        }
    }

    fn draw_waiting(&self, (pixels, areas): &Waiting) {
        if let Some(local) = &self.local {
            local.draw(pixels, self.size(), areas);
        }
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
    host: Pipe,
    helper: Helper,
    windows: BTreeMap<u32, Window>,
    icons: icon::Reader,
    speakers: Speakers,
    decoding: Decoding,
    refreshes: Refreshes,
    rates: Refresh,
    announced: bool,
    clipboard: Option<Clipboard>,
    /// The window that has the keyboard, which is never a popup.
    focus: Option<u32>,
    told_focus: Option<u32>,
    keys: Vec<u32>,
    buttons: Vec<u32>,
    /// Where the pointer was when the left button went down.
    pressed: (i32, i32),
    locks: Option<(bool, bool)>,
    at: Option<(u32, f64, f64)>,
    /// The window whose game wants the pointer, and whether it has it.
    locked: Option<u32>,
    is_locked: bool,
    /// The host decides where the windows are. See [`stream::ToClient::Places`].
    is_placed_by_host: bool,
    screens: Vec<Screen>,
    /// The window that the user drags, where the pointer is in it, and whether it still
    /// follows that. Until the host says that the drag is over, it does not count where the
    /// host has the window.
    held: Option<(u32, i32, i32)>,
    follows: bool,
    /// Shows where that window would go.
    preview: Option<native::Window>,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    static EVENTS: RefCell<VecDeque<Event>> = const { RefCell::new(VecDeque::new()) };
}

/// Whether this desktop can show the windows.
pub fn check() -> anyhow::Result<()> {
    Helper::new().context("there is no desktop")?;
    let decoder = Decoder::new(Codec::H264, Place::Cpu, (64, 64)).map(drop);
    decoder.context("it shows apps as video, which needs the Media Feature Pack of Windows")
}

/// Shows the windows until the host ends the connection.
pub fn show(app: String) -> anyhow::Result<()> {
    native::name_program(&app);
    let helper = Helper::new().context("there is no desktop")?;
    let from: File = io::stdin().as_handle().try_clone_to_owned()?.into();
    let to: File = io::stdout().as_handle().try_clone_to_owned()?.into();
    let host = Pipe::on(from, to, move || helper.wake())?;
    let clipboard = Clipboard::of(helper.0);
    let clipboard = clipboard.inspect_err(|error| warn!(%error, "there is no clipboard"));
    let mut app = App {
        host,
        helper,
        windows: BTreeMap::new(),
        icons: icon::Reader::default(),
        speakers: Speakers::default(),
        decoding: Decoding::new(move || helper.wake())?,
        refreshes: Refreshes::new(helper)?,
        rates: Refresh::default(),
        announced: false,
        clipboard: clipboard.ok(),
        focus: None,
        told_focus: None,
        keys: Vec::new(),
        buttons: Vec::new(),
        pressed: (0, 0),
        locks: None,
        at: None,
        locked: None,
        is_locked: false,
        is_placed_by_host: false,
        screens: native::screens(),
        held: None,
        follows: false,
        preview: None,
    };
    let (width, height) = native::screen();
    let short = |length: i32| u16::try_from(length).unwrap_or(u16::MAX);
    let refresh = native::fastest();
    let hello = Hello {
        desktop: (short(width), short(height)),
        refresh,
        keymap: None,
        keyboard_layout: native::keyboard_layout(),
        frames: true,
        screens: app.screens.clone(),
        decoders: decoders().told(refresh),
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
            Event::Refreshed(number) => self.refreshed(number),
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
            Event::Point(..) if self.follows => self.follow_pointer(native::pointer_then()),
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
                    if code == LEFT {
                        self.pressed = native::pointer_then();
                    }
                }
                self.tell(&ToHost::Button(code, pressed));
                self.follows &= self.buttons.contains(&LEFT);
                if self.buttons.is_empty() {
                    native::release_pointer();
                }
            }
            Event::LostPointer => self.release_buttons(),
            Event::Grab(id, x, y) => {
                self.tell_focus();
                self.buttons.push(LEFT);
                self.tell(&ToHost::Grab(id, x, y));
            }
            Event::Screens => {
                let screens = native::screens();
                if self.is_placed_by_host && self.screens != screens {
                    self.tell(&ToHost::Screens(screens.clone()));
                    self.screens = screens;
                }
            }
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
        self.host.out.tell(message);
    }

    fn listen(&mut self) {
        loop {
            match self.host.message() {
                Ok(Some((message, arrived))) => self.message(message, arrived),
                Ok(None) => break,
                Err(Gone) => return native::stop(),
            }
        }
        self.show_pictures();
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
        self.follows = false;
        for button in std::mem::take(&mut self.buttons) {
            self.tell(&ToHost::Button(button, false));
        }
    }

    /// Moves the window that the user drags, and tells the host where the pointer is.
    fn follow_pointer(&mut self, (x, y): (i32, i32)) {
        let Some((id, left, top)) = self.held else {
            return;
        };
        let at = (x - left, y - top);
        let window = self.windows.get(&id).and_then(|it| it.local.as_ref());
        let Some(window) = window.filter(|window| window.place() != at) else {
            return;
        };
        window.move_contents_to(at);
        let start = native::origin();
        self.tell(&ToHost::Pointer(x - start.0, y - start.1));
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
        match self.host.pasted(PASTING) {
            Some(data) => Clipboard::render(format, &data),
            None => debug!("the host has nothing to paste"),
        }
        // Something else may have come meanwhile.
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
            self.host.out.tell(&ToHost::Minimized(id, is_minimized));
        }
        if self.is_locked && self.locked == Some(id) {
            self.hold_pointer();
        }
    }

    fn refreshed(&mut self, number: usize) {
        let now = Instant::now();
        for window in self.windows.values_mut() {
            if window.refresh <= number
                && let Some(waited) = window.pacing.refreshed(now)
            {
                window.draw_waiting(&waited);
                window.refresh = self.refreshes.ask();
            }
        }
    }

    fn draw_all(&self, id: u32) {
        if let Some(window) = self.windows.get(&id)
            && let Some(local) = &window.local
        {
            let (width, height) = window.size();
            let whole = [0, 0, width as u16, height as u16];
            window.draw(&[whole]);
            local.fill_around(window.size());
        }
    }

    /// Does what waits for the end of the events.
    fn settle(&mut self) {
        self.tell_focus();
        let held = self.held.map(|(id, ..)| id);
        let mut next: Option<Duration> = None;
        for (id, window) in &mut self.windows {
            if let Some(local) = &window.local {
                let rate = local.refresh(&mut self.rates);
                if std::mem::replace(&mut window.rate, rate) != rate {
                    window.pacing.set_refresh(rate);
                    self.host.out.tell(&ToHost::Refresh(*id, rate));
                }
            }
            let Some(known) = window.known.as_mut().filter(|known| !known.popup) else {
                continue;
            };
            let (width, height) = window.contents;
            let now = ((width as i32, height as i32), known.mode);
            let Some(local) = window.local.as_ref().filter(|_| !window.minimized) else {
                continue;
            };
            let again = window.asked.ask(*id, window.wanted, now, &self.host.out);
            let is_free = (known.mode, window.wanted.mode) == (Mode::Normal, Mode::Normal)
                && !(window.dragged || window.obeys || held == Some(*id));
            if self.is_placed_by_host && is_free && again.is_none() {
                let frame = local.frame();
                if std::mem::replace(&mut window.frame, frame) != frame {
                    self.host.out.tell(&ToHost::Frame(*id, frame));
                }
                let (start, place) = (native::origin(), local.place());
                let at = (place.0 - start.0, place.1 - start.1);
                let from = std::mem::replace(&mut known.place, at);
                if from != at {
                    let window = *id;
                    self.host.out.tell(&ToHost::Placed { window, from, at });
                }
            }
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

/// From a place of the host to one of Windows.
fn from_origin((x, y): (i32, i32)) -> (i32, i32) {
    let (left, top) = native::origin();
    (x + left, y + top)
}

/// The picture of a frame with nothing in it.
fn hollow((width, height): (i32, i32)) -> Vec<u8> {
    let is_edge = |at: i32, length: i32| at < FRAME_WIDTH || at >= length - FRAME_WIDTH;
    let row = |y: i32| {
        (0..width).flat_map(move |x| match is_edge(x, width) || is_edge(y, height) {
            true => FRAME_COLOR,
            false => [0; 4],
        })
    };
    (0..height).flat_map(row).collect()
}

/// Moves something, so that all of it is on one screen.
fn inside((x, y): (i32, i32), (width, height): (i32, i32)) -> (i32, i32) {
    let [left, top, right, bottom] = native::room_near((x, y), (width, height));
    let fit = |at: i32, length: i32, start: i32, end: i32| at.min(end - length).max(start);
    (fit(x, width, left, right), fit(y, height, top, bottom))
}

impl Desktop for App {
    type Window = Window;

    fn replies(&self) -> &Out {
        &self.host.out
    }

    fn speakers(&mut self) -> &mut Speakers {
        &mut self.speakers
    }

    fn decoding(&self) -> &Decoding {
        &self.decoding
    }

    fn windows(&mut self) -> &mut BTreeMap<u32, Window> {
        &mut self.windows
    }

    fn icons(&mut self) -> &mut icon::Reader {
        &mut self.icons
    }

    fn give_icon(&mut self, id: u32, icon: Icon) {
        if let Some(window) = self.windows.get_mut(&id) {
            window.icon = icon;
            let is_popup = window.known.as_ref().is_some_and(|known| known.popup);
            if let Some(local) = window.local.as_mut().filter(|_| !is_popup) {
                local.set_icon(&window.icon);
            }
        }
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
        if old.minimized && !new.minimized && window.minimized {
            local.unminimize();
        }
        // Otherwise the host only follows the desktop.
        if old.mode != new.mode && window.wanted.mode != new.mode {
            local.set_mode(new.mode);
            if self.is_placed_by_host && new.mode == Mode::Normal {
                // Also the size is up to the host.
                window.wanted = Wanted {
                    size: local.size(),
                    ..Wanted::default()
                };
                window.asked.agree(window.wanted);
                window.settles = Some(Instant::now() + SETTLING);
            }
        }
        let is_elsewhere = window.obeys || (old.place, old.mode) != (new.place, new.mode);
        let is_held = window.dragged || self.held.is_some_and(|(held, ..)| held == id);
        if self.is_placed_by_host && new.mode == Mode::Normal && is_elsewhere && !is_held {
            window.obeys = false;
            if !window.minimized {
                local.move_contents_to(from_origin(new.place));
            }
        }
    }

    fn show(&mut self, id: u32) {
        let Some(window) = self.windows.get(&id) else {
            return;
        };
        let Some(known) = &window.known else { return };
        if window.local.is_some() || window.contents == (0, 0) {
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
            let place = if self.is_placed_by_host {
                Some(from_origin(known.place))
            } else {
                of.and_then(|of| Self::place_of_dialog(of, size))
            };
            (place, owner)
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
        if self.is_placed_by_host && !known.popup {
            // The host did not know how large its frame is.
            let (at, size) = local.whole();
            local.move_to(inside(at, size));
        }
        if mode != Mode::Normal {
            local.set_mode(mode);
        }
        let window = self.windows.get_mut(&id).expect("it is there");
        window.is_resized = false;
        window.wanted = Wanted::default();
        if !window.icon.is_empty() {
            local.set_icon(&window.icon);
        }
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
        let now = Instant::now();
        if window.pacing.is_free(now) {
            window.draw(areas);
            window.pacing.drew(now);
            window.refresh = self.refreshes.ask();
            return;
        }
        // The next picture changes the canvas.
        let pixels = lock(&window.canvas).pixels.clone();
        let mut is_left_out = false;
        let skip = |(_, areas): Waiting, next: &mut Waiting| {
            next.1.extend(areas);
            is_left_out = true;
        };
        if let Some(waited) = window.pacing.add((pixels, areas.to_vec()), now, skip) {
            window.draw_waiting(&waited);
            window.refresh = self.refreshes.ask();
        }
        if is_left_out && window.pacing.is_seen(now) {
            self.host.out.tell(&ToHost::LeftOut(id));
        }
    }

    fn start_move(&mut self, id: u32) {
        self.start_drag(id, None);
    }

    fn start_resize(&mut self, id: u32, edge: Edge) {
        self.start_drag(id, Some(edge));
    }

    fn obey_places(&mut self) {
        self.is_placed_by_host = true;
        native::PLACED_BY_HOST.set(true);
    }

    fn hold(&mut self, held: Option<(u32, i32, i32)>) {
        let before = std::mem::replace(&mut self.held, held);
        if let Some(window) = before.and_then(|(id, ..)| self.windows.get_mut(&id)) {
            window.obeys = held.is_none();
        }
        // The user may have let go already.
        self.follows = held.is_some() && self.buttons.contains(&LEFT);
        if self.follows {
            let window = held.and_then(|(id, ..)| self.windows.get(&id));
            if let Some(local) = window.and_then(|window| window.local.as_ref())
                && local.is_snapped()
            {
                local.unsnap();
            }
            self.follow_pointer(native::pointer());
        }
    }

    fn preview(&mut self, area: Option<[i32; 4]>) {
        self.preview = None;
        let Some([x, y, width, height]) = area else {
            return;
        };
        let size = (width, height);
        if !(1..=LARGEST).contains(&width) || !(1..=LARGEST).contains(&height) {
            return;
        }
        let made = native::Window::new(&Spec {
            // The host never uses it.
            id: 0,
            title: "",
            popup: true,
            framed: false,
            min: (0, 0),
            max: (0, 0),
            owner: None,
            place: Some(from_origin((x, y))),
            size,
        });
        let Ok(window) = made else { return };
        window.float();
        window.draw(&hollow(size), size, &[]);
        window.show();
        self.preview = Some(window);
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
                (0, _) | (_, 0) => Some(Pointer::Hidden),
                size => Pointer::drawn(size, (number(4).into(), number(6).into()), pixels),
            }
        });
        pointer.flatten().unwrap_or(Pointer::Default).set();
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
        self.host.out.clipboard(data);
    }

    fn pasted_here(&mut self, _: Vec<u8>) {
        // `render` waits for this itself.
    }
}

impl App {
    fn start_drag(&mut self, id: u32, edge: Option<Edge>) {
        // The user may have let go already.
        if self.buttons.contains(&LEFT)
            && let Some(window) = self.windows.get(&id)
            && let Some(local) = &window.local
        {
            local.start_drag(edge, self.pressed);
            // Windows has the pointer from here on, and never says that the button is up.
            self.release_buttons();
        }
    }
}
