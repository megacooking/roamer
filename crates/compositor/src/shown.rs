//! What a client knows about a window, and the orders that change it.
//!
//! A window is described by a [`Shown`]. The client is told only what differs
//! from the last [`Shown`] it got, so a client that just connected, and knows
//! nothing, needs no code of its own.

use std::time::{Duration, Instant};

use ironrdp_pdu::{
    geometry::ExclusiveRectangle,
    window::{
        IconInfo, IconSource, ShowState, WindowIcon, WindowOrder, WindowOrderBody, WindowPoint,
        WindowSize, WindowState, WindowStyle, WindowingOrder,
    },
};
use roamer_protocol::icon::Icon;
use smithay::utils::{Logical, Point, Rectangle, Size};

use crate::preview;

/// xfreerdp3 ignores a window size that comes within a second of the one
/// before. The rest is for the network.
const SIZE_HOLD: Duration = Duration::from_millis(1200);
/// How long the client takes to put a window in the place that we chose, once
/// it has heard of it. What it says about the place before that may be from an
/// earlier order.
const PLACING: Duration = Duration::from_millis(500);
/// The same for a size, which a busy window manager can take much later. Until then the
/// client may still say the size from before.
const RESIZING: Duration = Duration::from_secs(5);
/// The same for a client that has not shown the window yet.
const UNHEARD: Duration = Duration::from_secs(10);
/// The client says more often than this where a window is that the user drags.
const MOVING: Duration = Duration::from_millis(200);
/// The same for a window that we have handed over, where a wrong guess would take it out
/// of the user's hand. A busy window manager can stop for a while.
pub const HANDED: Duration = Duration::from_secs(1);

const WS_POPUP: u32 = 0x8000_0000;
const WS_VISIBLE: u32 = 0x1000_0000;
const WS_CLIPSIBLINGS: u32 = 0x0400_0000;
const WS_MAXIMIZE: u32 = 0x0100_0000;
const WS_CAPTION: u32 = 0x00C0_0000;
const WS_SYSMENU: u32 = 0x0008_0000;
const WS_THICKFRAME: u32 = 0x0004_0000;
const WS_MINIMIZEBOX: u32 = 0x0002_0000;
const WS_MAXIMIZEBOX: u32 = 0x0001_0000;
const WS_EX_DLGMODALFRAME: u32 = 0x0000_0001;
const WS_EX_TOPMOST: u32 = 0x0000_0008;
const WS_EX_TRANSPARENT: u32 = 0x0000_0020;
const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
const WS_EX_LAYERED: u32 = 0x0008_0000;
const WS_EX_NOACTIVATE: u32 = 0x0800_0000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// Has a place in the task bar.
    Window,
    Dialog,
    /// Placed by us, and never gets the focus: a menu or a tooltip.
    Popup,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Normal,
    Maximized,
    Fullscreen,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shown {
    pub area: Rectangle<i32, Logical>,
    pub mode: Mode,
    pub minimized: bool,
    pub role: Role,
    pub title: String,
    pub owner: Option<u32>,
}

impl Shown {
    fn style(&self) -> WindowStyle {
        const WINDOW: u32 =
            WS_CAPTION | WS_THICKFRAME | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX;
        let (style, extended_style) = match (self.role, self.mode) {
            (Role::Popup, _) => (
                WS_POPUP,
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
            ),
            // With a title bar the client would keep it out from under its panels.
            (_, Mode::Fullscreen) => (WS_SYSMENU, 0),
            (_, Mode::Maximized) => (WINDOW | WS_MAXIMIZE, 0),
            (Role::Dialog, _) => (WINDOW | WS_POPUP, WS_EX_DLGMODALFRAME),
            (Role::Window, _) => (WINDOW, 0),
        };
        // This makes transparent parts possible. The client for Windows does not
        // need it for popups, and takes one that has it for a mere shadow.
        let layered = match self.role {
            Role::Popup => 0,
            Role::Window | Role::Dialog => WS_EX_LAYERED,
        };
        WindowStyle {
            style: style | WS_VISIBLE | WS_CLIPSIBLINGS,
            extended_style: extended_style | layered,
        }
    }

    fn show_state(&self) -> ShowState {
        match self.mode {
            _ if self.minimized => ShowState::Minimized,
            Mode::Normal | Mode::Fullscreen => ShowState::Show,
            Mode::Maximized => ShowState::Maximized,
        }
    }
}

