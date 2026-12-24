//! The windows of a session, and what is new in each of them.

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use ironrdp_rail::MoveSizeType;
use smithay::{
    backend::renderer::utils::{Buffer, CommitCounter, RendererSurfaceStateUserData, SurfaceView},
    desktop::{
        WindowSurfaceType,
        utils::{bbox_from_surface_tree, under_from_surface_tree},
    },
    reexports::{
        wayland_protocols::xdg::{
            decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecorationMode,
            shell::server::xdg_toplevel,
        },
        wayland_server::{Resource, backend::ObjectId, protocol::wl_surface::WlSurface},
    },
    utils::{Logical, Point, Rectangle, Size},
    wayland::{
        compositor::{TraversalAction, with_states, with_surface_tree_upward},
        shell::xdg::{PopupSurface, SurfaceCachedState, ToplevelSurface},
    },
    xwayland::X11Surface,
};
use tracing::warn;

use crate::{
    focus::Focus,
    pace::Pace,
    pixels::{Layer, Pixels},
    present::Frame,
    shown::{Mode, Role, Shown, Told},
    title::{self, Part, TitleBar},
};

/// How much of the edge of a window is for resizing it.
const HANDLE: i32 = 4;
/// How long an app may take to draw itself in a new size.
pub const RESIZE_TIME: Duration = Duration::from_millis(500);

const EDGES: [xdg_toplevel::State; 4] = [
    xdg_toplevel::State::TiledLeft,
    xdg_toplevel::State::TiledRight,
    xdg_toplevel::State::TiledTop,
    xdg_toplevel::State::TiledBottom,
];

pub struct Snapped {
    edges: Vec<xdg_toplevel::State>,
    /// The size that it had before.
    pub normal: Size<i32, Logical>,
}

pub enum Kind {
    Toplevel(ToplevelSurface),
    Popup(PopupSurface),
    X11(X11Surface),
}

pub struct Window {
    pub id: u32,
    pub kind: Kind,
    /// The window that this one belongs to.
    pub owner: Option<u32>,
    /// Of a popup, this is relative to its owner.
    pub position: Point<i32, Logical>,
    /// Without what the app has drawn around it, such as a shadow. It is empty
    /// as long as there is nothing to show.
    pub size: Size<i32, Logical>,
    pub mode: Mode,
    /// The mode is what it comes back to.
    pub minimized: bool,
    pub title: String,
    /// It has the keyboard, or one of its menus has.
    active: bool,
    /// What the pointer is on in our title bar.
    hover: Option<Part>,
    /// Set while the client has it snapped to edges of the screen.
    pub snapped: Option<Snapped>,
    /// Where to go back to from another mode.
    pub normal: Option<Rectangle<i32, Logical>>,
    pub told: Option<Told>,
    /// Until then the app may still take the size that the client has given.
    pub resizing: Option<Instant>,
    /// What the presenter has of every surface.
    presented: HashMap<ObjectId, (CommitCounter, Rectangle<i32, Logical>)>,
    presented_bar: Option<TitleBar>,
    /// Something was committed since the last frame.
    pub changed: bool,
    /// The presenter still works on a frame.
    pub busy: bool,
    pub pace: Pace,
    /// Buffers that the app has replaced. It gets them back when it should draw,
    /// or else a game would draw frames that nobody sees and keep the GPU busy.
    pub replaced: Vec<Buffer>,
    /// What a client of our own knows.
    pub viewer_knows: Option<roamer_protocol::stream::Window>,
    /// The client's desktop draws the title bar, not we.
    pub framed_by_client: bool,
}

impl Window {
    pub fn new(id: u32, kind: Kind) -> Self {
        Self {
            id,
            kind,
            owner: None,
            position: Point::default(),
            size: Size::default(),
            mode: Mode::Normal,
            minimized: false,
            title: String::new(),
            active: false,
            hover: None,
            snapped: None,
            normal: None,
            told: None,
            resizing: None,
            presented: HashMap::new(),
            presented_bar: None,
            changed: false,
            busy: false,
            pace: Pace::default(),
            replaced: Vec::new(),
            viewer_knows: None,
            framed_by_client: false,
        }
    }

