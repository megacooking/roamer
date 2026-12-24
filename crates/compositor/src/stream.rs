//! Serves Roamer's own viewer instead of an RDP client. The messages are in
//! [`roamer_protocol::stream`], and the agent carries them.

use std::{
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, bail};
use ironrdp_server::{DesktopSize, DisplayUpdate};
use rayon::iter::{IntoParallelRefIterator, ParallelIterator};
use roamer_protocol::{
    lanes::{self, Message, read_message, write_message},
    stream::{self, Edge, Hello, Kind, Picture, SOUND_RATE, ToClient, ToHost},
};
use smithay::{
    backend::input::Axis,
    input::keyboard::{Keycode, Layout},
    reexports::calloop::channel::Sender,
    utils::{Logical, Point, Rectangle, Size},
};
use tokio::{
    io::AsyncReadExt,
    net::{UnixStream, unix::OwnedReadHalf},
    sync::mpsc,
};
use tracing::{debug, info, warn};

use crate::{
    clipboard::FromClipboard,
    convert,
    drag::{Drag, Preview},
    input::BUTTON_LEFT,
    link::Link,
    pixels::Canvas,
    play::Hold,
    rdp::{Client, FromClient, Shown},
    shown::{Mode, Role},
    snap::{Frame, Screen},
    sound::Speakers,
    state::State,
};

type Areas = [Rectangle<i32, Logical>];

/// Half a second, in bytes. More would only come late.
const MAX_SOUND: u32 = SOUND_RATE * 2;
/// A client that takes nothing for so long is stuck.
const STUCK: Duration = Duration::from_mins(1);
/// Codes for keys and buttons in `linux/input-event-codes.h` end here.
const CODES: u32 = 0x300;
/// The largest window that a client can ask for.
const LARGEST: i32 = 8192;
/// No place on the client's desktop is farther away.
const FARTHEST: i32 = 32_767;
/// No desktop draws a wider frame around its windows.
const WIDEST_FRAME: i32 = 200;

/// The way to the client.
#[derive(Clone)]
pub struct Out {
    messages: mpsc::UnboundedSender<Message>,
    counts: Arc<Counts>,
    frames: bool,
    video: bool,
    places: bool,
}

#[derive(Default)]
struct Counts {
    /// Pictures. The client says of every one when it is done with it.
    sent: AtomicU32,
    shown: AtomicU32,
    /// Bytes of sound on their way.
    sound: AtomicU32,
}

impl Out {
    fn send(&self, lane: u32, message: Vec<u8>) {
        let _ = self.messages.send((lane, message));
    }

    pub fn tell(&self, message: &ToClient) {
        let text = serde_json::to_vec(message).expect("it is plain data");
        self.send(stream::CONTROL, text);
    }

    pub fn takes_video(&self) -> bool {
        self.video
    }

    /// The client's desktop draws the title bars.
    pub fn draws_frames(&self) -> bool {
        self.frames
    }

    /// It can put its windows where we want them.
    pub fn places_windows(&self) -> bool {
        self.places
    }

    pub fn sound(&self, sound: &[u8]) {
        let length = u32::try_from(sound.len()).unwrap_or(u32::MAX);
        let waiting = &self.counts.sound;
        if waiting.load(Ordering::Relaxed).saturating_add(length) > MAX_SOUND {
            return debug!("the client is too slow for the sound");
        }
        waiting.fetch_add(length, Ordering::Relaxed);
        self.send(stream::SOUND, sound.to_vec());
    }

    fn heard(&self, bytes: u32) {
        // Nothing else makes it less.
        let waiting = &self.counts.sound;
        waiting.fetch_sub(
            bytes.min(waiting.load(Ordering::Relaxed)),
            Ordering::Relaxed,
        );
    }