/// What the client has been told about a window.
#[derive(Debug)]
pub struct Told {
    pub shown: Shown,
    /// When we last chose a place, unless the client has dragged the window since.
    placed: Option<Instant>,
    /// The client's window manager drags it, or has done so since then.
    is_handed: bool,
    /// When the client was first told of the window, and how long it took until we
    /// heard that it shows it.
    begun: Instant,
    answer: Option<Duration>,
    /// The size in the last order that had one, and when that was. With every
    /// later place, xfreerdp3 takes this size again.
    ordered: Option<Size<i32, Logical>>,
    sized: Instant,
    /// The size that this order has replaced, until the client chooses one.
    replaced: Option<Size<i32, Logical>>,
    /// The client may have taken another size since, without saying so.
    size_unsure: bool,
    /// The client may have the window elsewhere. At this time it gets an order
    /// that settles it.
    unsure: Option<Instant>,
    is_xfreerdp: bool,
}

impl Told {
    /// The client has shown a picture of the window, so it knows all from before.
    pub fn seen_by_client(&mut self, time: Instant) {
        let answer = time.saturating_duration_since(self.begun);
        self.answer.get_or_insert(answer);
    }

    /// The client says where the window is now. Returns whether that counts.
    pub fn moved_by_client(&mut self, area: Rectangle<i32, Logical>, time: Instant) -> bool {
        // The client's window manager puts a new window somewhere, and then the
        // client moves it to where we want it, but tells only the first.
        let patience = self.answer.map_or(UNHEARD, |answer| answer + PLACING);
        let is_placed = self.placed.is_none_or(|at| time >= at + patience);
        // xfreerdp3 says where the window is now, but the size from an earlier event of the
        // X server. A user who wants the old size back moves the window, too.
        let has_old_size = self.is_xfreerdp
            && self.replaced == Some(area.size)
            && self.shown.area.loc == area.loc
            && time < self.sized + RESIZING;
        let counts = is_placed && !has_old_size;
        if counts {
            if self.shown.area.size != area.size {
                self.ordered = None;
                self.replaced = None;
            }
            self.size_unsure = false;
            self.shown.area = area;
        }
        // This may be an answer to an order that is not our last one, and the
        // client does not say that it has done the last one too. But we have
        // never ordered a size that the client chose, and xfreerdp3 takes only one
        // size a second. Not while the user still drags the window.
        let is_sure = counts && self.ordered.is_none() && self.is_xfreerdp;
        let quiet = if self.is_handed { HANDED } else { MOVING };
        self.unsure = (!is_sure).then(|| time + quiet);
        counts
    }

    /// From now on the client's window manager drags the window.
    pub fn handed_over(&mut self) {
        self.placed = None;
        self.is_handed = true;
    }

    /// The client has the window at about this place, or has snapped it to an
    /// edge without saying so. It gets the exact place at this time.
    pub fn resized_by_client(&mut self, area: Rectangle<i32, Logical>, time: Instant) {
        self.size_unsure = true;
        self.shown.area = area;
        self.unsure = Some(time);
    }
}