    pub fn surface(&self) -> Option<WlSurface> {
        match &self.kind {
            Kind::Toplevel(toplevel) => Some(toplevel.wl_surface().clone()),
            Kind::Popup(popup) => Some(popup.wl_surface().clone()),
            Kind::X11(surface) => surface.wl_surface(),
        }
    }

    pub fn focus(&self) -> Option<Focus> {
        match &self.kind {
            Kind::X11(surface) => Some(Focus::X11(surface.clone())),
            _ => self.surface().map(Focus::Wayland),
        }
    }

    pub fn is_popup(&self) -> bool {
        match &self.kind {
            Kind::Toplevel(_) => false,
            Kind::Popup(_) => true,
            Kind::X11(surface) => surface.is_override_redirect(),
        }
    }

    /// Whether the app wants a title bar from us.
    pub fn is_framed(&self) -> bool {
        let is_ours = match &self.kind {
            Kind::Toplevel(toplevel) => {
                toplevel.current_state().decoration_mode == Some(DecorationMode::ServerSide)
            }
            Kind::Popup(_) => false,
            Kind::X11(surface) => !surface.is_override_redirect() && !surface.is_decorated(),
        };
        is_ours && self.mode != Mode::Fullscreen
    }

    /// The height of the title bar that we draw, if we do.
    pub fn bar_height(&self) -> i32 {
        if self.is_framed() && !self.framed_by_client {
            title::HEIGHT
        } else {
            0
        }
    }

    pub fn is_resizable(&self) -> bool {
        let (min, max) = self.size_limits();
        !self.is_popup() && self.mode == Mode::Normal && (min != max || min.is_empty())
    }

    pub fn title_bar(&self) -> Option<TitleBar> {
        (self.bar_height() > 0).then(|| {
            let (min, max) = self.size_limits();
            TitleBar {
                text: self.title.clone(),
                width: self.size.w,
                active: self.active,
                maximized: self.mode == Mode::Maximized,
                is_dialog: self.owner.is_some(),
                is_resizable: min != max || min.is_empty(),
                hover: self.hover,
            }
        })
    }

    pub fn set_hover(&mut self, hover: Option<Part>) {
        self.changed |= self.hover != hover;
        self.hover = hover;
    }

    pub fn set_active(&mut self, active: bool) {
        self.changed |= self.active != active;
        self.active = active;
        match &self.kind {
            Kind::Toplevel(toplevel) => {
                toplevel.with_pending_state(|pending| {
                    if active {
                        pending.states.set(xdg_toplevel::State::Activated);
                    } else {
                        pending.states.unset(xdg_toplevel::State::Activated);
                    }
                });
                if toplevel.is_initial_configure_sent() {
                    toplevel.send_pending_configure();
                }
            }
            Kind::X11(surface) if !surface.is_override_redirect() => {
                if let Err(error) = surface.set_activated(active) {
                    warn!(%error, "could not tell an X11 window about the focus");
                }
            }
            Kind::Popup(_) | Kind::X11(_) => {}
        }
    }

    /// Whether the client knows about it.
    pub fn is_told(&self) -> bool {
        self.told.is_some() || self.viewer_knows.is_some()
    }

    pub fn is_shown(&self) -> bool {
        !self.size.is_empty()
    }

    /// The part of the surface that is the window itself.
    pub fn geometry(&self) -> Rectangle<i32, Logical> {
        let Some(surface) = self.surface() else {
            return Rectangle::default();
        };
        let whole = bbox_from_surface_tree(&surface, (0, 0));
        let chosen = with_states(&surface, |states| {
            let mut state = states.cached_state.get::<SurfaceCachedState>();
            state.current().geometry
        });
        chosen
            .and_then(|area| area.intersection(whole))
            .unwrap_or(whole)
    }

    /// `area` is where the window is on the desktop.
    pub fn shown(&self, mut area: Rectangle<i32, Logical>) -> Shown {
        // The place goes with the size.
        if let (Some(_), Some(told)) = (self.resizing, &self.told) {
            area = told.shown.area;
        }
        Shown {
            area,
            mode: self.mode,
            minimized: self.minimized,
            role: match (self.is_popup(), self.owner) {
                (true, _) => Role::Popup,
                (false, Some(_)) => Role::Dialog,
                (false, None) => Role::Window,
            },
            title: self.title.clone(),
            owner: self.owner,
        }
    }