    /// The answer to the client's wish to paste.
    pub fn clipboard(&self, data: Option<&[u8]>) {
        let mut message = vec![u8::from(data.is_some())];
        message.extend_from_slice(data.unwrap_or_default());
        if message.len() > lanes::LARGEST_FROM_HOST {
            message = vec![0];
        }
        self.send(stream::CLIPBOARD, message);
    }

    pub fn pointer(&self, update: &DisplayUpdate) {
        let mut message = Vec::new();
        match update {
            DisplayUpdate::RGBAPointer(it) => {
                for number in [it.width, it.height, it.hot_x, it.hot_y] {
                    message.extend(number.to_le_bytes());
                }
                message.extend_from_slice(&it.data);
            }
            DisplayUpdate::HidePointer => message.extend([0; 8]),
            // The client uses its own.
            DisplayUpdate::DefaultPointer => {}
            _ => return,
        }
        self.send(stream::CURSOR, message);
    }

    // ---- Pictures ----

    /// How many pictures the client has not shown yet.
    pub fn in_flight(&self) -> u32 {
        let sent = self.counts.sent.load(Ordering::Relaxed);
        sent.saturating_sub(self.counts.shown.load(Ordering::Relaxed))
    }

    /// Returns its number.
    pub fn picture(
        &self,
        window: u32,
        kind: Kind,
        size: Size<i32, Logical>,
        areas: &Areas,
        data: &[u8],
    ) -> u32 {
        let short = |value: i32| u16::try_from(value).expect("inside a window");
        let area =
            |it: &Rectangle<i32, Logical>| [it.loc.x, it.loc.y, it.size.w, it.size.h].map(short);
        let frame = self.counts.sent.fetch_add(1, Ordering::Relaxed);
        let picture = Picture {
            kind,
            frame,
            size: (short(size.w), short(size.h)),
            areas: areas.iter().map(area).collect(),
        };
        self.send(window, picture.write(data));
        frame
    }

    pub fn exact(
        &self,
        window: u32,
        canvas: &Canvas,
        areas: impl IntoIterator<Item = Rectangle<i32, Logical>>,
    ) -> u32 {
        let areas: Vec<_> = areas.into_iter().flat_map(bands).collect();
        let parts: Vec<_> = areas.par_iter().map(|area| pack(canvas, *area)).collect();
        let mut data = Vec::with_capacity(parts.iter().map(|part| part.len() + 4).sum());
        for part in parts {
            let length = u32::try_from(part.len()).expect("a band is small");
            data.extend(length.to_le_bytes());
            data.extend(part);
        }
        self.picture(window, Kind::Exact, canvas.size(), &areas, &data)
    }
}

/// Splits an area, so that several cores can pack and unpack it.
fn bands(area: Rectangle<i32, Logical>) -> impl Iterator<Item = Rectangle<i32, Logical>> {
    const ROWS: i32 = 128;
    let rows = area.loc.y..area.loc.y + area.size.h;
    rows.step_by(128).filter_map(move |y| {
        Rectangle::new((area.loc.x, y).into(), (area.size.w, ROWS).into()).intersection(area)
    })
}

/// `area` must lie in the canvas.
fn pack(canvas: &Canvas, area: Rectangle<i32, Logical>) -> Vec<u8> {
    let positive = |value| usize::try_from(value).expect("inside the canvas");
    let (x, y) = (positive(area.loc.x), positive(area.loc.y));
    let (width, height) = (positive(area.size.w), positive(area.size.h));
    let mut pixels = Vec::with_capacity(width * height * 4);
    for y in y..y + height {
        pixels.extend_from_slice(canvas.row(y, x..x + width));
    }
    stream::pack(&mut pixels, width);
    zstd::bulk::compress(&pixels, 1).expect("there is enough room")
}

// ---- One client ----

/// Whether it is Roamer's own viewer. The first byte stays there.
pub async fn is_viewer(pipe: &UnixStream) -> bool {
    let mut first = [0];
    let peek = || {
        let flags = rustix::net::RecvFlags::PEEK;
        Ok(rustix::net::recv(pipe, &mut first, flags)?)
    };
    let peeked = pipe.async_io(tokio::io::Interest::READABLE, peek).await;
    peeked.is_ok() && first[0] == stream::HELLO
}