/// Returns what to send so that the client shows `now`, and when to ask again
/// if some of it has to wait.
pub fn update(
    id: u32,
    told: &mut Option<Told>,
    now: &Shown,
    time: Instant,
    is_xfreerdp: bool,
) -> (Option<WindowingOrder>, Option<Instant>) {
    let is_new = told.is_none();
    let old = told.get_or_insert_with(|| Told {
        shown: now.clone(),
        placed: Some(time),
        is_handed: false,
        begun: time,
        answer: None,
        ordered: None,
        replaced: None,
        size_unsure: false,
        sized: time,
        unsure: None,
        is_xfreerdp,
    });
    let mut state = WindowState::default();
    let mut retry = None;
    if is_new || old.shown.owner != now.owner {
        state.owner_window_id = Some(now.owner.unwrap_or(0));
    }
    if is_new || old.shown.style() != now.style() {
        state.style = Some(now.style());
    }
    if is_new || old.shown.show_state() != now.show_state() {
        state.show_state = Some(now.show_state());
    }
    if is_new || old.shown.title != now.title {
        state.title = Some(now.title.clone());
    }
    if is_new {
        state.taskbar_button = Some(u8::from(now.role != Role::Window));
        state.client_offset = Some(WindowPoint { x: 0, y: 0 });
        state.client_delta = Some(WindowPoint { x: 0, y: 0 });
        state.visible_offset = Some(WindowPoint { x: 0, y: 0 });
    }
    let mut later = |at: Instant| retry = Some(retry.map_or(at, |retry: Instant| retry.min(at)));
    let settle = old.unsure.is_some_and(|at| at <= time);
    if settle {
        old.unsure = None;
    } else if let Some(at) = old.unsure {
        later(at);
    }
    let mut area = now.area;
    let mut is_placed = is_new || settle || old.shown.area.loc != area.loc;
    let has_other_size = old.size_unsure || old.ordered != Some(area.size);
    if old.shown.area.size != area.size || (is_placed && has_other_size) {
        if is_new || time >= old.sized + SIZE_HOLD {
            set_size(&mut state, area.size, is_xfreerdp);
            if old.shown.area.size != area.size {
                old.replaced = Some(old.shown.area.size);
            }
            old.ordered = Some(area.size);
            old.size_unsure = false;
            old.sized = time;
        } else {
            let retry = old.sized + SIZE_HOLD;
            later(retry);
            area.size = old.shown.area.size;
            if is_placed && (old.size_unsure || old.ordered != Some(area.size)) {
                is_placed = false;
                area.loc = old.shown.area.loc;
                old.unsure = Some(retry);
            }
        }
    }
    // A place that is only sent again does not count, or a window manager that
    // does not accept it would never get its way.
    if is_placed && old.shown.area.loc != area.loc {
        old.placed = Some(time);
        old.is_handed = false;
    }
    if is_placed {
        state.window_offset = Some(point(area.loc));
    }
    old.shown = Shown {
        area,
        ..now.clone()
    };
    let changed = is_new || state != WindowState::default();
    let order = changed.then(|| {
        WindowingOrder::Window(WindowOrder {
            window_id: id,
            is_new,
            body: WindowOrderBody::State(Box::new(state)),
        })
    });
    (order, retry)
}

/// The small icon and the large one. Nothing if the app has none, so that the client shows
/// its own.
pub fn icon(id: u32, icon: &Icon) -> Vec<WindowingOrder> {
    let order = |(big, side)| {
        let larger = icon.iter().find(|picture| picture.side() >= side);
        let picture = larger.or(icon.last())?;
        let side = usize::from(picture.side());
        let pixels = picture.straight();
        // Both go from the bottom to the top.
        let rows = || pixels.chunks_exact(side * 4).rev();
        // One bit for each pixel that nobody sees, and an even number of bytes in each row.
        let mask = rows().flat_map(|row| {
            let mut bits = vec![0_u8; side.div_ceil(16) * 2];
            for (at, pixel) in row.as_chunks::<4>().0.iter().enumerate() {
                bits[at / 8] |= u8::from(pixel[3] == 0) << (7 - at % 8);
            }
            bits
        });
        let info = IconInfo {
            cache_entry: IconInfo::NO_CACHE_ENTRY,
            cache_id: IconInfo::NO_CACHE_ID,
            bpp: 32,
            width: picture.side(),
            height: picture.side(),
            bits_mask: mask.collect(),
            color_table: Vec::new(),
            bits_color: rows().flatten().copied().collect(),
        };
        Some(WindowingOrder::Window(WindowOrder {
            window_id: id,
            is_new: false,
            body: WindowOrderBody::Icon(WindowIcon {
                big,
                overlay: false,
                icon: IconSource::Icon(info),
            }),
        }))
    };
    [(false, 16), (true, 48)]
        .into_iter()
        .filter_map(order)
        .collect()
}

/// A new window that shows where a dragged one would go.
pub fn preview(id: u32, area: Rectangle<i32, Logical>) -> WindowingOrder {
    // The visible parts count from the last two of these.
    let place = Some(point(area.loc));
    let mut state = WindowState {
        owner_window_id: Some(0),
        // A client for Windows only shows such a window if it has all of these. xfreerdp3
        // keeps it away from the window manager.
        style: Some(WindowStyle {
            style: WS_POPUP | WS_VISIBLE | WS_CLIPSIBLINGS,
            extended_style: WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_TRANSPARENT,
        }),
        show_state: Some(ShowState::Show),
        title: Some(String::new()),
        taskbar_button: Some(1),
        window_offset: place,
        client_delta: Some(WindowPoint { x: 0, y: 0 }),
        client_offset: place,
        visible_offset: place,
        ..WindowState::default()
    };
    set_size(&mut state, area.size, false);
    let sides = preview::sides(area.size);
    let short = |value: i32| u16::try_from(value).unwrap_or(u16::MAX);
    let sides = sides.map(|side| ExclusiveRectangle {
        left: short(side.loc.x),
        top: short(side.loc.y),
        right: short(side.loc.x + side.size.w),
        bottom: short(side.loc.y + side.size.h),
    });
    state.visibility_rects = Some(sides.into());
    WindowingOrder::Window(WindowOrder {
        window_id: id,
        is_new: true,
        body: WindowOrderBody::State(Box::new(state)),
    })
}

