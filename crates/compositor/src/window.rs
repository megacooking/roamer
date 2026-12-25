//! The windows of a session, and what is new in each of them.

use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use ironrdp_rail::MoveSizeType;
use roamer_protocol::rate::Rate;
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
        compositor::{
            SurfaceAttributes, SurfaceData, TraversalAction, with_states, with_surface_tree_upward,
        },
        shell::xdg::{PopupSurface, SurfaceCachedState, ToplevelSurface},
    },
    xwayland::X11Surface,
};
use tracing::warn;

use crate::{
    focus::Focus,
    icons::WindowIcon,
    pace::Pace,
    pixels::{Layer, Pixels},
    present::Frame,
    shown::{Mode, Role, Shown, Told},
    snap::{self, Edges, Place},
    sync::{Use, Uses},
    title::{self, Part, TitleBar},
};

/// How much of the edge of a window is for resizing it.
const HANDLE: i32 = 4;
/// How long an app may take to draw itself in a new size.
pub const RESIZE_TIME: Duration = Duration::from_millis(500);

/// A window that has a part of the screen.
pub struct Snapped {
    /// Not every client says which they are.
    pub edges: Option<Edges>,
    /// The screen without its panels. Nothing if the client has chosen the place.
    pub room: Option<Rectangle<i32, Logical>>,
    /// Where it was before.
    pub normal: Rectangle<i32, Logical>,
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
    pub icon: WindowIcon,
    /// It has the keyboard, or one of its menus has.
    active: bool,
    /// What the pointer is on in our title bar.
    hover: Option<Part>,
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
    /// How many times the app waits to be asked to draw.
    pub waiting: usize,
    /// The presenter still works on a frame.
    pub busy: bool,
    /// It has not even begun with it.
    pub queued: bool,
    /// When it got the frame.
    pub sent: Instant,
    pub pace: Pace,
    /// How many pictures there are of it.
    pub rate: Rate,
    /// Buffers that the app has replaced. It gets them back when it should draw,
    /// or else a game would draw frames that nobody sees and keep the GPU busy.
    pub replaced: Replaced,
    /// What a client of our own knows.
    pub viewer_knows: Option<roamer_protocol::stream::Window>,
    /// The client's desktop draws the title bar, not we.
    pub framed_by_client: bool,
    /// What it draws around this window, if we have to know it.
    pub frame: snap::Frame,
}

#[derive(Default)]
pub struct Replaced {
    pub buffers: Vec<Buffer>,
    /// The same with explicit sync.
    pub uses: Vec<Arc<Use>>,
}