    /// Finds the surface at a position relative to the window, and where that
    /// surface begins.
    pub fn surface_at(
        &self,
        position: Point<f64, Logical>,
    ) -> Option<(WlSurface, Point<f64, Logical>)> {
        let geometry = self.geometry();
        let bar = Point::from((0.0, f64::from(self.bar_height())));
        let position = position - bar;
        let mut inside = position;
        if position.y < 0.0 {
            return None;
        }
        if matches!(self.kind, Kind::Toplevel(_)) && self.mode == Mode::Normal {
            let start = Point::default() - geometry.loc;
            let whole = bbox_from_surface_tree(&self.surface()?, start);
            inside = onto_border(position, whole, geometry.size);
        }
        let (surface, start) = under_from_surface_tree(
            &self.surface()?,
            inside,
            Point::default() - geometry.loc,
            WindowSurfaceType::ALL,
        )?;
        Some((surface, start.to_f64() + (position - inside) + bar))
    }

    /// Finds the part of our frame at a position relative to the window.
    pub fn part_at(&self, position: Point<f64, Logical>) -> Option<Part> {
        let bar = self.title_bar()?;
        if self.is_resizable()
            && let Some(edge) = edge_at(position, self.size)
        {
            return Some(Part::Edge(edge));
        }
        (position.y < f64::from(title::HEIGHT)).then(|| bar.part_at(position.x))
    }

    /// The client has forgotten everything.
    pub fn forget(&mut self) {
        self.told = None;
        self.viewer_knows = None;
        self.presented.clear();
        self.presented_bar = None;
        self.changed = true;
    }

    /// Collects what is new since the last frame.
    pub fn frame(&mut self) -> Option<Frame> {
        let bar = Point::from((0, self.bar_height()));
        let start = bar - self.geometry().loc;
        let mut layers = Vec::new();
        let mut damage = Vec::new();
        let mut presented = HashMap::with_capacity(self.presented.len());
        with_surface_tree_upward(
            &self.surface()?,
            start,
            |_, states, parent: &Point<i32, Logical>| {
                let data = states.data_map.get::<RendererSurfaceStateUserData>();
                let view = data.and_then(|data| data.lock().ok()?.view());
                match view {
                    Some(view) => TraversalAction::DoChildren(*parent + view.offset),
                    None => TraversalAction::SkipChildren,
                }
            },
            |surface, states, parent| {
                let Some(data) = states.data_map.get::<RendererSurfaceStateUserData>() else {
                    return;
                };
                let Ok(state) = data.lock() else { return };
                let (Some(view), Some(buffer)) = (state.view(), state.buffer()) else {
                    return;
                };
                let area = Rectangle::new(*parent + view.offset, view.dst);
                let old = self.presented.get(&surface.id());
                match old {
                    Some((commit, old)) if *old == area => {
                        let changes = state.damage_since(Some(*commit));
                        let (scale, transform) = (state.buffer_scale(), state.buffer_transform());
                        damage.extend(changes.iter().filter_map(|change| {
                            let size = state.buffer_size()?.to_buffer(scale, transform);
                            let change = change.to_logical(scale, transform, &size);
                            project(change.to_f64(), &view, area)
                        }));
                    }
                    Some((_, old)) => damage.extend([*old, area]),
                    None => damage.push(area),
                }
                presented.insert(surface.id(), (state.current_commit(), area));
                let scale = f64::from(state.buffer_scale());
                layers.push(Layer {
                    pixels: Pixels::Buffer(buffer.clone()),
                    source: Rectangle::new(
                        view.src.loc.upscale(scale),
                        view.src.size.upscale(scale),
                    ),
                    area,
                    opaque: state
                        .opaque_regions()
                        .into_iter()
                        .flatten()
                        .map(|opaque| Rectangle::new(opaque.loc + area.loc, opaque.size))
                        .collect(),
                });
            },
            |_, _, _| true,
        );
        // A surface that is gone uncovers what was below it.
        for (id, (_, area)) in &self.presented {
            if !presented.contains_key(id) {
                damage.push(*area);
            }
        }
        self.presented = presented;
        let title_bar = self.title_bar();
        if title_bar != self.presented_bar {
            let height = title_bar.as_ref().or(self.presented_bar.as_ref());
            if height.is_some() {
                damage.push(Rectangle::from_size((self.size.w, title::HEIGHT).into()));
            }
            self.presented_bar.clone_from(&title_bar);
        }
        self.changed = false;
        let whole = Rectangle::from_size(self.size);
        let damage = merge(damage.iter().filter_map(|area| area.intersection(whole)));
        (!damage.is_empty()).then_some(Frame {
            window: self.id,
            size: self.size,
            layers,
            title_bar,
            damage,
            on_screen: None,
        })
    }

