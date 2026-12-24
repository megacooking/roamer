//! Windows that the user drags, snaps or resizes.
//!
//! We move them ourselves, also for a client that is far away. So all apps snap alike,
//! whatever the client's desktop does. If the host's owner wants the client's window
//! manager to do it instead, `hand.rs` does the rest. Only a window that is resized is
//! always left to an RDP client, because xfreerdp3 takes only one size a second from us.

use std::time::Instant;

use clap::ValueEnum;
use ironrdp_pdu::window::WindowingOrder;
use ironrdp_rail::{LocalMoveSizePdu, MoveSizeType, RailPdu};
use roamer_protocol::stream::ToClient;
use smithay::utils::{Logical, Point, Rectangle, SERIAL_COUNTER, Size};

use crate::{
    hand,
    link::Link,
    present::ToPresenter,
    preview,
    shown::{self, Mode},
    snap::{self, Arrow, Edges, Place},
    state::{CASCADE, State, clamp},
    stream,
    window::Window,
};

/// How far the pointer goes before a click becomes a drag.
pub const DRAG_START: i32 = 8;

/// Who moves the windows that the user drags, and snaps them to the edges of the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Snapping {
    /// The host, the same way for every client
    Host,
    /// The window manager of the client, with its own settings
    Client,
}

/// The user drags a window.
pub enum Drag {
    Host(Move),
    Client(hand::Move),
}

/// We move the window, and snap it.
pub struct Move {
    pub window: u32,
    /// Where the window was at the start.
    pub from: Point<i32, Logical>,
    /// Where the pointer is in the window.
    inside: Point<i32, Logical>,
    /// Where the pointer was at the start.
    start: Point<i32, Logical>,
    /// Where the window was at the start, or before it was snapped.
    normal: Rectangle<i32, Logical>,
    /// The pointer went so far that this is no click.
    is_drag: bool,
    /// Where the window goes if the user lets go now, and of which screen.
    target: Option<(Place, Rectangle<i32, Logical>)>,
    /// When the client may hear of another place.
    pub next: Option<Instant>,
}

/// The frame that shows where the dragged window would go.
pub struct Preview {
    /// An RDP client knows it as a window.
    pub id: u32,
    pub area: Rectangle<i32, Logical>,
}

/// The client resizes this window by itself, because it takes only one size a
/// second from us.
pub struct Resize {
    window: u32,
    edge: MoveSizeType,
    /// Where the pointer and the window were at the start.
    pointer: Point<i32, Logical>,
    area: Rectangle<i32, Logical>,
}

impl Resize {
    /// Where the window is after the pointer went to `pointer`.
    fn result(
        &self,
        pointer: Point<i32, Logical>,
        min_size: Size<i32, Logical>,
    ) -> Rectangle<i32, Logical> {
        let start = self.area;
        let way = pointer - self.pointer;
        let (left, right) = match self.edge {
            MoveSizeType::Left | MoveSizeType::TopLeft | MoveSizeType::BottomLeft => (way.x, 0),
            MoveSizeType::Right | MoveSizeType::TopRight | MoveSizeType::BottomRight => (0, way.x),
            _ => (0, 0),
        };
        let (top, bottom) = match self.edge {
            MoveSizeType::Top | MoveSizeType::TopLeft | MoveSizeType::TopRight => (way.y, 0),
            MoveSizeType::Bottom | MoveSizeType::BottomLeft | MoveSizeType::BottomRight => {
                (0, way.y)
            }
            _ => (0, 0),
        };
        // The edge that does not move stays where it is.
        let left = left.min(start.size.w - min_size.w.max(1));
        let top = top.min(start.size.h - min_size.h.max(1));
        let width = (start.size.w - left + right).max(min_size.w).max(1);
        let height = (start.size.h - top + bottom).max(min_size.h).max(1);
        Rectangle::new(start.loc + Point::from((left, top)), (width, height).into())
    }
}

impl State {
    pub fn start_move(&mut self, id: u32) {
        let Some(window) = self.window(id) else {
            return;
        };
        if self.buttons.is_empty() || window.mode == Mode::Fullscreen {
            return;
        }
        let decides = self.places_windows();
        if let Some(viewer) = self.link.as_ref().and_then(Link::stream)
            && !decides
        {
            return viewer.tell(&ToClient::Move(id));
        }
        let pointer = self.pointer.clone();
        // An app may take a while to ask for this.
        let start = pointer
            .grab_start_data()
            .map_or(pointer.current_location(), |press| press.location)
            .to_i32_round();
        let area = self.area(window);
        let inside = start - area.loc;
        self.moving = Some(if decides {
            Drag::Host(Move {
                window: id,
                from: area.loc,
                inside,
                start,
                normal: window.off_edges().unwrap_or(area),
                is_drag: false,
                target: None,
                next: None,
            })
        } else {
            Drag::Client(hand::Move::new(id, inside, start))
        });
        // The app gets nothing more of this drag.
        let (serial, time) = (SERIAL_COUNTER.next_serial(), self.time());
        pointer.unset_grab(self, serial, time);
    }