impl Window {
    pub fn new(id: u32, kind: Kind, rate: Rate) -> Self {
        Self {
            id,
            kind,
            owner: None,
            position: Point::default(),
            size: Size::default(),
            mode: Mode::Normal,
            minimized: false,
            title: String::new(),
            icon: WindowIcon::default(),
            active: false,
            hover: None,
            snapped: None,
            normal: None,
            told: None,
            resizing: None,
            presented: HashMap::new(),
            presented_bar: None,
            changed: false,
            waiting: 0,
            busy: false,
            queued: false,
            sent: Instant::now(),
            pace: Pace::default(),
            rate,
            replaced: Replaced::default(),
            viewer_knows: None,
            framed_by_client: false,
            frame: snap::Frame::default(),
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
        self.mode == Mode::Normal && self.is_flexible()
    }

    /// Whether it can have other sizes, now or once it is no longer maximized.
    pub fn is_flexible(&self) -> bool {
        let (min, max) = self.size_limits();
        !self.is_popup() && (min != max || min.is_empty())
    }

    pub fn title_bar(&self) -> Option<TitleBar> {
        (self.bar_height() > 0).then(|| TitleBar {
            text: self.title.clone(),
            width: self.size.w,
            active: self.active,
            maximized: self.mode == Mode::Maximized,
            is_dialog: self.owner.is_some(),
            is_resizable: self.is_flexible(),
            hover: self.hover,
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
        self.icon.is_told = false;
        self.presented.clear();
        self.presented_bar = None;
        self.changed = true;
    }

    /// Where the surface begins that everything else is in.
    fn origin(&self) -> Point<i32, Logical> {
        Point::from((0, self.bar_height())) - self.geometry().loc
    }

    /// Whether the app has drawn something since the last frame, or waits to be asked for
    /// more since it was here the last time.
    ///
    /// A commit can be about neither. Xwayland makes one each time that a game puts the
    /// pointer back into the middle. If that counted as a picture, the game would have to
    /// wait for its next one as long as the mouse moves.
    pub fn has_news(&mut self) -> bool {
        let Some(surface) = self.surface() else {
            return false;
        };
        let (mut is_new, mut shown, mut waiting) = (false, 0, 0);
        with_surface_tree_upward(
            &surface,
            self.origin(),
            into_children,
            |surface, states, parent| {
                let mut attributes = states.cached_state.get::<SurfaceAttributes>();
                waiting += attributes.current().frame_callbacks.len();
                let data = states.data_map.get::<RendererSurfaceStateUserData>();
                let Some(state) = data.and_then(|data| data.lock().ok()) else {
                    return;
                };
                let Some(view) = state.view().filter(|_| state.buffer().is_some()) else {
                    return;
                };
                shown += 1;
                let area = Rectangle::new(*parent + view.offset, view.dst);
                let now = (state.current_commit(), area);
                is_new |= self.presented.get(&surface.id()) != Some(&now);
            },
            |_, _, _| true,
        );
        is_new |= shown != self.presented.len() || self.title_bar() != self.presented_bar;
        is_new | (waiting > std::mem::replace(&mut self.waiting, waiting))
    }

    /// Collects what is new since the last frame.
    pub fn frame(&mut self) -> Option<Frame> {
        let mut layers = Vec::new();
        let mut damage = Vec::new();
        let mut presented = HashMap::with_capacity(self.presented.len());
        with_surface_tree_upward(
            &self.surface()?,
            self.origin(),
            into_children,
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
                let used = states.cached_state.get::<Uses>().current().current.clone();
                let scale = f64::from(state.buffer_scale());
                layers.push(Layer {
                    pixels: Pixels::Buffer(buffer.clone(), used),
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
            rate: self.rate.pictures(),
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
        let before = Rectangle::new(self.position, self.size);
        if area == before {
            return;
        }
        self.position = area.loc;
        let is_resized = self.size != area.size;
        let snapped = self.snapped.take();
        if is_resized || snapped.is_some() {
            let normal = snapped.map_or(before, |snapped| snapped.normal);
            self.snapped = Edges::touched(area, work_area).map(|edges| Snapped {
                edges: Some(edges),
                room: None,
                normal,
            });
            self.configure(Some(area.size));
        }
        if is_resized {
            self.resizing = Some(Instant::now() + RESIZE_TIME);
        }
    }

    /// A viewer does not say to which edges.
    pub fn snapped_by_client(&mut self, snapped: bool) {
        let before = Rectangle::new(self.position, self.size);
        let normal = self.snapped.take().map_or(before, |before| before.normal);
        self.snapped = snapped.then_some(Snapped {
            edges: None,
            room: None,
            normal,
        });
    }

    /// Puts the window at edges of a screen. `normal` is where it goes back to.
    pub fn snap(
        &mut self,
        edges: Edges,
        room: Rectangle<i32, Logical>,
        normal: Rectangle<i32, Logical>,
    ) {
        self.snapped = Some(Snapped {
            edges: Some(edges),
            room: Some(room),
            normal,
        });
        self.take(self.area_in(Place::Part(edges), room));
    }

    /// Has the app draw another size, and shows it there once that is done.
    pub fn take(&mut self, area: Rectangle<i32, Logical>) {
        self.position = area.loc;
        self.resizing = (self.size != area.size).then(|| Instant::now() + RESIZE_TIME);
        self.configure(Some(area.size));
    }

    /// Whether its app can draw as much as this.
    pub fn can_fill(&self, room: Rectangle<i32, Logical>) -> bool {
        let max = self.size_limits().1;
        (max.w == 0 || max.w >= room.size.w) && (max.h == 0 || max.h >= room.size.h)
    }

    /// What the window gets of a screen, as far as its app allows that.
    pub fn area_in(&self, place: Place, room: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
        let Place::Part(edges) = place else {
            return self.frame.inside(room);
        };
        let size = self.frame.inside(edges.part(room)).size;
        self.at_edges(edges, room, snap::within(size, self.size_limits()))
    }

    fn at_edges(
        &self,
        edges: Edges,
        room: Rectangle<i32, Logical>,
        size: Size<i32, Logical>,
    ) -> Rectangle<i32, Logical> {
        let whole = self.frame.around(Rectangle::from_size(size)).size;
        let place = edges.place(room, whole);
        self.frame.inside(Rectangle::new(place, whole))
    }

    /// An app may draw another size than it was asked for.
    pub fn stay_at_edges(&mut self) {
        if let Some(Snapped {
            edges: Some(edges),
            room: Some(room),
            ..
        }) = self.snapped
            && self.mode == Mode::Normal
        {
            self.position = self.at_edges(edges, room, self.size).loc;
        }
    }

    /// Takes the place at its edges again, after something about it has changed.
    pub fn fill_edges(&mut self) {
        if let Some(Snapped {
            edges: Some(edges),
            room: Some(room),
            ..
        }) = self.snapped
            && self.mode == Mode::Normal
        {
            self.take(self.area_in(Place::Part(edges), room));
        }
    }

    /// Where the window goes when the user pulls it off the edges of the screen, if it
    /// is at any.
    pub fn off_edges(&self) -> Option<Rectangle<i32, Logical>> {
        match (self.mode, &self.snapped) {
            (Mode::Fullscreen, _) => None,
            (_, Some(snapped)) => Some(snapped.normal),
            (Mode::Maximized, None) => Some(
                self.normal
                    .unwrap_or(Rectangle::new(self.position, self.size)),
            ),
            (Mode::Normal, None) => None,
        }
    }

    /// Lets go of the edges of the screen.
    pub fn unsnap(&mut self) {
        if let Some(snapped) = self.snapped.take() {
            self.configure(Some(snapped.normal.size));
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
            let edges = snapped.and_then(|snapped| snapped.edges);
            for (edge, touches) in edges.unwrap_or_default().states() {
                set(edge, touches);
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

/// Goes on with the surfaces that are in this one, if it shows something.
fn into_children(
    _: &WlSurface,
    states: &SurfaceData,
    parent: &Point<i32, Logical>,
) -> TraversalAction<Point<i32, Logical>> {
    let data = states.data_map.get::<RendererSurfaceStateUserData>();
    let view = data.and_then(|data| data.lock().ok()?.view());
    match view {
        Some(view) => TraversalAction::DoChildren(*parent + view.offset),
        None => TraversalAction::SkipChildren,
    }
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
