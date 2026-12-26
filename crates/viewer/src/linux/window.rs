//! One window of the desktop for every window of the host.
//!
//! The desktop draws the title bar and moves, snaps and resizes the window, as with a
//! local app. The host only learns the size.

#![expect(
    unsafe_code,
    reason = "the desktop reads the pixels from shared memory"
)]

use std::{
    os::fd::AsFd,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::Context;
use roamer_protocol::{
    icon::Icon,
    stream::{self, Area, Edge, Mode, ToHost},
};
use tracing::{debug, warn};
use wayland_client::{
    Connection, Dispatch, QueueHandle, delegate_noop,
    protocol::{
        wl_buffer::{self, WlBuffer},
        wl_callback::{self, WlCallback},
        wl_shm::{self, WlShm},
        wl_surface::WlSurface,
    },
};
use wayland_protocols::xdg::{
    decoration::zv1::client::zxdg_toplevel_decoration_v1::{self, ZxdgToplevelDecorationV1},
    shell::client::{
        xdg_popup::{self, XdgPopup},
        xdg_positioner::{Anchor, ConstraintAdjustment, Gravity, XdgPositioner},
        xdg_surface::{self, XdgSurface},
        xdg_toplevel::{self, ResizeEdge, XdgToplevel},
    },
};

use super::App;
use crate::{
    contents::{BYTES, Canvas, lock},
    decoding::Made,
    pacing::Pacing,
    session::{Asked, Showing, Wanted, announce},
};

/// Since this version a popup can move.
const REPOSITION: u32 = 3;

pub struct Window {
    since: Instant,
    /// What the host has said about it. A picture may come first.
    pub known: Option<stream::Window>,
    icon: Option<Icon>,
    /// The size of what is in it.
    contents: (usize, usize),
    canvas: Arc<Mutex<Canvas>>,
    pub local: Option<Local>,
    buffers: Vec<Buffer>,
    /// Those that are drawn, with the areas that are new.
    pacing: Pacing<(Buffer, Vec<Area>)>,
    /// The screens that it is on.
    pub screens: Vec<u32>,
    /// What the host knows of them. See [`ToHost::Refresh`].
    refresh: u32,
    /// What the desktop wants, until it has said everything.
    pending: Wanted,
    wanted: Wanted,
    asked: Asked,
    configured: bool,
    /// The user has closed a menu, and the host does not know yet.
    dismissed: bool,
}

pub struct Local {
    pub surface: WlSurface,
    shell: XdgSurface,
    role: Role,
}

enum Role {
    Toplevel(XdgToplevel, Option<ZxdgToplevelDecorationV1>),
    Popup(XdgPopup),
}

impl Drop for Local {
    fn drop(&mut self) {
        match &self.role {
            Role::Popup(popup) => popup.destroy(),
            Role::Toplevel(toplevel, decoration) => {
                if let Some(decoration) = decoration {
                    decoration.destroy();
                }
                toplevel.destroy();
            }
        }
        self.shell.destroy();
        self.surface.destroy();
    }
}

impl Showing for Window {
    fn new(since: Instant) -> Self {
        Self {
            since,
            known: None,
            icon: None,
            contents: (0, 0),
            canvas: Arc::default(),
            local: None,
            buffers: Vec::new(),
            pacing: Pacing::default(),
            screens: Vec::new(),
            refresh: 0,
            pending: Wanted::default(),
            wanted: Wanted::default(),
            asked: Asked::default(),
            configured: false,
            dismissed: false,
        }
    }

    fn since(&self) -> Instant {
        self.since
    }

    fn known(&self) -> Option<&stream::Window> {
        self.known.as_ref()
    }

    fn take(&mut self, made: Made) -> Vec<Area> {
        let new = made.new;
        self.canvas = made.canvas;
        let old = self.size();
        if std::mem::replace(&mut self.contents, made.size) != made.size {
            let new = self.size();
            self.asked.follow(&mut self.wanted, old, new);
            self.pacing.clear();
            // The window may get its old size back, but these miss what comes until then.
            self.buffers.retain_mut(|buffer| {
                buffer.is_old = true;
                buffer.busy
            });
        }
        let waiting = self.pacing.waiting().map(|(buffer, _)| buffer);
        for buffer in self.buffers.iter_mut().chain(waiting) {
            // What is covered anyway needs no copy. Otherwise a client that is late has
            // more to copy, and gets even later.
            let is_covered = |old: &Area| new.iter().any(|new| covers(new, old));
            buffer.stale.retain(|old| !is_covered(old));
            buffer.stale.extend(&new);
        }
        new
    }
}

impl Window {
    /// Gives a picture to the desktop, which says when the next one can come.
    fn commit(
        &mut self,
        (mut buffer, areas): (Buffer, Vec<Area>),
        handle: &QueueHandle<App>,
        id: u32,
    ) {
        let Some(local) = &self.local else { return };
        local.surface.frame(handle, id);
        local.surface.attach(Some(&buffer.buffer), 0, 0);
        for area in areas {
            let [x, y, width, height] = area.map(i32::from);
            local.surface.damage_buffer(x, y, width, height);
        }
        local.surface.commit();
        buffer.busy = true;
        self.buffers.push(buffer);
    }

    fn size(&self) -> (i32, i32) {
        let (width, height) = self.contents;
        let length = |length| i32::try_from(length).expect("it came as 16 bits");
        (length(width), length(height))
    }

    fn toplevel(&self) -> Option<&XdgToplevel> {
        match &self.local.as_ref()?.role {
            Role::Toplevel(toplevel, _) => Some(toplevel),
            Role::Popup(_) => None,
        }
    }

    fn is_popup(&self) -> bool {
        self.known.as_ref().is_some_and(|known| known.popup)
    }

    fn owner(&self) -> Option<u32> {
        self.known.as_ref()?.owner
    }
}

fn covers(new: &Area, old: &Area) -> bool {
    let end = |area: &Area, side: usize| u32::from(area[side]) + u32::from(area[side + 2]);
    (0..2).all(|side| new[side] <= old[side] && end(new, side) >= end(old, side))
}

/// Who draws the title bar.
fn frame(framed: bool) -> zxdg_toplevel_decoration_v1::Mode {
    if framed {
        zxdg_toplevel_decoration_v1::Mode::ServerSide
    } else {
        zxdg_toplevel_decoration_v1::Mode::ClientSide
    }
}

fn set_mode(toplevel: &XdgToplevel, old: Mode, new: Mode) {
    match (old, new) {
        (_, Mode::Maximized) => toplevel.set_maximized(),
        (_, Mode::Fullscreen) => toplevel.set_fullscreen(None),
        (Mode::Maximized, Mode::Normal) => toplevel.unset_maximized(),
        (Mode::Fullscreen, Mode::Normal) => toplevel.unset_fullscreen(),
        (Mode::Normal, Mode::Normal) => {}
    }
}

// ---- What the host says ----

impl App {
    pub fn know_window(&mut self, new: stream::Window) {
        let id = new.id;
        let window = self
            .windows
            .entry(id)
            .or_insert_with(|| Window::new(Instant::now()));
        let old = window.known.replace(new.clone());
        // The app has brought its window back. No client can ask for that in Wayland, so it
        // becomes a new window. If the user did it, the window has the keys.
        let is_back = old.as_ref().is_some_and(|old| old.minimized) && !new.minimized;
        if is_back && self.input.focus != Some(id) {
            self.hide_window(id);
        }
        self.show_window(id);
        let window = &self.windows[&id];
        let (Some(old), Some(local)) = (old, &window.local) else {
            return;
        };
        match &local.role {
            Role::Toplevel(toplevel, decoration) => {
                if old.title != new.title {
                    toplevel.set_title(new.title);
                }
                if (old.min, old.max) != (new.min, new.max) {
                    toplevel.set_min_size(new.min.0, new.min.1);
                    toplevel.set_max_size(new.max.0, new.max.1);
                }
                if old.framed != new.framed
                    && let Some(decoration) = decoration
                {
                    decoration.set_mode(frame(new.framed));
                }
                if !old.minimized && new.minimized {
                    toplevel.set_minimized();
                }
                // Otherwise the host only follows the desktop.
                if old.mode != new.mode && window.wanted.mode != new.mode {
                    set_mode(toplevel, window.wanted.mode, new.mode);
                    // Until the desktop answers, its last wish is an old one. The host
                    // would take it for a new one, and undo what the app has just done.
                    let window = self.windows.get_mut(&id).expect("it is there");
                    window.wanted = Wanted {
                        mode: new.mode,
                        ..Wanted::default()
                    };
                }
            }
            Role::Popup(popup) => {
                if old.place != new.place && window.configured {
                    self.reposition(id, popup);
                }
            }
        }
    }

    fn reposition(&self, id: u32, popup: &XdgPopup) {
        use wayland_client::Proxy;
        if popup.version() >= REPOSITION {
            let positioner = self.positioner(id);
            popup.reposition(&positioner, 0);
            positioner.destroy();
        }
    }

    /// Makes the window, once there is something to see in it.
    pub fn show_window(&mut self, id: u32) {
        let Some(window) = self.windows.get(&id) else {
            return;
        };
        let Some(known) = &window.known else { return };
        if window.local.is_some() || window.contents == (0, 0) || window.dismissed {
            return;
        }
        let surface = self.compositor.create_surface(&self.handle, id);
        let shell = self.shell.get_xdg_surface(&surface, &self.handle, id);
        let role = if known.popup {
            let Some(popup) = self.popup(id, &shell) else {
                debug!(id, "a popup waits for its window");
                shell.destroy();
                return surface.destroy();
            };
            Role::Popup(popup)
        } else {
            let toplevel = shell.get_toplevel(&self.handle, id);
            toplevel.set_title(known.title.clone());
            toplevel.set_app_id(self.app.clone());
            toplevel.set_min_size(known.min.0, known.min.1);
            toplevel.set_max_size(known.max.0, known.max.1);
            let owner = known.owner.and_then(|owner| self.windows.get(&owner));
            toplevel.set_parent(owner.and_then(Window::toplevel));
            set_mode(&toplevel, Mode::Normal, known.mode);
            if let Some(icon) = &window.icon {
                self.set_icon(&toplevel, icon);
            }
            let decoration = self.decorations.as_ref().map(|manager| {
                let decoration = manager.get_toplevel_decoration(&toplevel, &self.handle, ());
                decoration.set_mode(frame(known.framed));
                decoration
            });
            Role::Toplevel(toplevel, decoration)
        };
        debug!(id, popup = known.popup, "a new window");
        surface.commit();
        let window = self.windows.get_mut(&id).expect("it is there");
        window.configured = false;
        window.wanted = Wanted::default();
        window.local = Some(Local {
            surface,
            shell,
            role,
        });
        // Their pictures may have come first.
        let of_this = |window: &Window| window.owner() == Some(id) && window.local.is_none();
        let waiting = self.windows.iter().filter(|(_, window)| of_this(window));
        let waiting: Vec<_> = waiting.map(|(id, _)| *id).collect();
        for id in waiting {
            self.show_window(id);
        }
    }

    pub fn change_icon(&mut self, id: u32, icon: Icon) {
        let Some(window) = self.windows.get_mut(&id) else {
            return;
        };
        window.icon = Some(icon.clone());
        let window = &self.windows[&id];
        if let (Some(toplevel), Some(local)) = (window.toplevel(), &window.local) {
            self.set_icon(toplevel, &icon);
            // Otherwise it comes with the first picture.
            if window.configured {
                local.surface.commit();
            }
        }
    }

    /// Counts from the next commit of the window on.
    fn set_icon(&self, toplevel: &XdgToplevel, icon: &Icon) {
        let Some(manager) = &self.icon_manager else {
            return;
        };
        let local = manager.create_icon(&self.handle, ());
        if icon.is_empty() {
            // The desktop knows it if Roamer is set up here.
            local.set_name("roamer".to_owned());
        }
        let mut buffers = Vec::new();
        for picture in icon.iter() {
            let side = i32::from(picture.side());
            match Buffer::new(&self.shm, &self.handle, (side, side)) {
                Ok(mut buffer) => {
                    buffer.memory.copy_from_slice(picture.pixels());
                    local.add_buffer(&buffer.buffer, 1);
                    buffers.push(buffer);
                }
                Err(error) => warn!(%error, "could not draw an icon"),
            }
        }
        manager.set_icon(toplevel, Some(&local));
        // The icon has to go before its buffers. The window keeps it.
        local.destroy();
    }

    /// Nothing if its owner is not there yet.
    fn popup(&self, id: u32, shell: &XdgSurface) -> Option<XdgPopup> {
        let (_, owner) = self.owner(id)?;
        let parent = &owner.local.as_ref()?.shell;
        let positioner = self.positioner(id);
        let popup = shell.get_popup(Some(parent), &positioner, &self.handle, id);
        positioner.destroy();
        // With a grab, the desktop says when the user clicks elsewhere. A tooltip must
        // not have one, because it takes the keyboard.
        if let Some(serial) = self.input.cause() {
            popup.grab(self.input.seat(), serial);
        }
        Some(popup)
    }

    /// The window that a popup hangs on. Some X11 apps do not say which it is.
    fn owner(&self, id: u32) -> Option<(u32, &Window)> {
        let owner = self.windows.get(&id)?.owner().or(self.input.focus);
        let owner = owner.filter(|owner| *owner != id)?;
        Some((owner, self.windows.get(&owner)?))
    }

    fn positioner(&self, id: u32) -> XdgPositioner {
        let window = &self.windows[&id];
        let owner = self.owner(id).map(|(_, owner)| owner);
        let place = |window: &Window| window.known.as_ref().map_or((0, 0), |known| known.place);
        let start = owner.map_or((0, 0), place);
        let room = owner.map_or((1, 1), Window::size);
        let (x, y) = (place(window).0 - start.0, place(window).1 - start.1);
        // The anchor has to be inside of the owner.
        let anchor = (x.clamp(0, room.0.max(1) - 1), y.clamp(0, room.1.max(1) - 1));
        let (width, height) = window.size();
        let positioner = self.shell.create_positioner(&self.handle, ());
        positioner.set_size(width.max(1), height.max(1));
        positioner.set_anchor_rect(anchor.0, anchor.1, 1, 1);
        positioner.set_anchor(Anchor::TopLeft);
        positioner.set_gravity(Gravity::BottomRight);
        positioner.set_offset(x - anchor.0, y - anchor.1);
        let slide = ConstraintAdjustment::SlideX | ConstraintAdjustment::SlideY;
        positioner.set_constraint_adjustment(slide);
        positioner
    }

    pub fn hide_window(&mut self, id: u32) {
        // The popups of a window have to go before it does.
        let of_this = |window: &Window| {
            window.local.is_some() && window.is_popup() && window.owner() == Some(id)
        };
        let popups = self.windows.iter().filter(|(_, window)| of_this(window));
        let popups: Vec<_> = popups.map(|(id, _)| *id).collect();
        for popup in popups {
            self.hide_window(popup);
        }
        if let Some(window) = self.windows.get_mut(&id) {
            window.local = None;
            window.pacing = Pacing::new(window.refresh);
            window.screens.clear();
            window.buffers.clear();
            window.configured = false;
        }
        self.input.window_is_gone(id);
    }

    /// The desktop has the window from here on, and never says that the button is up.
    fn hand_over(&self) {
        const LEFT: u32 = 0x110;
        self.replies.tell(&ToHost::Button(LEFT, false));
    }

    pub fn move_window(&self, id: u32) {
        let toplevel = self.windows.get(&id).and_then(Window::toplevel);
        if let (Some(toplevel), Some(serial)) = (toplevel, self.input.pressed()) {
            toplevel._move(self.input.seat(), serial);
            self.hand_over();
        }
    }

    pub fn resize_window(&self, id: u32, edge: Edge) {
        let toplevel = self.windows.get(&id).and_then(Window::toplevel);
        if let (Some(toplevel), Some(serial)) = (toplevel, self.input.pressed()) {
            let edge = match edge {
                Edge::Left => ResizeEdge::Left,
                Edge::Right => ResizeEdge::Right,
                Edge::Top => ResizeEdge::Top,
                Edge::Bottom => ResizeEdge::Bottom,
                Edge::TopLeft => ResizeEdge::TopLeft,
                Edge::TopRight => ResizeEdge::TopRight,
                Edge::BottomLeft => ResizeEdge::BottomLeft,
                Edge::BottomRight => ResizeEdge::BottomRight,
            };
            toplevel.resize(self.input.seat(), serial, edge);
            self.hand_over();
        }
    }

    /// Shows what is new in these areas.
    pub fn draw_window(&mut self, id: u32, areas: &[Area]) {
        let Some(window) = self.windows.get_mut(&id) else {
            return;
        };
        let size = window.size();
        if window.local.is_none() || !window.configured {
            return;
        }
        window
            .buffers
            .retain(|buffer| buffer.busy || !buffer.is_old);
        let free = |buffer: &Buffer| !buffer.busy && !buffer.is_old;
        let mut buffer = match window.buffers.iter().position(free) {
            Some(at) => window.buffers.swap_remove(at),
            None => match Buffer::new(&self.shm, &self.handle, size) {
                Ok(buffer) => buffer,
                Err(error) => return warn!(%error, "could not draw a window"),
            },
        };
        let canvas = lock(&window.canvas);
        if canvas.size != window.contents {
            // It already has another size, and will be drawn with it soon.
            return;
        }
        buffer.update(&canvas);
        drop(canvas);
        let mut left_out = None;
        let skip = |(buffer, areas): (Buffer, Vec<Area>), next: &mut (Buffer, Vec<Area>)| {
            next.1.extend(areas);
            left_out = Some(buffer);
        };
        let picture = (buffer, areas.to_vec());
        let at = Instant::now();
        let now = window.pacing.add(picture, at, skip);
        if left_out.is_some() && window.pacing.is_seen(at) {
            self.replies.tell(&ToHost::LeftOut(id));
        }
        window.buffers.extend(left_out);
        if let Some(picture) = now {
            window.commit(picture, &self.handle, id);
        }
        announce(&mut self.announced);
    }

    // ---- What the desktop says ----

    /// Tells the host how fast the screens are that its windows are on. On several, the
    /// fastest one counts.
    pub fn tell_refresh(&mut self) {
        for (id, window) in &mut self.windows {
            let screens = window.screens.iter();
            let fastest = screens.filter_map(|it| Some(self.screens.get(it)?.refresh));
            let Some(refresh) = fastest.max() else {
                continue;
            };
            if std::mem::replace(&mut window.refresh, refresh) != refresh {
                window.pacing.set_refresh(refresh);
                self.replies.tell(&ToHost::Refresh(*id, refresh));
            }
        }
    }

    fn configured(&mut self, id: u32, serial: u32) {
        let Some(window) = self.windows.get_mut(&id) else {
            return;
        };
        let Some(local) = &window.local else { return };
        local.shell.ack_configure(serial);
        window.wanted = window.pending;
        if std::mem::replace(&mut window.configured, true) {
            local.surface.commit();
        } else {
            let (width, height) = window.contents;
            let whole = [width, height].map(|length| u16::try_from(length).unwrap_or(u16::MAX));
            self.draw_window(id, &[[0, 0, whole[0], whole[1]]]);
        }
    }

    /// Asks the host for the sizes that the desktop wants, one after the other. Returns
    /// when to ask again.
    pub fn ask_for_sizes(&mut self) -> Option<Duration> {
        let mut next: Option<Duration> = None;
        for (id, window) in &mut self.windows {
            let size = window.size();
            let Some(known) = window.known.as_ref().filter(|known| !known.popup) else {
                continue;
            };
            if !window.configured {
                continue;
            }
            let now = (size, known.mode);
            let again = window.asked.ask(*id, window.wanted, now, &self.replies);
            next = next.into_iter().chain(again).min();
        }
        next
    }
}

// ---- Shared memory ----

/// A picture of a whole window that the desktop can read.
pub struct Buffer {
    pub buffer: WlBuffer,
    memory: memmap2::MmapMut,
    /// The length of a row in bytes.
    stride: usize,
    /// The desktop still reads it.
    busy: bool,
    /// The window has another size now.
    is_old: bool,
    /// What has changed since it was drawn.
    stale: Vec<Area>,
}

impl Buffer {
    pub fn new(
        shm: &WlShm,
        handle: &QueueHandle<App>,
        (width, height): (i32, i32),
    ) -> anyhow::Result<Self> {
        let stride = width * i32::try_from(BYTES)?;
        let length = stride.checked_mul(height).context("it is too large")?;
        let flags = rustix::fs::MemfdFlags::CLOEXEC;
        let file = rustix::fs::memfd_create("roamer-window", flags)?;
        rustix::fs::ftruncate(&file, u64::try_from(length)?)?;
        // SAFETY: only this program and the desktop have the file, and the desktop only
        // reads it.
        let memory = unsafe { memmap2::MmapMut::map_mut(&file) }?;
        let pool = shm.create_pool(file.as_fd(), length, handle, ());
        let format = wl_shm::Format::Argb8888;
        let buffer = pool.create_buffer(0, width, height, stride, format, handle, ());
        pool.destroy();
        let whole = [0, 0, u16::try_from(width)?, u16::try_from(height)?];
        Ok(Self {
            buffer,
            memory,
            stride: usize::try_from(stride)?,
            busy: false,
            is_old: false,
            stale: vec![whole],
        })
    }

    fn update(&mut self, canvas: &Canvas) {
        let stride = self.stride;
        for area in std::mem::take(&mut self.stale) {
            let [x, y, width, height] = area.map(usize::from);
            for row in y..y + height {
                let start = row * stride + x * BYTES;
                let part = start..start + width * BYTES;
                self.memory[part.clone()].copy_from_slice(&canvas.pixels[part]);
            }
        }
    }

    /// Fills all of it with rows from the bottom to the top.
    pub fn fill_upwards(&mut self, pixels: &[u8]) {
        let rows = self.memory.chunks_exact_mut(self.stride);
        for (to, from) in rows.zip(pixels.chunks_exact(self.stride).rev()) {
            to.copy_from_slice(from);
        }
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        self.buffer.destroy();
    }
}

impl Dispatch<WlBuffer, ()> for App {
    fn event(
        app: &mut Self,
        buffer: &WlBuffer,
        event: wl_buffer::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event {
            let mut buffers = app.windows.values_mut().flat_map(|it| &mut it.buffers);
            if let Some(it) = buffers.find(|it| it.buffer == *buffer) {
                it.busy = false;
            }
        }
    }
}

impl Dispatch<WlCallback, u32> for App {
    fn event(
        app: &mut Self,
        _: &WlCallback,
        _: wl_callback::Event,
        id: &u32,
        _: &Connection,
        handle: &QueueHandle<Self>,
    ) {
        if let Some(window) = app.windows.get_mut(id)
            && let Some(picture) = window.pacing.refreshed(Instant::now())
        {
            window.commit(picture, handle, *id);
        }
    }
}

impl Dispatch<XdgSurface, u32> for App {
    fn event(
        app: &mut Self,
        _: &XdgSurface,
        event: xdg_surface::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            app.configured(*id, serial);
        }
    }
}