    /// Moves the window that the user drags. Returns whether there is one.
    pub fn continue_move(&mut self, pointer: Point<i32, Logical>) -> bool {
        let change = match &mut self.moving {
            None => return false,
            Some(Drag::Client(_)) => return self.continue_handing(pointer),
            Some(Drag::Host(change)) => change,
        };
        let id = change.window;
        let window = self.windows.iter_mut().find(|window| window.id == id);
        let Some(window) = window.filter(|window| window.mode != Mode::Fullscreen) else {
            self.moving = None;
            return false;
        };
        let way = pointer - change.start;
        change.is_drag |= way.x.abs().max(way.y.abs()) >= DRAG_START;
        if let Some(normal) = window.off_edges() {
            if !change.is_drag {
                return true;
            }
            // It shrinks around the pointer.
            let (width, height) = (normal.size.w, normal.size.h);
            change.inside.x = change.inside.x * width / window.size.w.max(1);
            change.inside.y = change.inside.y.min(height - 1);
            window.snapped = None;
            window.mode = Mode::Normal;
            window.changed = true;
            window.take(normal);
        }
        window.position = pointer - change.inside;
        change.target = (change.is_drag && window.is_flexible())
            .then(|| snap::target(pointer, &self.screens))
            .flatten()
            .filter(|(place, room)| *place != Place::Whole || window.can_fill(*room));
        true
    }

    /// The user has let go of the window that he dragged.
    pub fn finish_move(&mut self, pointer: Point<i32, Logical>) {
        if let Some(Drag::Client(_)) = self.moving {
            return self.finish_handing(pointer);
        }
        self.continue_move(pointer);
        let Some(Drag::Host(change)) = self.moving.take() else {
            return;
        };
        let Some((place, room)) = change.target else {
            return self.keep_reachable(change.window);
        };
        // A window that comes from another screen goes back to where it was dropped.
        let mut normal = change.normal;
        if self.room(normal) != room {
            normal.loc = pointer - change.inside;
        }
        let Some(window) = self.window_mut(change.window) else {
            return;
        };
        match place {
            Place::Part(edges) => window.snap(edges, room, normal),
            Place::Whole => {
                window.normal = Some(normal);
                window.mode = Mode::Maximized;
                window.changed = true;
                window.take(window.area_in(place, room));
            }
        }
    }

    /// Where the pointer has a window that we move, once that has begun.
    pub fn held(&self) -> Option<(u32, i32, i32)> {
        let Some(Drag::Host(change)) = &self.moving else {
            return None;
        };
        let window = self.window(change.window)?;
        let is_free = window.off_edges().is_none();
        is_free.then_some((window.id, change.inside.x, change.inside.y))
    }

    /// Nobody could take hold of a title bar that is under a panel.
    fn keep_reachable(&mut self, id: u32) {
        let Some(area) = self.window(id).map(|window| self.area(window)) else {
            return;
        };
        let room = self.room(area);
        if let Some(window) = self.window_mut(id)
            && window.off_edges().is_none()
        {
            let last = room.loc.y + room.size.h - CASCADE;
            window.position.y = area.loc.y.min(last).max(room.loc.y + window.frame.top);
        }
    }

    /// The window with the keyboard, if it can be snapped.
    fn snappable(&self) -> Option<&Window> {
        let focus = self.keyboard.current_focus()?;
        let has_focus = |window: &&Window| window.focus().as_ref() == Some(&focus);
        let window = self.windows.iter().find(has_focus)?;
        (self.places_windows() && window.is_flexible() && window.mode != Mode::Fullscreen)
            .then_some(window)
    }

    /// Whether an arrow key would do something with [`State::snap_with`].
    pub fn can_snap(&self) -> bool {
        self.snappable().is_some()
    }

    /// Snaps the window that has the keyboard.
    pub fn snap_with(&mut self, arrow: Arrow) {
        let Some(window) = self.snappable() else {
            return;
        };
        let (id, area) = (window.id, self.area(window));
        let room = self.room(area);
        let normal = window.off_edges().unwrap_or(area);
        let now = window.snapped.as_ref().and_then(|snapped| snapped.edges);
        let now = now.filter(|_| window.mode == Mode::Normal);
        self.moving = None;
        let Some(window) = self.window_mut(id) else {
            return;
        };
        window.mode = Mode::Normal;
        window.changed = true;
        match Edges::after(now, arrow) {
            Some(edges) => window.snap(edges, room, normal),
            None => {
                window.snapped = None;
                window.take(normal);
            }
        }
    }

