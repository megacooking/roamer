//! The usual way to drag a window: an RDP client's window manager moves it, and may snap it
//! to an edge of the screen. We only bring the window to the pointer and hand the drag
//! over. We never snap here, or both would.

use std::time::{Duration, Instant};

use ironrdp_rail::{LocalMoveSizePdu, MinMaxInfoPdu, MoveSizeType, RailPdu};
use smithay::utils::{Logical, Point, Rectangle};
use tracing::debug;

use crate::{
    drag::{DRAG_START, Drag},
    input::BUTTON_LEFT,
    link::Link,
    shown::{HANDED, Mode},
    state::{State, clamp},
    window::RESIZE_TIME,
};

/// While a drag that we have started goes on, xfreerdp3 does not say where the
/// window is, not even at the end. After we have ended it, it does, and the
/// window manager drags on. But if we end it before the window manager has moved
/// the window for the first time, xfreerdp3 stops the drag. It nearly always says
/// by itself that this is done. This is for when it does not.
const HANDING_OVER: Duration = Duration::from_secs(1);
/// xfreerdp3 takes a drag for begun once its window manager says where the window is, and
/// stops it at our end otherwise. Openbox says so only at the end, or when we ask for it.
const ASKING: Duration = Duration::from_millis(50);
/// How long the client's window manager may take to move a window. xfreerdp3
/// begins a drag where the window is, not where it has asked for it to be.
const APPLYING: Duration = Duration::from_millis(20);
/// How long the client's window manager may take to bring a window off an edge.
const SETTLING: Duration = Duration::from_millis(150);
/// What the client said about the pointer before it knew of the drag is here by
/// then, also over a slow network.
const IN_FLIGHT: Duration = Duration::from_millis(500);

/// The user drags a window, and the client is to do it.
pub struct Move {
    pub window: u32,
    /// Where the pointer is in the window.
    inside: Point<i32, Logical>,
    /// Where the pointer was at the start.
    start: Point<i32, Logical>,
    /// When the client has the window off the edges of the screen.
    settled: Instant,
    hand: Hand,
}

/// Who moves the window.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Hand {
    /// We do. It may still be a click.
    Ours,
    /// xfreerdp3 has the window where the pointer is. At this time its window
    /// manager has put it there, too.
    Placed { at: Instant },
    /// We do, until the client has the window where the pointer is.
    Ready,
    /// The client's window manager does, so it can snap the window to an edge.
    /// xfreerdp3 needs our part to end at some time, and until then to be asked for the
    /// place of the window. With others it ends when the button is up.
    Theirs { until: Option<Until> },
    /// The client's window manager still does, and our part has ended. Next the
    /// client says where the window is. If it only says where the pointer is, and
    /// that is not from before this time, the button was already up.
    Ended { stale: Instant },
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Until {
    end: Instant,
    ask: Instant,
}

impl Move {
    pub fn new(window: u32, inside: Point<i32, Logical>, start: Point<i32, Logical>) -> Self {
        Self {
            window,
            inside,
            start,
            settled: Instant::now(),
            hand: Hand::Ours,
        }
    }

    /// Our part is over, and the client is about to say where the window is.
    pub fn has_ended(&self) -> bool {
        matches!(self.hand, Hand::Ended { .. })
    }
}

impl State {
    fn handed(&mut self) -> Option<&mut Move> {
        match &mut self.moving {
            Some(Drag::Client(change)) => Some(change),
            _ => None,
        }
    }

    /// Moves the window until the client does. Returns whether there is still a drag.
    pub fn continue_handing(&mut self, pointer: Point<i32, Logical>) -> bool {
        let Some(Drag::Client(change)) = &mut self.moving else {
            return false;
        };
        let id = change.window;
        let is_xfreerdp = self.link.as_ref().is_some_and(Link::is_xfreerdp);
        let Some(window) = self.windows.iter_mut().find(|window| window.id == id) else {
            return false;
        };
        match change.hand {
            Hand::Ready if is_xfreerdp => return true,
            Hand::Ours | Hand::Ready => {}
            Hand::Placed { .. } | Hand::Theirs { .. } => return true,
            Hand::Ended { stale } if Instant::now() < stale => return true,
            Hand::Ended { .. } => {
                self.finish_handing(pointer);
                return false;
            }
        }
        let now = Instant::now();
        let way = pointer - change.start;
        let is_drag = way.x.abs().max(way.y.abs()) >= DRAG_START;
        let width = window.off_edges().map(|normal| normal.size.w);
        if let Some(width) = width {
            if !is_drag {
                return true;
            }
            // It shrinks around the pointer.
            change.inside.x = change.inside.x * width / window.size.w.max(1);
            change.settled = now + SETTLING;
        }
        // The drag has to begin with an order that moves the window, so not
        // before one can.
        if is_drag && now >= change.settled && window.is_resizable() {
            if !is_xfreerdp {
                change.hand = Hand::Ready;
            } else if let Some(told) = &window.told
                && told.shown.area.size == window.size
            {
                change.hand = Hand::Placed { at: now + APPLYING };
            }
        }
        let position = pointer - change.inside;
        if width.is_some() {
            window.resizing = Some(now + RESIZE_TIME);
            window.unsnap();
            self.set_mode(id, Mode::Normal);
        }
        if let Some(window) = self.window_mut(id) {
            window.position = position;
        }
        true
    }