impl Dispatch<XdgToplevel, u32> for App {
    fn event(
        app: &mut Self,
        _: &XdgToplevel,
        event: xdg_toplevel::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            xdg_toplevel::Event::Configure {
                width,
                height,
                states,
            } => {
                use xdg_toplevel::State;
                let states = states
                    .as_chunks()
                    .0
                    .iter()
                    .map(|it| u32::from_ne_bytes(*it));
                let states: Vec<u32> = states.collect();
                let has = |state: State| states.contains(&u32::from(state));
                let mode = if has(State::Fullscreen) {
                    Mode::Fullscreen
                } else if has(State::Maximized) {
                    Mode::Maximized
                } else {
                    Mode::Normal
                };
                let edges = [
                    State::TiledLeft,
                    State::TiledRight,
                    State::TiledTop,
                    State::TiledBottom,
                ];
                if let Some(window) = app.windows.get_mut(id) {
                    window.pending = Wanted {
                        size: (width, height),
                        mode,
                        snapped: mode == Mode::Normal && edges.into_iter().any(has),
                    };
                }
            }
            // The app decides whether it closes.
            xdg_toplevel::Event::Close => app.replies.tell(&ToHost::Close(*id)),
            _ => {}
        }
    }
}

impl Dispatch<XdgPopup, u32> for App {
    fn event(
        app: &mut Self,
        _: &XdgPopup,
        event: xdg_popup::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_popup::Event::PopupDone = event {
            app.hide_window(*id);
            if let Some(window) = app.windows.get_mut(id) {
                window.dismissed = true;
            }
            app.replies.tell(&ToHost::Close(*id));
        }
    }
}

delegate_noop!(App: ignore ZxdgToplevelDecorationV1);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_larger_area_covers() {
        let old = [10, 10, 20, 20];
        for (new, expected) in [
            ([10, 10, 20, 20], true),
            ([0, 0, 30, 30], true),
            ([11, 10, 20, 20], false),
            ([10, 10, 20, 19], false),
            ([0, 0, 65_535, 65_535], true),
        ] {
            assert_eq!(covers(&new, &old), expected, "{new:?}");
        }
    }
}