pub async fn serve(
    pipe: UnixStream,
    to_main: &Sender<FromClient>,
    shown: &(dyn Fn(Shown) + Send + Sync),
    speakers: Option<&Speakers>,
) -> anyhow::Result<()> {
    let (mut from_client, mut to_client) = pipe.into_split();
    from_client.read_u8().await?;
    let Some(ToHost::Hello(hello)) = message(&mut from_client, to_main).await? else {
        bail!("it did not say hello");
    };
    info!(desktop = ?hello.desktop, hello.frames, hello.video, "a viewer connects");
    let (messages, mut outgoing) = mpsc::unbounded_channel();
    let screens = screens(&hello.screens);
    let out = Out {
        messages,
        counts: Arc::default(),
        frames: hello.frames,
        video: hello.video,
        places: !screens.is_empty(),
    };
    let _playing = speakers.map(|speakers| speakers.play_on(out.clone()));
    join(hello, screens, &out, to_main);
    let write = async {
        while let Some((lane, message)) = outgoing.recv().await {
            let written = write_message(&mut to_client, lane, &message);
            tokio::time::timeout(STUCK, written)
                .await
                .context("the client is stuck")??;
        }
        Ok(())
    };
    let read = async {
        while let Some(message) = message(&mut from_client, to_main).await? {
            match message {
                ToHost::Shown(it) => {
                    out.counts.shown.fetch_add(1, Ordering::Relaxed);
                    let time = |it: u32| Duration::from_micros(it.into());
                    shown(Shown {
                        frame: it.frame,
                        at: Instant::now(),
                        times: Some((time(it.waited), time(it.took))),
                        is_last: false,
                    });
                }
                ToHost::Heard(bytes) => out.heard(bytes),
                message => {
                    let _ = to_main.send(FromClient::Stream(message));
                }
            }
        }
        anyhow::Ok(())
    };
    tokio::select! { ended = read => ended, ended = write => ended }
}

/// What the client says next. Nothing if it has left.
async fn message(
    pipe: &mut OwnedReadHalf,
    to_main: &Sender<FromClient>,
) -> anyhow::Result<Option<ToHost>> {
    while let Some((lane, mut message)) = read_message(pipe).await? {
        match lane {
            stream::CONTROL => match serde_json::from_slice(&message) {
                Ok(message) => return Ok(Some(message)),
                // A newer client may say more.
                Err(error) => warn!(%error, "ignored a message"),
            },
            stream::CLIPBOARD if !message.is_empty() => {
                let data = message.split_off(1);
                let answer = FromClipboard::Answer((message[0] == 1).then_some(data));
                let _ = to_main.send(FromClient::Clipboard(answer));
            }
            _ => debug!(lane, "nothing is known about this lane"),
        }
    }
    Ok(None)
}

/// Leaves out what is no monitor.
fn screens(from_client: &[stream::Screen]) -> Vec<Screen> {
    let area = |[x, y, width, height]: [i32; 4]| {
        let is_real = (1..=LARGEST).contains(&width) && (1..=LARGEST).contains(&height);
        let is_near = (0..=FARTHEST).contains(&x) && (0..=FARTHEST).contains(&y);
        (is_real && is_near).then(|| Rectangle::new((x, y).into(), (width, height).into()))
    };
    let screen = |it: &stream::Screen| {
        let whole = area(it.area)?;
        let room = area(it.room).and_then(|room| room.intersection(whole));
        Some(Screen {
            area: whole,
            room: room.unwrap_or(whole),
        })
    };
    from_client.iter().filter_map(screen).collect()
}