    /// Gives a dragged window to the client's window manager, and later ends our
    /// part of it. Returns when to ask again.
    pub fn hand_over(&mut self, now: Instant) -> Option<Instant> {
        let link = self.link.clone()?;
        let change = self.handed()?;
        let (id, hand, start) = (change.window, change.hand, change.start);
        let Some(window) = self.window(id) else {
            self.moving = None;
            return None;
        };
        let area = self.area(window);
        match hand {
            Hand::Placed { at } if at > now => return Some(at),
            Hand::Placed { .. } => {
                self.handed()?.hand = Hand::Ready;
                self.window_mut(id)?.position.x += 1;
                return Some(now);
            }
            Hand::Theirs { until: Some(until) } if until.end > now => {
                if until.ask > now {
                    return Some(until.ask);
                }
                let ask = now + ASKING;
                let until = Some(Until { ask, ..until });
                self.handed()?.hand = Hand::Theirs { until };
                self.ask_for_place(id);
                return Some(ask);
            }
            Hand::Theirs { until: Some(_) } => {
                self.tell_move(id, None);
                let change = self.moving.take()?;
                // The client may not say when it is up.
                self.button(BUTTON_LEFT, false);
                self.moving = Some(change);
                let stale = now + IN_FLIGHT;
                self.handed()?.hand = Hand::Ended { stale };
            }
            Hand::Ready if self.play.window.is_none() => {
                let told = window.told.as_ref();
                if told.is_none_or(|told| told.shown.area != area) {
                    return None;
                }
                let until = link.is_xfreerdp().then(|| Until {
                    end: now + HANDING_OVER,
                    ask: now + ASKING,
                });
                let change = self.handed()?;
                change.hand = Hand::Theirs { until };
                let inside = change.inside;
                if !link.is_xfreerdp() {
                    // It adds the way of the window to where the button was pressed.
                    change.inside = start - area.loc;
                }
                self.pressed = None;
                if let Some(told) = self.window_mut(id).and_then(|it| it.told.as_mut()) {
                    told.handed_over();
                }
                self.tell_move(id, Some(inside));
                return until.map(|until| until.ask);
            }
            _ => {}
        }
        None
    }

    /// The button is up before our part of the drag was over.
    pub fn finish_handing(&mut self, pointer: Point<i32, Logical>) {
        let Some(Drag::Client(change)) = self.moving.take() else {
            return;
        };
        match change.hand {
            Hand::Ours => return,
            Hand::Placed { .. } | Hand::Ready => {
                if let Some(window) = self.window_mut(change.window) {
                    window.position = pointer - change.inside;
                }
                return;
            }
            Hand::Theirs { .. } => self.tell_move(change.window, None),
            Hand::Ended { .. } => {}
        }
        let is_exact = self.link.as_ref().is_some_and(|link| !link.is_xfreerdp());
        let place = pointer - change.inside;
        let size = self.window(change.window).map(|window| window.size);
        let area = Rectangle::new(place, size.unwrap_or_default());
        let room = self.room(area);
        if let Some(window) = self.window_mut(change.window)
            && window.mode == Mode::Normal
        {
            if is_exact {
                window.position = place;
                if let Some(told) = &mut window.told {
                    told.moved_by_client(area, Instant::now());
                }
                return;
            }
            // It says that the button is up when the drag has only begun, and ignores places
            // until it knows that our part is over.
            if let Some(told) = &mut window.told {
                told.resized_by_client(area, Instant::now() + HANDED);
            }
            window.take_area(area, room);
        }
    }

    /// Lets the client's window manager say where the window is. New limits for the size do
    /// that, and these are none. xfreerdp3 takes them in order with the start of a drag, but
    /// ignores new places.
    fn ask_for_place(&self, id: u32) {
        const MAX: i16 = i16::MAX;
        if let Some(link) = &self.link {
            link.rail(&RailPdu::MinMaxInfo(MinMaxInfoPdu {
                window_id: id,
                values: [MAX, MAX, 0, 0, 1, 1, MAX, MAX],
            }));
        }
    }

    /// Starts a drag with where the pointer is in the window, or ends it.
    fn tell_move(&self, id: u32, inside: Option<Point<i32, Logical>>) {
        let at = inside.unwrap_or_default();
        debug!(id, ?inside, "the client's window manager drags");
        if let Some(link) = &self.link {
            link.rail(&RailPdu::LocalMoveSize(LocalMoveSizePdu {
                window_id: id,
                is_start: inside.is_some(),
                move_size_type: MoveSizeType::Move,
                x: clamp(at.x),
                y: clamp(at.y),
            }));
        }
    }
}