    /// The smallest and the largest size. Zero is no limit.
    pub fn size_limits(&self) -> (Size<i32, Logical>, Size<i32, Logical>) {
        let (min, max) = match &self.kind {
            Kind::Toplevel(toplevel) => with_states(toplevel.wl_surface(), |states| {
                let mut state = states.cached_state.get::<SurfaceCachedState>();
                (state.current().min_size, state.current().max_size)
            }),
            Kind::Popup(_) => Default::default(),
            Kind::X11(surface) => (
                surface.min_size().unwrap_or_default(),
                surface.max_size().unwrap_or_default(),
            ),
        };
        let with_bar = |mut size: Size<i32, Logical>| {
            if size.h > 0 {
                size.h += self.bar_height();
            }
            size
        };
        (with_bar(min), with_bar(max))
    }

    /// X11 apps need to know where they are.
    pub fn place_x11(&self, position: Point<i32, Logical>) {
        let Kind::X11(surface) = &self.kind else {
            return;
        };
        let area = surface.geometry();
        let position = position + Point::from((0, self.bar_height()));
        if area.loc != position && !surface.is_override_redirect() {
            let area = Rectangle::new(position, area.size);
            if let Err(error) = surface.configure(area) {
                warn!(%error, "could not place an X11 window");
            }
        }
    }

    /// Follows the client.
    pub fn take_area(&mut self, area: Rectangle<i32, Logical>, work_area: Rectangle<i32, Logical>) {
        self.position = area.loc;
        let is_resized = self.size != area.size;
        let before = self.snapped.take();
        if is_resized || before.is_some() {
            let edges = snapped_edges(area, work_area);
            let normal = before.map_or(self.size, |before| before.normal);
            self.snapped = (!edges.is_empty()).then_some(Snapped { edges, normal });
            self.configure(Some(area.size));
        }
        if is_resized {
            self.resizing = Some(Instant::now() + RESIZE_TIME);
        }
    }

    /// A viewer does not say to which edges.
    pub fn snapped_by_client(&mut self, snapped: bool) {
        let normal = self
            .snapped
            .take()
            .map_or(self.size, |before| before.normal);
        self.snapped = snapped.then_some(Snapped {
            edges: Vec::new(),
            normal,
        });
    }

    /// Lets go of the edges of the screen that the window is snapped to.
    pub fn unsnap(&mut self) {
        if let Some(snapped) = self.snapped.take() {
            self.configure(Some(snapped.normal));
        }
    }

    /// The width that the window gets when it comes off the edges of the screen,
    /// if it is at any.
    pub fn width_off_edges(&self) -> Option<i32> {
        match (self.mode, &self.snapped) {
            (Mode::Maximized, _) => Some(self.normal.map_or(self.size.w, |normal| normal.size.w)),
            (_, Some(snapped)) => Some(snapped.normal.w),
            (_, None) => None,
        }
    }