fn join(hello: Hello, screens: Vec<Screen>, out: &Out, to_main: &Sender<FromClient>) {
    let _ = to_main.send(FromClient::Ready(Client {
        desktop: DesktopSize {
            width: hello.desktop.0.max(1),
            height: hello.desktop.1.max(1),
        },
        screens,
        keyboard_layout: hello.keyboard_layout,
        keymap: hello.keymap,
        link: Link::Stream(out.clone()),
    }));
}

// ---- The windows ----

impl From<stream::Mode> for Mode {
    fn from(mode: stream::Mode) -> Self {
        match mode {
            stream::Mode::Normal => Self::Normal,
            stream::Mode::Maximized => Self::Maximized,
            stream::Mode::Fullscreen => Self::Fullscreen,
        }
    }
}

impl From<Mode> for stream::Mode {
    fn from(mode: Mode) -> Self {
        match mode {
            Mode::Normal => Self::Normal,
            Mode::Maximized => Self::Maximized,
            Mode::Fullscreen => Self::Fullscreen,
        }
    }
}

impl State {
    pub fn viewer_message(&mut self, message: ToHost) {
        match message {
            // `serve` has taken these.
            ToHost::Hello(_) | ToHost::Shown(_) | ToHost::Heard(_) => {}
            ToHost::Key(code, pressed) if code < CODES => {
                let key = Keycode::new(code + 8);
                if pressed != self.keyboard.pressed_keys().contains(&key) {
                    self.key(key, pressed);
                }
            }
            ToHost::Button(code, pressed) if code < CODES => self.button(code, pressed),
            ToHost::Key(..) | ToHost::Button(..) => {}
            ToHost::Locks { caps, num, layout } => {
                let keyboard = self.keyboard.clone();
                let mut state = keyboard.modifier_state();
                (state.caps_lock, state.num_lock) = (caps, num);
                keyboard.set_modifier_state(state);
                keyboard.with_xkb_state(self, |mut keymap| keymap.set_layout(Layout(layout)));
            }
            ToHost::KeyboardLayout(number) => self.set_layout(number),
            ToHost::Point(id, x, y) => {
                let Some(window) = self.window(id) else {
                    return;
                };
                let start = match &self.moving {
                    // It is still there for the viewer.
                    Some(Drag::Host(change)) if change.window == id => change.from,
                    _ => self.area(window).loc,
                };
                let place = start.to_f64() + Point::from((x, y));
                if self.locked.is_some_and(|locked| locked != id) {
                    // The user is already elsewhere.
                    self.end_hold();
                }
                self.pointed = Some(id);
                let before = self.last_position.replace(place).unwrap_or(place);
                self.move_pointer(place, place - before);
            }
            ToHost::Push(x, y) => {
                let place = self.pointer.current_location();
                self.move_pointer(place, (x, y).into());
            }
            ToHost::Wheel { down, right } => {
                for (axis, steps) in [(Axis::Vertical, down), (Axis::Horizontal, right)] {
                    if steps != 0 {
                        self.scroll(axis, steps);
                    }
                }
            }
            ToHost::Focus(Some(id)) => self.activate(id),
            ToHost::Focus(None) => {
                self.close_popups_outside(None);
                self.focus(None);
            }
            ToHost::Size(wanted) => self.sized_by_viewer(&wanted),
            ToHost::Minimized(id, minimized) => self.set_minimized(id, minimized),
            ToHost::Close(id) => self.close(id),
            ToHost::Copied(contents) => {
                let kinds = contents.into_iter().map(convert::Kind::from);
                let formats = kinds.map(|kind| (kind, kind.format().id())).collect();
                self.clipboard_message(FromClipboard::Copied(formats));
            }
            ToHost::Paste(content) => {
                self.clipboard_message(FromClipboard::Asked(Some(content.into())));
            }
            ToHost::Grab(..)
            | ToHost::Pointer(..)
            | ToHost::Placed { .. }
            | ToHost::Frame(..)
            | ToHost::Screens(_)
                if !self.places_windows() => {}
            ToHost::Grab(id, x, y) => {
                self.viewer_message(ToHost::Point(id, x, y));
                if !self.buttons.contains(&BUTTON_LEFT) {
                    self.button(BUTTON_LEFT, true);
                }
                self.start_move(id);
            }
            ToHost::Pointer(x, y) => {
                let place = Point::from((x, y)).constrain(self.desktop()).to_f64();
                let before = self.last_position.replace(place).unwrap_or(place);
                self.move_pointer(place, place - before);
            }
            ToHost::Placed { window, from, at } => {
                let [x, y] = [at.0, at.1].map(|it| it.clamp(-FARTHEST, FARTHEST));
                self.placed_by_viewer(window, from.into(), (x, y).into());
            }
            ToHost::Frame(id, frame) => {
                let [left, top, right, bottom] = frame.map(|it| it.clamp(0, WIDEST_FRAME));
                if let Some(window) = self.window_mut(id) {
                    window.frame = Frame {
                        left,
                        top,
                        right,
                        bottom,
                    };
                    window.fill_edges();
                }
            }
            ToHost::Screens(all) => {
                let screens = screens(&all);
                if !screens.is_empty() {
                    self.set_screens(screens);
                    self.fit_into_desktop();
                }
            }
        }
    }