    /// Where the dragged window would go, with its frame.
    pub fn preview_area(&self) -> Option<Rectangle<i32, Logical>> {
        let Some(Drag::Host(change)) = &self.moving else {
            return None;
        };
        let window = self.window(change.window)?;
        let (place, room) = change.target?;
        Some(window.frame.around(window.area_in(place, room)))
    }

    /// Shows a frame at the place where the dragged window would go.
    pub fn show_preview(&mut self, orders: &mut Vec<WindowingOrder>) {
        let area = self.preview_area();
        if let Some(preview) = &self.preview
            && Some(preview.area) == area
        {
            // In Windows it is bound to the dragged window, and moves with it. The client
            // takes a place only if it is not the one before.
            if !orders.is_empty() && !self.link.as_ref().is_some_and(Link::is_xfreerdp) {
                let mut beside = preview.area;
                beside.loc.x += 1;
                orders.push(shown::placed(preview.id, beside));
                orders.push(shown::placed(preview.id, preview.area));
            }
            return;
        }
        if let Some(old) = self.preview.take() {
            orders.push(shown::deleted(old.id));
            let _ = self.presenter.send(ToPresenter::Remove(old.id));
        }
        let Some(area) = area else { return };
        // xfreerdp3 would not take another size for the same one so soon.
        let id = self.next_id;
        self.next_id += 1;
        orders.push(shown::preview(id, area));
        let _ = self
            .presenter
            .send(ToPresenter::Frame(preview::frame(id, area.size)));
        self.preview = Some(Preview { id, area });
    }

    // ---- Resizing ----

    /// Lets the client's window manager resize a window.
    pub fn start_resize(&mut self, id: u32, edge: MoveSizeType) {
        if let Some(viewer) = self.link.as_ref().and_then(Link::stream) {
            if let Some(edge) = stream::edge(edge) {
                viewer.tell(&ToClient::Resize(id, edge));
            }
            return;
        }
        let Some(window) = self.window(id) else {
            return;
        };
        let change = Resize {
            window: id,
            edge,
            pointer: self.pointer.current_location().to_i32_round(),
            area: self.area(window),
        };
        self.tell_resize(&change, true, change.pointer);
        self.resizing = Some(change);
    }

    /// The user has let go of the window.
    pub fn finish_drag(&mut self) {
        let pointer = self.pointer.current_location().to_i32_round();
        self.finish_move(pointer);
        let Some(change) = self.resizing.take() else {
            return;
        };
        // The client says only that the button is up.
        self.tell_resize(&change, false, pointer);
        let room = self.room(change.area);
        let Some(window) = self.window_mut(change.window) else {
            return;
        };
        if window.mode == Mode::Normal && pointer != change.pointer {
            let area = change.result(pointer, window.size_limits().0);
            if let Some(told) = &mut window.told {
                told.resized_by_client(area, Instant::now());
            }
            window.take_area(area, room);
        }
    }

    fn tell_resize(&self, change: &Resize, is_start: bool, pointer: Point<i32, Logical>) {
        let pointer = pointer + self.origin();
        if let Some(link) = &self.link {
            link.rail(&RailPdu::LocalMoveSize(LocalMoveSizePdu {
                window_id: change.window,
                is_start,
                move_size_type: change.edge,
                x: clamp(pointer.x),
                y: clamp(pointer.y),
            }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dragged(edge: MoveSizeType, x: i32, y: i32) -> (i32, i32, i32, i32) {
        let change = Resize {
            window: 1,
            edge,
            pointer: (150, 110).into(),
            area: Rectangle::new((100, 100).into(), (400, 300).into()),
        };
        let end = change.pointer + Point::from((x, y));
        let area = change.result(end, (50, 60).into());
        (area.loc.x, area.loc.y, area.size.w, area.size.h)
    }

    #[test]
    fn an_edge_follows_the_pointer() {
        assert_eq!(dragged(MoveSizeType::Right, 10, 99), (100, 100, 410, 300));
        assert_eq!(dragged(MoveSizeType::TopLeft, 10, 20), (110, 120, 390, 280));
    }

    #[test]
    fn an_edge_stops_at_the_smallest_size() {
        assert_eq!(dragged(MoveSizeType::Left, 999, 0), (450, 100, 50, 300));
        assert_eq!(dragged(MoveSizeType::Bottom, 0, -999), (100, 100, 400, 60));
    }
}