/// Tells the place of a window again.
pub fn placed(id: u32, area: Rectangle<i32, Logical>) -> WindowingOrder {
    WindowingOrder::Window(WindowOrder {
        window_id: id,
        is_new: false,
        body: WindowOrderBody::State(Box::new(WindowState {
            window_offset: Some(point(area.loc)),
            ..WindowState::default()
        })),
    })
}

/// The client clips a window to its visible part.
fn set_size(state: &mut WindowState, size: Size<i32, Logical>, is_xfreerdp: bool) {
    let width = size.w.unsigned_abs();
    let height = size.h.unsigned_abs();
    // xfreerdp3 cannot get this alone, because it would move the window. So it is
    // large enough for every size that the client's window manager may choose.
    let most = i16::MAX.unsigned_abs();
    let visible = |length| match is_xfreerdp {
        true => most,
        false => u16::try_from(length).unwrap_or(most),
    };
    let whole = ExclusiveRectangle {
        left: 0,
        top: 0,
        right: visible(width),
        bottom: visible(height),
    };
    state.window_size = Some(WindowSize { width, height });
    state.client_area_size = Some(WindowSize { width, height });
    state.window_rects = Some(vec![whole.clone()]);
    state.visibility_rects = Some(vec![whole]);
}

fn point(point: Point<i32, Logical>) -> WindowPoint {
    WindowPoint {
        x: point.x,
        y: point.y,
    }
}

pub fn deleted(id: u32) -> WindowingOrder {
    WindowingOrder::Window(WindowOrder {
        window_id: id,
        is_new: false,
        body: WindowOrderBody::Deleted,
    })
}

#[cfg(test)]
mod tests {
    use roamer_protocol::icon::Picture;

    use super::*;

    fn shown(width: i32) -> Shown {
        Shown {
            area: Rectangle::new((10, 20).into(), (width, 100).into()),
            mode: Mode::Normal,
            minimized: false,
            role: Role::Window,
            title: "A window".to_owned(),
            owner: None,
        }
    }

    fn state(order: Option<WindowingOrder>) -> (bool, WindowState) {
        match order {
            Some(WindowingOrder::Window(WindowOrder {
                is_new,
                body: WindowOrderBody::State(state),
                ..
            })) => (is_new, *state),
            other => panic!("not a window's state: {other:?}"),
        }
    }

    fn update(
        id: u32,
        told: &mut Option<Told>,
        now: &Shown,
        time: Instant,
    ) -> (Option<WindowingOrder>, Option<Instant>) {
        super::update(id, told, now, time, true)
    }