    /// The user has moved a window by the means of the client's desktop.
    fn placed_by_viewer(&mut self, id: u32, from: Point<i32, Logical>, at: Point<i32, Logical>) {
        if matches!(&self.moving, Some(Drag::Host(change)) if change.window == id) {
            return;
        }
        let Some(window) = self.window_mut(id) else {
            return;
        };
        // Otherwise the viewer does not know yet that we have moved it.
        if window.position != from || window.mode != Mode::Normal || window.is_popup() {
            return;
        }
        window.position = at;
        if let Some(snapped) = &mut window.snapped {
            (snapped.edges, snapped.room) = (None, None);
        }
        // Both sides may have moved it at once, so the viewer hears what counts.
        window.viewer_knows = None;
    }

    fn sized_by_viewer(&mut self, wanted: &stream::Size) {
        let (id, (width, height)) = (wanted.window, wanted.size);
        let size = Size::from((width.clamp(1, LARGEST), height.clamp(1, LARGEST)));
        let mode = Mode::from(wanted.mode);
        if self.window(id).is_none_or(|window| window.is_popup()) {
            return;
        }
        if mode == Mode::Maximized && !self.places_windows() {
            // Only now it is known how much room a maximized window has.
            self.work_area = Rectangle::from_size(size);
        }
        self.set_mode(id, mode);
        if let Some(window) = self.window_mut(id) {
            window.snapped_by_client(wanted.snapped);
            window.configure(Some(size));
        }
    }

    /// Tells the viewer what it does not know yet.
    pub fn tell_viewer(&mut self, out: &Out) {
        let held = self.held().filter(|_| self.places_windows());
        if held.is_none()
            && let Some((id, ..)) = self.told_held.take()
        {
            out.tell(&ToClient::Held(None));
            if let Some(window) = self.window_mut(id) {
                window.viewer_knows = None;
            }
        }
        for at in 0..self.windows.len() {
            let window = &self.windows[at];
            if !window.is_shown() || self.waits_for_owner(window) {
                continue;
            }
            let is_held = held.is_some_and(|(id, ..)| id == window.id);
            if held.is_some() && window.is_popup() && window.is_told() {
                // It may belong to the window that the viewer is moving now.
                continue;
            }
            let shown = window.shown(self.area(window));
            let (min, max) = window.size_limits();
            let new = stream::Window {
                id: window.id,
                owner: shown.owner,
                popup: shown.role == Role::Popup,
                framed: window.is_framed(),
                place: match &window.viewer_knows {
                    Some(known) if is_held => known.place,
                    _ => shown.area.loc.into(),
                },
                title: shown.title,
                mode: shown.mode.into(),
                minimized: shown.minimized,
                min: min.into(),
                max: max.into(),
            };
            let window = &mut self.windows[at];
            if window.viewer_knows.as_ref() != Some(&new) {
                out.tell(&ToClient::Window(new.clone()));
                window.viewer_knows = Some(new);
            }
        }
        if held != self.told_held {
            out.tell(&ToClient::Held(held));
            self.told_held = held;
        }
        let preview = self.preview_area();
        if preview != self.preview.as_ref().map(|preview| preview.area) {
            let area = preview.map(|it| [it.loc.x, it.loc.y, it.size.w, it.size.h]);
            out.tell(&ToClient::Preview(area));
            self.preview = preview.map(|area| Preview { id: 0, area });
        }
        let holds = self.hold().filter(|(_, hold)| *hold == Hold::Locked);
        let locked = holds.and_then(|(surface, _)| self.window_of(&surface));
        if locked != self.locked {
            out.tell(&ToClient::Lock(locked));
            self.locked = locked;
        }
    }
}