    /// Asks the app for a size and tells it about the mode.
    pub fn configure(&self, size: Option<Size<i32, Logical>>) {
        let size = size.map(|size| {
            let height = size.h - self.bar_height();
            Size::from((size.w.max(1), height.max(1)))
        });
        let toplevel = match &self.kind {
            Kind::Toplevel(toplevel) => toplevel,
            Kind::Popup(_) => return,
            Kind::X11(surface) => return self.configure_x11(surface, size),
        };
        toplevel.with_pending_state(|pending| {
            let mut set = |state, on| {
                if on {
                    pending.states.set(state)
                } else {
                    pending.states.unset(state)
                }
            };
            set(xdg_toplevel::State::Maximized, self.mode == Mode::Maximized);
            set(
                xdg_toplevel::State::Fullscreen,
                self.mode == Mode::Fullscreen,
            );
            let snapped = self.snapped.as_ref();
            for edge in EDGES {
                set(
                    edge,
                    snapped.is_some_and(|snapped| snapped.edges.contains(&edge)),
                );
            }
            pending.size = size;
        });
        if toplevel.is_initial_configure_sent() {
            toplevel.send_pending_configure();
        }
    }
    fn configure_x11(&self, surface: &X11Surface, size: Option<Size<i32, Logical>>) {
        let position = self.position + Point::from((0, self.bar_height()));
        let area = Rectangle::new(position, size.unwrap_or(surface.geometry().size));
        let done = surface
            .set_maximized(self.mode == Mode::Maximized)
            .and_then(|()| surface.set_fullscreen(self.mode == Mode::Fullscreen))
            .map_err(Into::into)
            .and_then(|()| surface.configure(area));
        if let Err(error) = done {
            warn!(%error, "could not resize an X11 window");
        }
    }
}

/// The edges of the screen that a window was snapped to. One alone does not count,
/// because a window can also be moved there.
fn snapped_edges(
    area: Rectangle<i32, Logical>,
    screen: Rectangle<i32, Logical>,
) -> Vec<xdg_toplevel::State> {
    let (end, screen_end) = (area.loc + area.size, screen.loc + screen.size);
    let touches = [
        area.loc.x == screen.loc.x,
        end.x == screen_end.x,
        area.loc.y == screen.loc.y,
        end.y == screen_end.y,
    ];
    let edges = EDGES.into_iter().zip(touches);
    let edges: Vec<_> = edges
        .filter_map(|(edge, touches)| touches.then_some(edge))
        .collect();
    if edges.len() < 2 { Vec::new() } else { edges }
}

/// An app that draws its own border puts the handles for resizing around the
/// window, where the client shows nothing. The outermost pixels of the window
/// stand for them. `whole` is what the app draws, relative to the window.
fn onto_border(
    position: Point<f64, Logical>,
    whole: Rectangle<i32, Logical>,
    size: Size<i32, Logical>,
) -> Point<f64, Logical> {
    let shift = |position: f64, whole_start: i32, whole_length: i32, length: i32| {
        if position < f64::from(HANDLE) && whole_start <= -HANDLE {
            position - f64::from(HANDLE)
        } else if position >= f64::from(length - HANDLE)
            && whole_start + whole_length >= length + HANDLE
        {
            position + f64::from(HANDLE)
        } else {
            position
        }
    };
    Point::from((
        shift(position.x, whole.loc.x, whole.size.w, size.w),
        shift(position.y, whole.loc.y, whole.size.h, size.h),
    ))
}

/// From a part of a surface to where it is in the window.
fn project(
    change: Rectangle<f64, Logical>,
    view: &SurfaceView,
    area: Rectangle<i32, Logical>,
) -> Option<Rectangle<i32, Logical>> {
    let change = change.intersection(view.src)?;
    let scale_x = f64::from(view.dst.w) / view.src.size.w;
    let scale_y = f64::from(view.dst.h) / view.src.size.h;
    let left = ((change.loc.x - view.src.loc.x) * scale_x).floor() as i32;
    let top = ((change.loc.y - view.src.loc.y) * scale_y).floor() as i32;
    let right = ((change.loc.x + change.size.w - view.src.loc.x) * scale_x).ceil() as i32;
    let bottom = ((change.loc.y + change.size.h - view.src.loc.y) * scale_y).ceil() as i32;
    let change = Rectangle::new(
        area.loc + Point::from((left, top)),
        (right - left, bottom - top).into(),
    );
    change.intersection(area)
}