    #[test]
    fn an_icon_is_sent_upside_down_and_with_a_mask() {
        let mut pixels = [0, 0, 128, 128].repeat(16 * 16);
        pixels[..4].fill(0);
        let small = Picture::new((16, 16), &pixels).unwrap();
        let orders = icon(7, &[small].into());
        let info = |order: &WindowingOrder| match order {
            WindowingOrder::Window(WindowOrder {
                window_id: 7,
                body: WindowOrderBody::Icon(icon),
                ..
            }) => match &icon.icon {
                IconSource::Icon(info) => (icon.big, info.clone()),
                other @ IconSource::Cached(_) => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        };
        let [(false, first), (true, second)] = [&orders[0], &orders[1]].map(info) else {
            panic!("{orders:?}");
        };
        assert_eq!(first, second, "there is no larger one");
        assert_eq!(
            (first.width, first.height, first.bits_mask.len()),
            (16, 16, 32)
        );
        // The first pixel is in the last row, and nobody sees it.
        assert_eq!(first.bits_mask[28..], [0, 0, 0x80, 0]);
        assert_eq!(first.bits_color[..4], [0, 0, 255, 128]);
        assert_eq!(first.bits_color[15 * 16 * 4..][..4], [0; 4]);
        assert!(icon(7, &Icon::default()).is_empty());
    }

    #[test]
    fn nothing_clips_a_size_that_the_client_chose() {
        let time = Instant::now();
        let visible = |order| {
            let right = state(order).1.visibility_rects.expect("a new window")[0].right;
            i32::from(right)
        };
        let (order, _) = super::update(1, &mut None, &shown(200), time, true);
        assert!(visible(order) > 16_000);
        let mut told = None;
        let (order, _) = super::update(1, &mut told, &shown(200), time, false);
        assert_eq!(visible(order), 200);
        told.as_mut().expect("told").seen_by_client(time);
        // The other client hears of it.
        let time = time + SIZE_HOLD;
        let area = shown(700).area;
        assert!(told.as_mut().expect("told").moved_by_client(area, time));
        let time = time + MOVING;
        let (order, _) = super::update(1, &mut told, &shown(700), time, false);
        assert_eq!(visible(order), 700);
    }

    #[test]
    fn a_client_that_knows_nothing_gets_everything() {
        let (order, retry) = update(1, &mut None, &shown(200), Instant::now());
        let (is_new, state) = state(order);
        assert!(is_new);
        assert!(retry.is_none());
        assert_eq!(state.title.as_deref(), Some("A window"));
        assert_eq!(state.window_offset, Some(WindowPoint { x: 10, y: 20 }));
        let size = WindowSize {
            width: 200,
            height: 100,
        };
        assert_eq!(state.window_size, Some(size));
    }

    #[test]
    fn nothing_is_said_twice() {
        let time = Instant::now();
        let mut told = None;
        update(1, &mut told, &shown(200), time);
        assert_eq!(update(1, &mut told, &shown(200), time), (None, None));
    }

    #[test]
    fn a_size_waits_until_the_client_takes_it() {
        let time = Instant::now();
        let mut told = None;
        update(1, &mut told, &shown(200), time);
        let soon = time + Duration::from_millis(300);
        let (order, retry) = update(1, &mut told, &shown(300), soon);
        assert_eq!(order, None);
        let retry = retry.expect("it has to be sent later");
        let (order, retry) = update(1, &mut told, &shown(300), retry);
        assert_eq!(state(order).1.window_size.expect("a size").width, 300);
        assert_eq!(retry, None);
    }

    #[test]
    fn a_move_does_not_wait_for_a_size() {
        let time = Instant::now();
        let mut told = None;
        update(1, &mut told, &shown(200), time);
        let mut moved = shown(300);
        moved.area.loc.x = 50;
        let (order, retry) = update(1, &mut told, &moved, time);
        let state = state(order).1;
        assert_eq!(state.window_offset, Some(WindowPoint { x: 50, y: 20 }));
        assert_eq!(state.window_size, None);
        assert!(retry.is_some());
    }

    #[test]
    fn a_move_by_the_client_is_settled_once() {
        let time = Instant::now();
        let mut told = None;
        update(1, &mut told, &shown(200), time);
        told.as_mut().expect("told").seen_by_client(time);
        let time = time + PLACING;
        let mut moved = shown(200);
        moved.area.loc.x = 50;
        let told_client = told.as_mut().expect("told");
        assert!(told_client.moved_by_client(moved.area, time));
        let (order, retry) = update(1, &mut told, &moved, time);
        assert_eq!(order, None, "the user may still be dragging");
        let time = retry.expect("it has to be settled later");
        let (order, retry) = update(1, &mut told, &moved, time);
        let state = state(order).1;
        assert_eq!(state.window_offset, Some(WindowPoint { x: 50, y: 20 }));
        assert_eq!(state.window_size, None);
        assert_eq!(retry, None);
        assert_eq!(update(1, &mut told, &moved, time), (None, None));
    }

    #[test]
    fn a_place_does_not_bring_back_an_old_size() {
        let time = Instant::now();
        let mut told = None;
        update(1, &mut told, &shown(200), time);
        told.as_mut().expect("told").seen_by_client(time);
        // Snapped to an edge, soon after we have sent a size.
        let time = time + PLACING;
        let mut snapped = shown(700);
        let told_client = told.as_mut().expect("told");
        assert!(told_client.moved_by_client(snapped.area, time));
        assert_eq!(update(1, &mut told, &snapped, time), (None, None));
        snapped.area.loc.x = 50;
        let (order, retry) = update(1, &mut told, &snapped, time);
        assert_eq!(order, None, "xfreerdp3 would ignore the size");
        let retry = retry.expect("it has to wait");
        let state = state(update(1, &mut told, &snapped, retry).0).1;
        assert_eq!(state.window_size.expect("a size").width, 700);
        assert_eq!(state.window_offset, Some(WindowPoint { x: 50, y: 20 }));
    }

    #[test]
    fn a_drag_that_ends_without_a_word_is_settled_with_a_size() {
        let time = Instant::now();
        let mut told = None;
        update(1, &mut told, &shown(200), time);
        let time = time + SIZE_HOLD;
        let ended = told.as_mut().expect("told");
        ended.resized_by_client(shown(200).area, time);
        let state = state(update(1, &mut told, &shown(200), time).0).1;
        assert_eq!(state.window_size.expect("a size").width, 200);
        assert_eq!(state.window_offset, Some(WindowPoint { x: 10, y: 20 }));
    }

    #[test]
    fn an_answer_to_an_earlier_order_does_not_count() {
        let time = Instant::now();
        let mut told = None;
        update(1, &mut told, &shown(200), time);
        told.as_mut().expect("told").seen_by_client(time);
        let time = time + PLACING;
        let mut moved = shown(200);
        let mut echo = moved.area;
        moved.area.loc.x = 90;
        echo.loc.x = 50;
        update(1, &mut told, &moved, time);
        assert!(!told.as_mut().expect("told").moved_by_client(echo, time));
        let (order, _) = update(1, &mut told, &moved, time + MOVING);
        let offset = state(order).1.window_offset;
        assert_eq!(offset, Some(WindowPoint { x: 90, y: 20 }));
        told.as_mut().expect("told").handed_over();
        assert!(told.as_mut().expect("told").moved_by_client(echo, time));
        // The window manager may only have stopped for a moment.
        moved.area = echo;
        let (order, _) = update(1, &mut told, &moved, time + MOVING);
        assert_eq!(order, None);
        assert!(update(1, &mut told, &moved, time + HANDED).0.is_some());
    }

    #[test]
    fn a_late_answer_with_the_old_size_does_not_undo_an_order() {
        let time = Instant::now();
        let mut told = None;
        update(1, &mut told, &shown(200), time);
        told.as_mut().expect("told").seen_by_client(time);
        // The app is slow, so the place goes first.
        let time = time + SIZE_HOLD;
        let mut snapped = shown(200);
        snapped.area.loc.x = 700;
        update(1, &mut told, &snapped, time);
        let old = snapped.area;
        let time = time + PLACING;
        snapped.area.size.w = 700;
        let (order, _) = update(1, &mut told, &snapped, time);
        assert!(state(order).1.window_size.is_some());
        let late = time + Duration::from_millis(800);
        let told_client = told.as_mut().expect("told");
        assert!(!told_client.moved_by_client(old, late));
        assert_eq!(told_client.shown.area, snapped.area);
        // The user can put it at the other edge, where it has the old size.
        assert!(told_client.moved_by_client(shown(200).area, late));
    }

    #[test]
    fn a_window_manager_that_keeps_the_old_size_gets_its_way() {
        let time = Instant::now();
        let mut told = None;
        update(1, &mut told, &shown(200), time);
        told.as_mut().expect("told").seen_by_client(time);
        let time = time + SIZE_HOLD;
        update(1, &mut told, &shown(700), time);
        let told = told.as_mut().expect("told");
        assert!(!told.moved_by_client(shown(200).area, time + PLACING));
        assert!(told.moved_by_client(shown(200).area, time + RESIZING));
    }

    #[test]
    fn the_client_does_not_choose_the_first_place() {
        let time = Instant::now();
        let mut told = None;
        update(1, &mut told, &shown(200), time);
        let soon = time + Duration::from_millis(5);
        let area = shown(500).area;
        assert!(!told.as_mut().expect("told").moved_by_client(area, soon));
        let (order, _) = update(1, &mut told, &shown(200), soon + MOVING);
        let offset = state(order).1.window_offset;
        assert_eq!(offset, Some(WindowPoint { x: 10, y: 20 }));
    }

    #[test]
    fn a_slow_client_does_not_choose_the_first_place_either() {
        let start = Instant::now();
        let mut told = None;
        update(1, &mut told, &shown(200), start);
        let told = told.as_mut().expect("told");
        let area = shown(500).area;
        let slow = Duration::from_secs(2);
        assert!(!told.moved_by_client(area, start + slow));
        told.seen_by_client(start + slow);
        assert!(!told.moved_by_client(area, start + slow));
        // Now the user has moved it.
        assert!(told.moved_by_client(area, start + slow + PLACING));
    }
}