/// `None` for something that is no edge.
pub fn edge(edge: ironrdp_rail::MoveSizeType) -> Option<Edge> {
    use ironrdp_rail::MoveSizeType;
    Some(match edge {
        MoveSizeType::Left => Edge::Left,
        MoveSizeType::Right => Edge::Right,
        MoveSizeType::Top => Edge::Top,
        MoveSizeType::Bottom => Edge::Bottom,
        MoveSizeType::TopLeft => Edge::TopLeft,
        MoveSizeType::TopRight => Edge::TopRight,
        MoveSizeType::BottomLeft => Edge::BottomLeft,
        MoveSizeType::BottomRight => Edge::BottomRight,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use smithay::reexports::calloop::channel::{Channel, channel};
    use tokio::{io::AsyncWriteExt, time::timeout};

    use super::*;

    const SOON: Duration = Duration::from_secs(5);

    async fn say(pipe: &mut UnixStream, message: &ToHost) {
        let text = serde_json::to_vec(message).unwrap();
        write_message(pipe, stream::CONTROL, &text).await.unwrap();
    }

    fn hello() -> ToHost {
        ToHost::Hello(Hello {
            desktop: (0, 600),
            keymap: None,
            keyboard_layout: 0,
            frames: true,
            video: false,
            screens: Vec::new(),
        })
    }

    /// Serves one end of a pipe, whose other end it returns.
    fn viewer() -> (UnixStream, Channel<FromClient>, Speakers) {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let (to_main, from_client) = channel();
        let speakers = Speakers::default();
        let sound = speakers.clone();
        tokio::spawn(async move {
            assert!(is_viewer(&ours).await);
            serve(ours, &to_main, &|_| {}, Some(&sound)).await
        });
        (theirs, from_client, speakers)
    }

    async fn next(from_client: &Channel<FromClient>) -> FromClient {
        let wait = async {
            loop {
                match from_client.try_recv() {
                    Ok(message) => return message,
                    Err(_) => tokio::time::sleep(Duration::from_millis(1)).await,
                }
            }
        };
        timeout(SOON, wait).await.unwrap()
    }

    #[test]
    fn only_real_monitors_are_taken() {
        let screen = |area, room| stream::Screen { area, room };
        let whole = [1920, 0, 1280, 1024];
        let taken = screens(&[
            screen(whole, [1920, 40, 1280, 984]),
            screen(whole, [0, 0, 10, 10]),
            screen([0, 0, 0, 1024], whole),
            screen([0, 0, i32::MAX, 1024], whole),
            screen([-5, 0, 10, 10], whole),
        ]);
        let area = Rectangle::new((1920, 0).into(), (1280, 1024).into());
        let room = Rectangle::new((1920, 40).into(), (1280, 984).into());
        assert_eq!(taken, [Screen { area, room }, Screen::new(area)]);
    }

    #[tokio::test]
    async fn a_viewer_joins_and_is_heard() {
        let (mut pipe, from_client, _) = viewer();
        pipe.write_u8(stream::HELLO).await.unwrap();
        say(&mut pipe, &hello()).await;
        let FromClient::Ready(client) = next(&from_client).await else {
            panic!("it is not ready")
        };
        assert_eq!((client.desktop.width, client.desktop.height), (1, 600));
        let out = client.link.stream().unwrap();
        assert!(out.draws_frames() && !out.takes_video());

        let unknown = br#"{"from":"the future"}"#;
        write_message(&mut pipe, stream::CONTROL, unknown)
            .await
            .unwrap();
        write_message(&mut pipe, stream::CLIPBOARD, b"\x01copied")
            .await
            .unwrap();
        say(&mut pipe, &ToHost::Close(7)).await;
        let message = next(&from_client).await;
        let is_answer = matches!(message, FromClient::Clipboard(FromClipboard::Answer(Some(data))) if data == b"copied");
        assert!(is_answer);
        let message = next(&from_client).await;
        assert!(matches!(message, FromClient::Stream(ToHost::Close(7))));
    }

    #[tokio::test]
    async fn who_does_not_say_hello_gets_nothing() {
        let (mut pipe, from_client, _) = viewer();
        pipe.write_u8(stream::HELLO).await.unwrap();
        say(&mut pipe, &ToHost::Close(7)).await;
        let ended = timeout(SOON, pipe.read_u8()).await.unwrap();
        assert!(ended.is_err());
        assert!(from_client.try_recv().is_err());
    }

    #[tokio::test]
    async fn pictures_and_sound_do_not_pile_up() {
        let (mut pipe, from_client, _) = viewer();
        pipe.write_u8(stream::HELLO).await.unwrap();
        say(&mut pipe, &hello()).await;
        let FromClient::Ready(client) = next(&from_client).await else {
            panic!("it is not ready")
        };
        let out = client.link.stream().unwrap();
        let whole = [Rectangle::from_size((10, 10).into())];
        for _ in 0..3 {
            out.picture(1, Kind::Video, (10, 10).into(), &whole, b"video");
        }
        assert_eq!(out.in_flight(), 3);
        let second = vec![0; 2 * MAX_SOUND as usize / 10];
        for _ in 0..10 {
            out.sound(&second);
        }
        let mut pictures = Vec::new();
        let mut sound = 0;
        while pictures.len() < 3 || sound < 5 {
            let message = timeout(SOON, read_message(&mut pipe)).await.unwrap();
            let (lane, message) = message.unwrap().unwrap();
            if lane == stream::SOUND {
                sound += 1;
            } else {
                pictures.push(Picture::read(&message).unwrap().0.frame);
            }
        }
        assert_eq!((pictures, sound), (vec![0, 1, 2], 5));
        out.sound(&second);
        let (waited, took) = (0, 0);
        for frame in [2, 0] {
            let shown = stream::Shown {
                frame,
                waited,
                took,
            };
            say(&mut pipe, &ToHost::Shown(shown)).await;
        }
        say(&mut pipe, &ToHost::Heard(MAX_SOUND)).await;
        say(&mut pipe, &ToHost::Close(1)).await;
        next(&from_client).await;
        assert_eq!(out.in_flight(), 1);
        out.sound(b"loud");
        let heard = timeout(SOON, read_message(&mut pipe)).await.unwrap();
        assert_eq!(
            heard.unwrap(),
            Some((stream::SOUND, b"loud".to_vec())),
            "what came too late was dropped"
        );
    }

    #[test]
    fn bands_cover_the_area() {
        let area = Rectangle::new((5, 10).into(), (600, 300).into());
        let bands: Vec<_> = bands(area).collect();
        assert_eq!(bands.len(), 3);
        let last = Rectangle::new((5, 266).into(), (600, 44).into());
        assert_eq!(bands[2], last);
    }
}