/// The edge or corner of a window at a position in it.
fn edge_at(position: Point<f64, Logical>, size: Size<i32, Logical>) -> Option<MoveSizeType> {
    let handle = f64::from(HANDLE);
    let near = |position: f64, length: i32| {
        if position < handle {
            -1
        } else if position >= f64::from(length) - handle {
            1
        } else {
            0
        }
    };
    Some(match (near(position.x, size.w), near(position.y, size.h)) {
        (0, 0) => return None,
        (-1, 0) => MoveSizeType::Left,
        (1, 0) => MoveSizeType::Right,
        (0, -1) => MoveSizeType::Top,
        (0, _) => MoveSizeType::Bottom,
        (-1, -1) => MoveSizeType::TopLeft,
        (_, -1) => MoveSizeType::TopRight,
        (-1, _) => MoveSizeType::BottomLeft,
        (_, _) => MoveSizeType::BottomRight,
    })
}

/// Makes a few areas out of many. Two become one if that adds little.
fn merge(areas: impl Iterator<Item = Rectangle<i32, Logical>>) -> Vec<Rectangle<i32, Logical>> {
    let pixels = |area: Rectangle<i32, Logical>| i64::from(area.size.w) * i64::from(area.size.h);
    // Each area costs a message, about as much as this many pixels.
    const MESSAGE: i64 = 1024;
    let mut merged: Vec<Rectangle<i32, Logical>> = Vec::new();
    for mut area in areas.filter(|area| !area.is_empty()) {
        while let Some(at) = merged
            .iter()
            .position(|other| pixels(area.merge(*other)) <= pixels(area) + pixels(*other) + MESSAGE)
        {
            area = area.merge(merged.swap_remove(at));
        }
        merged.push(area);
    }
    if merged.len() > 64 {
        let whole = merged.into_iter().reduce(Rectangle::merge);
        return whole.into_iter().collect();
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Logical> {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    #[test]
    fn close_changes_become_one() {
        let areas = [
            area(0, 0, 10, 10),
            area(12, 0, 10, 10),
            area(500, 500, 10, 10),
        ];
        let merged = merge(areas.into_iter());
        assert_eq!(merged, [area(0, 0, 22, 10), area(500, 500, 10, 10)]);
    }

    #[test]
    fn a_snapped_window_is_told_from_one_that_was_moved() {
        use xdg_toplevel::State::{TiledBottom, TiledLeft, TiledRight, TiledTop};
        let screen = area(0, 30, 1000, 700);
        let edges = |window| snapped_edges(window, screen);
        assert_eq!(
            edges(area(0, 30, 500, 700)),
            [TiledLeft, TiledTop, TiledBottom]
        );
        assert_eq!(edges(area(500, 380, 500, 350)), [TiledRight, TiledBottom]);
        assert_eq!(edges(area(0, 100, 500, 300)), []);
    }

    #[test]
    fn a_change_of_a_scaled_surface_covers_every_pixel() {
        let view = SurfaceView {
            src: Rectangle::from_size((100.0, 100.0).into()),
            dst: (150, 150).into(),
            offset: Point::default(),
        };
        let change = Rectangle::new((1.0, 1.0).into(), (1.0, 1.0).into());
        let projected = project(change, &view, area(10, 10, 150, 150));
        assert_eq!(projected, Some(area(11, 11, 2, 2)));
    }

    #[test]
    fn the_edge_stands_for_the_border() {
        let at = |x: f64, y: f64| {
            let shifted = onto_border((x, y).into(), area(-5, -5, 110, 110), (100, 100).into());
            (shifted.x, shifted.y)
        };
        assert_eq!(at(1.0, 50.0), (-3.0, 50.0));
        assert_eq!(at(99.0, 99.0), (103.0, 103.0));
        assert_eq!(at(50.0, 50.0), (50.0, 50.0));
    }

    #[test]
    fn a_window_without_a_border_is_left_alone() {
        let position = onto_border((1.0, 1.0).into(), area(0, 0, 9, 9), (9, 9).into());
        assert_eq!(position, (1.0, 1.0).into());
    }
}
