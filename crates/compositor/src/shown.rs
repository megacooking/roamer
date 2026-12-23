//! What a client knows about a window, and the orders that change it.
//!
//! A window is described by a [`Shown`]. The client is told only what differs
//! from the last [`Shown`] it got, so a client that just connected, and knows
//! nothing, needs no code of its own.

use std::time::{Duration, Instant};

use ironrdp_pdu::{
    geometry::ExclusiveRectangle,
    window::{
        ShowState, WindowOrder, WindowOrderBody, WindowPoint, WindowSize, WindowState, WindowStyle,
        WindowingOrder,
    },
};
use smithay::utils::{Logical, Point, Rectangle, Size};

/// xfreerdp3 ignores a window size that comes within a second of the one
/// before. The rest is for the network.
const SIZE_HOLD: Duration = Duration::from_millis(1200);
/// How long the client takes to put a new window in its place.
const PLACING: Duration = Duration::from_millis(500);
/// The client says more often than this where a window is that the user drags.
const MOVING: Duration = Duration::from_millis(200);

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
    since: Instant,
    sized: Instant,
    /// The client may have the window elsewhere. At this time it gets an order
    /// that settles it.
    unsure: Option<Instant>,
}

impl Told {
    /// The client says where the window is now. Returns whether that counts.
    pub fn moved_by_client(&mut self, area: Rectangle<i32, Logical>, time: Instant) -> bool {
        // The client's window manager puts a new window somewhere, and then the
        // client moves it to where we want it, but tells only the first.
        let counts = time >= self.since + PLACING;
        if counts {
            self.shown.area = area;
        }
        // Not while the user still drags it.
        self.unsure = Some(time + MOVING);
        counts
    }

    /// The client has resized the window to about this.
    pub fn resized_by_client(&mut self, area: Rectangle<i32, Logical>, time: Instant) {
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
) -> (Option<WindowingOrder>, Option<Instant>) {
    let is_new = told.is_none();
    let old = told.get_or_insert_with(|| Told {
        shown: now.clone(),
        since: time,
        sized: time,
        unsure: None,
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
    if is_new || settle || old.shown.area.size != area.size {
        if is_new || time >= old.sized + SIZE_HOLD {
            set_size(&mut state, area.size);
            old.sized = time;
        } else {
            later(old.sized + SIZE_HOLD);
            area.size = old.shown.area.size;
        }
    }
    if is_new || settle || old.shown.area.loc != area.loc {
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

/// The client clips a window to its visible part, so that changes with the size.
fn set_size(state: &mut WindowState, size: Size<i32, Logical>) {
    let width = size.w.unsigned_abs();
    let height = size.h.unsigned_abs();
    let whole = ExclusiveRectangle {
        left: 0,
        top: 0,
        right: u16::try_from(width).unwrap_or(u16::MAX),
        bottom: u16::try_from(height).unwrap_or(u16::MAX),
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
    fn a_change_made_by_the_client_is_settled_once() {
        let time = Instant::now();
        let mut told = None;
        update(1, &mut told, &shown(200), time);
        let time = time + SIZE_HOLD;
        let area = shown(500).area;
        assert!(told.as_mut().expect("told").moved_by_client(area, time));
        let (order, retry) = update(1, &mut told, &shown(500), time);
        assert_eq!(order, None, "the user may still be dragging");
        let time = retry.expect("it has to be settled later");
        let (order, retry) = update(1, &mut told, &shown(500), time);
        let state = state(order).1;
        assert_eq!(state.window_offset, Some(WindowPoint { x: 10, y: 20 }));
        assert_eq!(state.window_size.expect("a size").width, 500);
        assert_eq!(retry, None);
        assert_eq!(update(1, &mut told, &shown(500), time), (None, None));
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
}
