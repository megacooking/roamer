//! The session: its windows, its apps and the client that looks at it.

use std::{
    fs::OpenOptions,
    os::fd::OwnedFd,
    path::Path,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use ironrdp_pdu::window::{DesktopOrder, MonitoredDesktop, WindowingOrder};
use ironrdp_rail::{
    RailPdu, ServerSystemParameter, ServerSystemParametersPdu, SystemCommand, ZOrderSyncPdu,
};
use roamer_protocol::{
    rate::{self, Rate, Stage},
    stream::ToClient,
};
use smithay::{
    backend::{
        allocator::{Format, dmabuf::Dmabuf},
        drm::DrmDeviceFd,
        renderer::utils::{Buffer, on_commit_buffer_handler, with_renderer_surface_state},
    },
    desktop::utils::send_frames_surface_tree,
    input::{
        Seat, SeatHandler, SeatState,
        keyboard::{KeyboardHandle, XkbConfig},
        pointer::{CursorImageStatus, PointerHandle},
    },
    output::{Mode as OutputMode, Output, PhysicalProperties, Scale, Subpixel},
    reexports::{
        calloop::{
            Interest, LoopHandle, LoopSignal, RegistrationToken,
            timer::{TimeoutAction, Timer},
        },
        wayland_server::{
            Client, DisplayHandle, Resource,
            backend::{ClientData, ClientId, DisconnectReason, GlobalId},
            protocol::{wl_buffer::WlBuffer, wl_surface::WlSurface},
        },
    },
    utils::{DeviceFd, Logical, Point, Rectangle, SERIAL_COUNTER, Size, Transform},
    wayland::{
        buffer::BufferHandler,
        compositor::{
            BufferAssignment, CompositorClientState, CompositorHandler, CompositorState,
            SurfaceAttributes, add_blocker, add_pre_commit_hook, get_parent, is_sync_subsurface,
            with_states,
        },
        cursor_shape::CursorShapeManagerState,
        dmabuf::{
            DmabufFeedbackBuilder, DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier,
            get_dmabuf,
        },
        output::{OutputHandler, OutputManagerState},
        pointer_constraints::PointerConstraintsState,
        relative_pointer::RelativePointerManagerState,
        selection::{
            data_device::{
                ClientDndGrabHandler, DataDeviceHandler, DataDeviceState, ServerDndGrabHandler,
                set_data_device_focus,
            },
            primary_selection::set_primary_focus,
        },
        shell::xdg::{PopupSurface, XdgShellState, decoration::XdgDecorationState},
        shm::{ShmHandler, ShmState},
        single_pixel_buffer::SinglePixelBufferState,
        tablet_manager::TabletSeatHandler,
        viewporter::ViewporterState,
        xwayland_keyboard_grab::XWaylandKeyboardGrabState,
        xwayland_shell::XWaylandShellState,
    },
    xwayland::{X11Wm, XWaylandClientData},
};
use tracing::{debug, info, warn};

use crate::{
    clipboard::Clipboard,
    cursor::Cursor,
    drag::{Drag, Preview, Resize, Snapping},
    focus::Focus,
    icons::{self, ToIcons},
    keys,
    link::Link,
    play::Play,
    present::ToPresenter,
    rdp::{self, FromClient},
    shown::{self, Mode},
    snap::{self, Place, Screen},
    stream::Out,
    sync::{Uses, Wait},
    title::Part,
    window::{Kind, Replaced, Window},
};

/// Stands for the desktop in the order of windows. It is never shown.
const MARKER_WINDOW: u32 = u32::MAX - 1;
/// How often apps draw while nobody looks.
const UNSEEN_INTERVAL: Duration = Duration::from_millis(200);
/// Mesa asks over and over while it waits for a buffer, as fast as it gets
/// answers. So they do not go out more often than this.
const FLUSH_INTERVAL: Duration = Duration::from_micros(250);
/// How far a new window is from the one before.
pub const CASCADE: i32 = 32;

pub struct State {
    pub handle: LoopHandle<'static, Self>,
    stop: LoopSignal,
    pub display: DisplayHandle,
    started: Instant,
    /// The most frames per second, if the owner has said so.
    max_fps: Option<u32>,
    /// For the fastest screen of the client.
    rate: Rate,

    compositor: CompositorState,
    pub xdg_shell: XdgShellState,
    shm: ShmState,
    seats: SeatState<Self>,
    pub seat: Seat<Self>,
    data_device: DataDeviceState,
    _globals: (
        OutputManagerState,
        ViewporterState,
        SinglePixelBufferState,
        CursorShapeManagerState,
        XdgDecorationState,
        PointerConstraintsState,
        RelativePointerManagerState,
        XWaylandKeyboardGrabState,
        GlobalId,
    ),
    pub keyboard: KeyboardHandle<Self>,
    pub pointer: PointerHandle<Self>,
    /// The mouse buttons that are held.
    pub buttons: Vec<u32>,
    output: Output,

    /// The part of the desktop that panels leave free.
    pub work_area: Rectangle<i32, Logical>,
    /// The monitors of the client.
    pub screens: Vec<Screen>,
    /// From the bottom to the top.
    pub windows: Vec<Window>,
    pub next_id: u32,
    placed: i32,
    /// Popups that close when the user clicks elsewhere, the newest last.
    pub grabs: Vec<PopupSurface>,
    pub snapping: Snapping,
    pub moving: Option<Drag>,
    pub preview: Option<Preview>,
    /// The last press on one of our frames.
    pub pressed: Option<((u32, Part), Instant)>,
    pub resizing: Option<Resize>,

    pub cursor: Cursor,
    pub link: Option<Link>,
    /// The window with the pointer, if the client says so.
    pub pointed: Option<u32>,
    /// The window whose game has the pointer, as far as a viewer knows.
    pub locked: Option<u32>,
    /// The window that a viewer lets follow the pointer, and where that is in it.
    pub told_held: Option<(u32, i32, i32)>,
    pub xwm: Option<X11Wm>,
    dmabuf: DmabufState,
    /// Where apps share their timelines. Nothing if the GPU or its driver cannot do that.
    pub sync_device: Option<DrmDeviceFd>,
    /// The commits that the GPU holds back.
    pub waits: Vec<Wait>,
    pub xwayland_shell: XWaylandShellState,
    pub presenter: mpsc::Sender<ToPresenter>,
    pub icons: mpsc::Sender<ToIcons>,
    wake: Option<(Instant, RegistrationToken)>,
    pub play: Play,
    pub clipboard: Clipboard,
    /// Where the client's pointer was.
    pub last_position: Option<Point<f64, Logical>>,
    /// When apps last got what there was for them.
    flushed: Instant,
}

#[derive(Default)]
pub struct ClientState {
    compositor: CompositorClientState,
}

impl ClientData for ClientState {
    fn initialized(&self, _: ClientId) {}
    fn disconnected(&self, _: ClientId, _: DisconnectReason) {}
}

impl State {
    /// Lets apps draw with the GPU.
    pub fn share_gpu(&mut self, path: &Path, formats: Vec<Format>) -> anyhow::Result<()> {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        let device = DrmDeviceFd::new(DeviceFd::from(OwnedFd::from(file)));
        let feedback = DmabufFeedbackBuilder::new(device.dev_id()?, formats).build()?;
        self.dmabuf
            .create_global_with_default_feedback::<Self>(&self.display, &feedback);
        self.offer_explicit_sync(device);
        Ok(())
    }

    /// A buffer of the GPU counts only once the GPU has finished it.
    fn wait_for_buffer(&mut self, surface: &WlSurface) {
        if self.sync_explicitly(surface) {
            return;
        }
        let buffer = with_states(surface, |states| {
            let mut attributes = states.cached_state.get::<SurfaceAttributes>();
            match &attributes.pending().buffer {
                Some(BufferAssignment::NewBuffer(buffer)) => get_dmabuf(buffer).ok().cloned(),
                _ => None,
            }
        });
        let (Some(buffer), Some(client)) = (buffer, surface.client()) else {
            return;
        };
        // It fails if the buffer is finished.
        if let Ok((blocker, source)) = buffer.generate_blocker(Interest::READ) {
            let source = self.handle.insert_source(source, move |_, _, state| {
                state.go_on(&client);
                Ok(())
            });
            if source.is_ok() {
                add_blocker(surface, blocker);
            }
        }
    }

    pub fn new(
        handle: LoopHandle<'static, Self>,
        stop: LoopSignal,
        display: DisplayHandle,
        presenter: mpsc::Sender<ToPresenter>,
        icons: mpsc::Sender<ToIcons>,
        max_fps: Option<u32>,
        snapping: Snapping,
    ) -> anyhow::Result<Self> {
        let clipboard = Clipboard::new(&display);
        let mut seats = SeatState::new();
        let mut seat = seats.new_wl_seat(&display, "seat0");
        // An app can start before any client is there, and some toolkits only
        // look for a keyboard at the start.
        let keyboard = seat.add_keyboard(XkbConfig::default(), 400, 30)?;
        let pointer = seat.add_pointer();
        let output = Output::new(
            "RDP-1".to_owned(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "Roamer".to_owned(),
                model: "RDP".to_owned(),
            },
        );
        output.create_global::<Self>(&display);
        let mut state = Self {
            handle,
            stop,
            started: Instant::now(),
            max_fps,
            rate: Rate::new(u32::MAX, max_fps.map_or(rate::USUAL, |most| most * 1000)),
            compositor: CompositorState::new_v6::<Self>(&display),
            xdg_shell: XdgShellState::new::<Self>(&display),
            shm: ShmState::new::<Self>(&display, []),
            xwayland_shell: XWaylandShellState::new::<Self>(&display),
            seats,
            seat,
            data_device: DataDeviceState::new::<Self>(&display),
            _globals: (
                OutputManagerState::new_with_xdg_output::<Self>(&display),
                ViewporterState::new::<Self>(&display),
                SinglePixelBufferState::new::<Self>(&display),
                CursorShapeManagerState::new::<Self>(&display),
                XdgDecorationState::new::<Self>(&display),
                PointerConstraintsState::new::<Self>(&display),
                RelativePointerManagerState::new::<Self>(&display),
                XWaylandKeyboardGrabState::new::<Self>(&display),
                icons::offer(&display),
            ),
            display,
            keyboard,
            pointer,
            buttons: Vec::new(),
            output,
            work_area: Rectangle::default(),
            screens: Vec::new(),
            windows: Vec::new(),
            next_id: 1,
            placed: 0,
            grabs: Vec::new(),
            snapping,
            moving: None,
            preview: None,
            pressed: None,
            resizing: None,
            cursor: Cursor::new(),
            link: None,
            pointed: None,
            locked: None,
            told_held: None,
            xwm: None,
            dmabuf: DmabufState::new(),
            sync_device: None,
            waits: Vec::new(),
            presenter,
            icons,
            wake: None,
            flushed: Instant::now(),
            play: Play::default(),
            clipboard,
            last_position: None,
        };
        let first = rdp::FIRST_DESKTOP;
        state.set_desktop((first.width.into(), first.height.into()).into(), Vec::new());
        Ok(state)
    }

    pub fn time(&self) -> u32 {
        // Wraps after 49 days, as the protocol expects.
        self.started.elapsed().as_millis() as u32
    }

    fn set_desktop(&mut self, size: Size<i32, Logical>, screens: Vec<Screen>) {
        self.show_output(size);
        let whole = Rectangle::from_size(size);
        self.work_area = screens.first().map_or(whole, |screen| screen.room);
        self.screens = if screens.is_empty() {
            vec![Screen::new(whole)]
        } else {
            screens
        };
    }

    /// Tells the apps about their screen.
    fn show_output(&self, size: Size<i32, Logical>) {
        let mode = OutputMode {
            size: size.to_physical(1),
            refresh: i32::try_from(self.rate.screen()).unwrap_or(i32::MAX),
        };
        for old in self.output.modes() {
            self.output.delete_mode(old);
        }
        let origin = Some((0, 0).into());
        let (transform, scale) = (Some(Transform::Normal), Some(Scale::Integer(1)));
        self.output
            .change_current_state(Some(mode), transform, scale, origin);
        self.output.set_preferred(mode);
    }

    /// What a window can get on a screen of the client. FreeRDP says nothing about it.
    fn rate_on(&self, refresh: Option<u32>) -> Rate {
        let most = self.max_fps.map(|most| most * 1000);
        match refresh {
            Some(refresh) => Rate::new(refresh, most.unwrap_or(u32::MAX)),
            None => Rate::new(u32::MAX, most.unwrap_or(rate::USUAL)),
        }
    }

    /// A window is on another screen of the client.
    pub fn set_refresh(&mut self, id: u32, refresh: u32) {
        let rate = self.rate_on(Some(refresh));
        let Some(window) = self.window_mut(id) else {
            return;
        };
        if window.rate.screen() == rate.screen() {
            return;
        }
        debug!(id, refresh = rate.screen(), "a window is on another screen");
        window.rate = rate.clone();
        if rate.screen() > self.rate.screen() {
            // Apps know of only one screen, which is as fast as the fastest.
            self.rate = rate;
            self.show_output(self.desktop().size);
        }
    }

    /// Takes a desktop that is as large as all of these together.
    pub fn set_screens(&mut self, screens: Vec<Screen>) {
        let areas = screens.iter().map(|screen| screen.area);
        let whole = areas.reduce(Rectangle::merge).unwrap_or_default();
        self.set_desktop((whole.loc + whole.size).to_size(), screens);
    }

    /// Whether we decide where the windows are, and not the client's window manager.
    pub fn places_windows(&self) -> bool {
        self.snapping == Snapping::Host && self.link.as_ref().is_none_or(Link::places_windows)
    }

    /// The part of a screen that is free of panels, for a window that is here.
    pub fn room(&self, area: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
        self.screen(area).room
    }

    fn screen(&self, area: Rectangle<i32, Logical>) -> Screen {
        let middle = area.loc + area.size.downscale(2).to_point();
        let all = Screen {
            area: self.desktop(),
            room: self.work_area,
        };
        snap::screen_at(&self.screens, middle).unwrap_or(all)
    }

    pub fn desktop(&self) -> Rectangle<i32, Logical> {
        let size = self
            .output
            .current_mode()
            .map(|mode| mode.size.to_logical(1));
        Rectangle::from_size(size.unwrap_or_default())
    }

    // ---- Windows ----

    pub fn window(&self, id: u32) -> Option<&Window> {
        self.windows.iter().find(|window| window.id == id)
    }

    pub fn window_mut(&mut self, id: u32) -> Option<&mut Window> {
        self.windows.iter_mut().find(|window| window.id == id)
    }

    /// The window that a surface belongs to, at any depth.
    pub fn window_of(&self, surface: &WlSurface) -> Option<u32> {
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        let of_root = |window: &&Window| window.surface().as_ref() == Some(&root);
        self.windows.iter().find(of_root).map(|window| window.id)
    }

    pub fn add(&mut self, kind: Kind) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        let mut window = Window::new(id, kind, self.rate.clone());
        window.framed_by_client = self.is_framed_by_client();
        self.windows.push(window);
        id
    }

    pub fn remove(&mut self, id: u32) {
        let Some(at) = self.windows.iter().position(|window| window.id == id) else {
            return;
        };
        let window = self.windows.remove(at);
        let focus = self.keyboard.current_focus();
        let had_focus = focus.is_some() && focus == window.focus();
        self.hide(window.id, window.is_told());
        for other in &mut self.windows {
            if other.owner == Some(id) {
                other.owner = window.owner;
            }
        }
        match (self.grabs.last(), window.owner) {
            (Some(popup), _) if window.is_popup() => {
                self.focus(Some(Focus::Wayland(popup.wl_surface().clone())));
            }
            (None, Some(owner)) if had_focus => self.activate(owner),
            _ => {}
        }
        self.focus_top();
    }

    /// Takes a window from the client.
    fn hide(&mut self, id: u32, told: bool) {
        let _ = self.presenter.send(ToPresenter::Remove(id));
        if let (true, Some(link)) = (told, &self.link) {
            link.gone(id);
        }
    }

    /// Where a window is on the desktop.
    pub fn area(&self, window: &Window) -> Rectangle<i32, Logical> {
        let mut position = window.position;
        let mut window_or_owner = window;
        while let Kind::Popup(_) = window_or_owner.kind {
            let Some(owner) = window_or_owner.owner.and_then(|id| self.window(id)) else {
                break;
            };
            position += owner.position + Point::from((0, owner.bar_height()));
            window_or_owner = owner;
        }
        Rectangle::new(position, window.size)
    }

    /// Finds a place for a window that appears.
    fn place(&mut self, id: u32) {
        let Some(window) = self.window(id) else {
            return;
        };
        let owner = window.owner.and_then(|owner| self.window(owner));
        let size = window.size;
        let center = |area: Rectangle<i32, Logical>| {
            area.loc + Point::from(((area.size.w - size.w) / 2, (area.size.h - size.h) / 2))
        };
        let mut position = match owner {
            Some(owner) => center(self.area(owner)),
            None => {
                let step = CASCADE * (self.placed % 8 - 2);
                self.placed += 1;
                center(self.work_area) + Point::from((step, step))
            }
        };
        let area = self.work_area;
        // The top left matters most, because the title bar is there.
        position.x = position
            .x
            .min(area.loc.x + area.size.w - size.w)
            .max(area.loc.x);
        position.y = position
            .y
            .min(area.loc.y + area.size.h - size.h)
            .max(area.loc.y);
        if let Some(window) = self.window_mut(id) {
            window.position = position;
        }
    }

    fn raise(&mut self, id: u32) {
        let mut ids = vec![id];
        // Windows that belong to it come along, in their order.
        for window in &self.windows {
            if window.owner.is_some_and(|owner| ids.contains(&owner)) {
                ids.push(window.id);
            }
        }
        self.windows.sort_by_key(|window| ids.contains(&window.id));
        let Some(xwm) = &mut self.xwm else { return };
        for window in self
            .windows
            .iter()
            .filter(|window| ids.contains(&window.id))
        {
            // Xwayland decides by its own order which window the pointer is in.
            if let Kind::X11(surface) = &window.kind
                && let Err(error) = xwm.raise_window(surface)
            {
                warn!(%error, "could not raise an X11 window");
            }
        }
    }

    pub fn activate(&mut self, id: u32) {
        let Some(window) = self.window(id).filter(|window| !window.is_popup()) else {
            return;
        };
        let focus = window.focus();
        self.raise(id);
        if self.grabs.is_empty() {
            self.focus(focus);
        }
    }

    pub fn focus(&mut self, focus: Option<Focus>) {
        let keyboard = self.keyboard.clone();
        if keyboard.current_focus() == focus {
            return;
        }
        // The window of a menu stays the active one.
        let mut active = match &focus {
            Some(Focus::Wayland(surface)) => self.window_of(surface),
            Some(Focus::X11(surface)) => self.find_x11(surface),
            None => None,
        };
        while let Some(popup) = active
            .and_then(|id| self.window(id))
            .filter(|window| window.is_popup())
        {
            active = popup.owner;
        }
        for window in &mut self.windows {
            window.set_active(active == Some(window.id));
        }
        keyboard.set_focus(self, focus, SERIAL_COUNTER.next_serial());
    }

    fn focus_top(&mut self) {
        // A surface can outlive its window, so it does not count by itself.
        let focused = self.keyboard.current_focus();
        let has_focus = |window: &Window| window.is_shown() && window.focus() == focused;
        if focused.is_some() && self.windows.iter().any(has_focus) {
            return;
        }
        let top = |window: &&Window| window.is_shown() && !window.is_popup() && !window.minimized;
        match self.windows.iter().rfind(top).map(|window| window.id) {
            Some(id) => self.activate(id),
            None => self.focus(None),
        }
    }

    pub fn close(&mut self, id: u32) {
        match self.window(id).map(|window| &window.kind) {
            Some(Kind::Toplevel(toplevel)) => toplevel.send_close(),
            Some(Kind::Popup(popup)) => popup.send_popup_done(),
            Some(Kind::X11(surface)) => {
                if let Err(error) = surface.close() {
                    warn!(%error, "could not close an X11 window");
                }
            }
            None => {}
        }
    }

    /// Closes the popups of the app if the user clicked outside of them.
    pub fn close_popups_outside(&mut self, surface: Option<&WlSurface>) {
        let same_app = |popup: &PopupSurface| {
            surface.is_some_and(|surface| popup.wl_surface().id().same_client_as(&surface.id()))
        };
        if self.grabs.last().is_none_or(same_app) {
            return;
        }
        while let Some(popup) = self.grabs.pop() {
            popup.send_popup_done();
        }
    }

    pub fn set_mode(&mut self, id: u32, mode: Mode) {
        let Some(window) = self.window(id) else {
            return;
        };
        let screen = self.screen(self.area(window));
        let Some(window) = self.window_mut(id) else {
            return;
        };
        if window.mode == mode || window.is_popup() {
            return;
        }
        if window.mode == Mode::Normal && !window.size.is_empty() {
            window.normal = Some(Rectangle::new(window.position, window.size));
        }
        window.mode = mode;
        window.changed = true;
        let area = match mode {
            Mode::Maximized => Some(window.area_in(Place::Whole, screen.room)),
            Mode::Fullscreen => Some(screen.area),
            Mode::Normal => window.normal,
        };
        if let Some(area) = area {
            window.position = area.loc;
        }
        window.configure(area.map(|area| area.size));
    }

    pub fn set_minimized(&mut self, id: u32, minimized: bool) {
        let window = self.window_mut(id).filter(|window| !window.is_popup());
        let Some(window) = window.filter(|window| window.minimized != minimized) else {
            return;
        };
        window.minimized = minimized;
        window.changed = true;
        if minimized {
            self.focus_below(id);
        } else {
            self.activate(id);
        }
    }

    fn focus_below(&mut self, id: u32) {
        let next = |window: &&Window| {
            window.id != id && window.is_shown() && !window.is_popup() && !window.minimized
        };
        match self.windows.iter().rfind(next).map(|window| window.id) {
            Some(id) => self.activate(id),
            None => self.focus(None),
        }
    }

    /// The client's window manager has moved or resized a window.
    fn moved_by_client(&mut self, id: u32, area: Rectangle<i32, Logical>) {
        // Until the user lets go, only the pointer decides.
        if let Some(Drag::Host(change)) = &self.moving
            && change.window == id
        {
            return;
        }
        let room = self.room(area);
        let Some(window) = self.window_mut(id) else {
            return;
        };
        // Only we place popups.
        if window.is_popup() || window.minimized {
            return;
        }
        let Some(told) = &mut window.told else { return };
        if told.moved_by_client(area, Instant::now()) {
            window.take_area(area, room);
            if let Some(Drag::Client(change)) = &self.moving
                && change.window == id
                && change.has_ended()
            {
                self.moving = None;
            }
        }
    }

    // ---- The client ----

    /// Takes the number that Windows has for a layout.
    pub fn set_layout(&mut self, number: u32) {
        let keyboard = self.keyboard.clone();
        if let Err(error) = keyboard.set_xkb_config(self, keys::layout(number)) {
            warn!(%error, "could not set the keyboard layout");
        }
    }

    pub fn client_message(&mut self, message: FromClient) {
        match message {
            FromClient::Ready(client) => {
                info!(desktop = ?client.desktop, "a client is ready");
                let desktop = client.desktop;
                self.rate = self.rate_on(client.refresh);
                for window in &mut self.windows {
                    window.rate = self.rate.clone();
                }
                let size = (desktop.width.into(), desktop.height.into()).into();
                let viewer = client.link.stream();
                if viewer.is_none() {
                    self.set_desktop(size, client.screens);
                } else if self.snapping == Snapping::Host && !client.screens.is_empty() {
                    self.set_screens(client.screens);
                } else {
                    self.set_desktop(size, Vec::new());
                }
                let keyboard = self.keyboard.clone();
                self.pointed = None;
                self.locked = None;
                self.told_held = None;
                self.set_layout(client.keyboard_layout);
                if let Some(keymap) = client.keymap
                    && let Err(error) = keyboard.set_keymap_from_string(self, keymap)
                {
                    warn!(%error, "could not use the client's keymap");
                }
                if let Link::Rdp(link) = &client.link {
                    // Without this, the client's decoders get the size of the first window.
                    link.graphics(|server| server.resize(desktop.width, desktop.height));
                    begin(link);
                }
                let _ = self
                    .presenter
                    .send(ToPresenter::Client(Some(client.link.clone())));
                self.link = Some(client.link);
                match self.link.as_ref().and_then(Link::stream) {
                    Some(viewer) if self.places_windows() => viewer.tell(&ToClient::Places),
                    // It cannot have them at the same edge.
                    Some(_) => self.windows.iter_mut().for_each(Window::unsnap),
                    None => {}
                }
                self.frame_windows();
                self.play = Play::default();
                self.last_position = None;
                self.cursor.forget();
                self.cursor.send(self.link.as_ref());
                self.fit_into_desktop();
                self.clipboard_joined();
                for window in &mut self.windows {
                    // Whoever connects wants to see them. xfreerdp3 sometimes
                    // misses it when a new window starts out minimized, and
                    // then never tells that it was brought back.
                    window.minimized = false;
                    window.forget();
                }
            }
            FromClient::Gone => {
                self.link = None;
                for window in &mut self.windows {
                    if (window.snapped.as_ref()).is_some_and(|snapped| snapped.edges.is_none()) {
                        // The next client cannot know where that was.
                        window.unsnap();
                    }
                }
                self.frame_windows();
                self.pointed = None;
                self.clipboard_left();
                self.play = Play::default();
                self.moving = None;
                self.preview = None;
                self.resizing = None;
                let _ = self.presenter.send(ToPresenter::Client(None));
                self.release_all();
                for window in &mut self.windows {
                    window.forget();
                }
            }
            FromClient::Stop => self.stop.stop(),
            FromClient::Keyboard(event) => self.keyboard_event(&event),
            FromClient::Mouse(event) => self.mouse_event(&event),
            FromClient::Rail(message) => self.rail_message(message),
            FromClient::Clipboard(message) => self.clipboard_message(message),
            FromClient::Stream(message) => self.viewer_message(message),
        }
    }

    /// The title bars of the windows come or go with the client.
    fn frame_windows(&mut self) {
        let framed_by_client = self.is_framed_by_client();
        for window in &mut self.windows {
            let before = window.bar_height();
            window.framed_by_client = framed_by_client;
            window.frame = snap::Frame::default();
            if window.is_shown() {
                window.size.h += window.bar_height() - before;
                window.changed = true;
            }
        }
    }

    fn is_framed_by_client(&self) -> bool {
        let viewer = self.link.as_ref().and_then(Link::stream);
        viewer.is_some_and(Out::draws_frames)
    }

    /// The client cannot show it before its owner.
    pub fn waits_for_owner(&self, window: &Window) -> bool {
        let owner = window.owner.and_then(|owner| self.window(owner));
        owner.is_some_and(|owner| self.link.is_some() && !owner.is_shown())
    }

    /// Brings every window back into sight.
    pub fn fit_into_desktop(&mut self) {
        for at in 0..self.windows.len() {
            let window = &self.windows[at];
            if window.is_popup() {
                continue;
            }
            let Screen { area, room } = self.screen(self.area(window));
            let window = &mut self.windows[at];
            match window.mode {
                Mode::Maximized => window.take(window.area_in(Place::Whole, room)),
                Mode::Fullscreen => window.take(area),
                Mode::Normal => {
                    if let Some(snapped) = &mut window.snapped
                        && let (Some(_), Some(edges)) = (snapped.room, snapped.edges)
                    {
                        snapped.room = Some(room);
                        window.take(window.area_in(Place::Part(edges), room));
                        continue;
                    }
                    let corner = |position: i32, start: i32, length: i32| {
                        position.min(start + length - 2 * CASCADE).max(start)
                    };
                    window.position.x = corner(window.position.x, room.loc.x, room.size.w);
                    window.position.y = corner(window.position.y, room.loc.y, room.size.h);
                }
            }
        }
    }

    fn rail_message(&mut self, message: RailPdu) {
        match message {
            RailPdu::Activate(activate) if activate.enabled => self.activate(activate.window_id),
            RailPdu::Activate(_) => {
                self.close_popups_outside(None);
                self.focus(None);
            }
            RailPdu::SystemCommand(command) => match command.command {
                SystemCommand::Close => self.close(command.window_id),
                SystemCommand::Minimize => self.set_minimized(command.window_id, true),
                SystemCommand::Maximize => {
                    self.set_minimized(command.window_id, false);
                    self.set_mode(command.window_id, Mode::Maximized);
                }
                SystemCommand::Restore => self.restore(command.window_id),
                _ => {}
            },
            RailPdu::WindowMove(change) => {
                let area = change.rectangle;
                if let Some(mut area) = from_edges(area.left, area.top, area.right, area.bottom) {
                    area.loc -= self.origin();
                    self.moved_by_client(change.window_id, area);
                }
            }
            RailPdu::ClientSystemParameters(parameters) => {
                use ironrdp_rail::ClientSystemParameter::WorkArea;
                if let WorkArea(area) = parameters.parameter
                    && let Some(area) = from_edges(area.left, area.top, area.right, area.bottom)
                    && let Some(area) = Rectangle::new(area.loc - self.origin(), area.size)
                        .intersection(self.desktop())
                {
                    debug!(?area, "the client has this much room");
                    self.work_area = area;
                    for screen in &mut self.screens {
                        // With several screens, it is only about the first one.
                        screen.room = screen.area.intersection(area).unwrap_or(screen.area);
                    }
                    self.fit_into_desktop();
                }
            }
            other => debug!(?other, "nothing to do for this message"),
        }
    }

    /// Where our desktop begins for the client.
    pub fn origin(&self) -> Point<i32, Logical> {
        let link = self.link.as_ref().and_then(Link::rdp);
        link.map_or_else(Point::default, |link| link.origin)
    }

    fn restore(&mut self, id: u32) {
        let Some(window) = self.window(id) else {
            return;
        };
        if window.minimized {
            self.set_minimized(id, false);
        } else if window.mode == Mode::Maximized {
            self.set_mode(id, Mode::Normal);
        }
    }

    // ---- What is due ----

    /// Runs after every round of the event loop.
    pub fn refresh(&mut self) {
        let now = Instant::now();
        let mut next: Option<Instant> = None;
        let mut later = |at: Instant| next = Some(next.map_or(at, |next| next.min(at)));
        if let Some(at) = self.play(now) {
            later(at);
        }
        let mut orders = Vec::new();
        for at in 0..self.windows.len() {
            let window = &self.windows[at];
            if !window.is_shown() || self.waits_for_owner(window) {
                continue;
            }
            let area = self.area(window);
            let window = &mut self.windows[at];
            match window.resizing {
                Some(end) if end <= now => window.resizing = None,
                Some(end) => later(end),
                None => {}
            }
            // A mouse says more often where it is than anybody can see.
            let mut drag = match &mut self.moving {
                Some(Drag::Host(change)) if change.window == window.id => Some(change),
                _ => None,
            };
            if let Some(at) = drag
                .as_ref()
                .and_then(|drag| drag.next)
                .filter(|at| *at > now)
            {
                later(at);
                continue;
            }
            window.place_x11(area.loc);
            let shown = window.shown(area);
            if let Some(Link::Rdp(link)) = &self.link
                && self.play.window.is_none()
            {
                let told = &mut window.told;
                let (order, retry) = shown::update(window.id, told, &shown, now, link.is_xfreerdp);
                if let Some(drag) = &mut drag
                    && order.is_some()
                {
                    drag.next = Some(now + self.rate.interval());
                }
                orders.extend(order);
                if let Some(at) = retry {
                    later(at);
                }
            }
        }
        if self.link.as_ref().is_some_and(|link| link.rdp().is_some()) {
            self.show_preview(&mut orders);
        }
        // They go first, because a frame needs its window.
        match self.link.clone() {
            Some(Link::Rdp(link)) => link.windows(orders),
            Some(Link::Stream(out)) => self.tell_viewer(&out),
            None => {}
        }
        if let Some(at) = self.show_icons(now) {
            later(at);
        }
        if let Some(at) = self.hand_over(now) {
            later(at);
        }
        let time = self.started.elapsed();
        for at in 0..self.windows.len() {
            let window = &self.windows[at];
            let place = self.area(window).loc;
            let seen = self.link.is_some()
                && !window.minimized
                && self.has_screen(window.id, window.owner);
            let on_screen = self.play.window.is_some().then_some(place);
            let window = &mut self.windows[at];
            let interval = if seen {
                window.rate.interval()
            } else {
                UNSEEN_INTERVAL
            };
            if window.changed && window.is_shown() && !window.busy {
                if window.pace.due > now {
                    later(window.pace.due);
                } else {
                    window.pace.presented(now, interval);
                    let frame = seen.then(|| window.frame()).flatten();
                    if let Some(mut frame) = frame {
                        frame.on_screen = on_screen;
                        (window.busy, window.queued) = (true, true);
                        window.sent = now;
                        let _ = self.presenter.send(ToPresenter::Frame(frame));
                    }
                }
            }
            // What it draws now would replace what nobody has seen yet. With 60 frames in a
            // second there is time to encode one before the app draws the next, and games
            // then have fewer of them in their queue. A faster rate needs both at once.
            let waits = window.queued || (window.busy && window.rate.pictures() <= 60);
            if waits || (seen && window.is_shown() && window.changed) {
                continue;
            }
            match window.pace.ask_at {
                Some(at) if at > now => later(at),
                Some(_) => {
                    window.pace.asked(now);
                    window.waiting = 0;
                    window.replaced = Replaced::default();
                    if let Some(surface) = window.surface() {
                        let (output, always) = (&self.output, Some(Duration::ZERO));
                        send_frames_surface_tree(&surface, output, time, always, |_, _| None);
                    }
                }
                None => {}
            }
        }
        let flush = self.flushed + FLUSH_INTERVAL;
        if flush > now {
            next = Some(next.map_or(flush, |next| next.min(flush)));
        } else {
            self.flushed = now;
            if let Err(error) = self.display.flush_clients() {
                debug!(%error, "could not write to an app");
            }
        }
        self.wake_at(next);
    }

    fn wake_at(&mut self, next: Option<Instant>) {
        if self.wake.as_ref().map(|(at, _)| *at) == next {
            return;
        }
        if let Some((_, token)) = self.wake.take() {
            self.handle.remove(token);
        }
        let Some(at) = next else { return };
        let timer = Timer::from_deadline(at);
        let inserted = self.handle.insert_source(timer, |_, (), state: &mut Self| {
            state.wake = None;
            TimeoutAction::Drop
        });
        match inserted {
            Ok(token) => self.wake = Some((at, token)),
            Err(error) => warn!(%error, "could not set a timer"),
        }
    }

    pub fn begun(&mut self, id: u32, held: Duration) {
        if let Some(window) = self.window_mut(id) {
            window.queued = false;
            window.pace.held(held);
        }
    }

    pub fn presented(&mut self, id: u32) {
        let has_viewer = self.link.as_ref().and_then(Link::stream).is_some();
        if let Some(window) = self.window_mut(id) {
            (window.busy, window.queued) = (false, false);
            if has_viewer {
                let now = Instant::now();
                window.rate.spent(Stage::Host, now - window.sent);
                if window.rate.sent(now) {
                    info!(id, pictures = window.rate.pictures(), "another rate");
                }
            }
        }
    }

    pub fn seen_by_client(&mut self, id: u32) {
        if let Some(told) = self.window_mut(id).and_then(|it| it.told.as_mut()) {
            told.seen_by_client(Instant::now());
        }
    }

    // ---- Apps ----

    pub fn committed(&mut self, surface: &WlSurface) {
        let Some(id) = self.window_of(surface) else {
            return;
        };
        let Some(at) = self.windows.iter().position(|window| window.id == id) else {
            return;
        };
        let window = &mut self.windows[at];
        if window.has_news() {
            window.changed = true;
            if let Some(took) = window.pace.drawn(Instant::now()) {
                window.rate.spent(Stage::App, took);
            }
        }
        let Some(root) = window.surface() else { return };
        match &window.kind {
            Kind::Toplevel(toplevel) => {
                if !toplevel.is_initial_configure_sent() {
                    let bounds = self.work_area.size;
                    toplevel.with_pending_state(|pending| pending.bounds = Some(bounds));
                    toplevel.send_configure();
                }
            }
            Kind::X11(_) => {}
            Kind::Popup(popup) => {
                if !popup.is_initial_configure_sent() && popup.send_configure().is_err() {
                    debug!("a popup changed that was not allowed to");
                }
            }
        }
        let has_buffer =
            with_renderer_surface_state(&root, |state| state.buffer().is_some()).unwrap_or(false);
        let was_shown = window.is_shown();
        let size = if has_buffer {
            window.geometry().size + Size::from((0, window.bar_height()))
        } else {
            Size::default()
        };
        if window.size != size {
            window.size = size;
            window.resizing = None;
            window.stay_at_edges();
        }
        match (was_shown, window.is_shown()) {
            (false, true) => {
                if !window.is_popup() {
                    if window.mode == Mode::Normal {
                        self.place(id);
                    }
                    self.activate(id);
                }
            }
            (true, false) => {
                let told = window.is_told();
                window.forget();
                self.hide(id, told);
                self.focus_top();
            }
            _ => {}
        }
    }

    pub fn remove_surface(&mut self, surface: &WlSurface) {
        self.grabs.retain(|popup| popup.wl_surface() != surface);
        if let Some(id) = self.window_of(surface) {
            self.remove(id);
        }
    }
}

/// Gives nothing if the client sent something that is not an area.
pub fn from_edges<T: Into<i32>>(
    left: T,
    top: T,
    right: T,
    bottom: T,
) -> Option<Rectangle<i32, Logical>> {
    let (left, top) = (left.into(), top.into());
    let (width, height) = (right.into() - left, bottom.into() - top);
    (width > 0 && height > 0).then(|| Rectangle::new((left, top).into(), (width, height).into()))
}

pub fn clamp(value: i32) -> i16 {
    i16::try_from(value.clamp(i16::MIN.into(), i16::MAX.into())).expect("in range")
}

/// Tells a new client that it gets windows and no desktop.
pub fn begin(link: &rdp::Link) {
    for parameter in [
        ServerSystemParameter::ScreenSaverSecure,
        ServerSystemParameter::ScreenSaverActive,
    ] {
        link.rail(&RailPdu::ServerSystemParameters(
            ServerSystemParametersPdu {
                parameter,
                enabled: false,
            },
        ));
    }
    link.rail(&RailPdu::ZOrderSync(ZOrderSyncPdu {
        window_id_marker: MARKER_WINDOW,
    }));
    let desktop = MonitoredDesktop {
        hooked: false,
        arc_began: false,
        arc_completed: false,
        active_window_id: None,
        z_order: None,
    };
    let orders = [
        MonitoredDesktop {
            hooked: true,
            arc_began: true,
            ..desktop.clone()
        },
        MonitoredDesktop {
            active_window_id: Some(MonitoredDesktop::NO_ACTIVE_WINDOW),
            z_order: Some(vec![MARKER_WINDOW]),
            ..desktop.clone()
        },
        MonitoredDesktop {
            arc_completed: true,
            ..desktop
        },
    ];
    let order = |desktop| WindowingOrder::Desktop(DesktopOrder::ActivelyMonitored(desktop));
    link.windows(orders.map(order).into());
}

impl CompositorHandler for State {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        if let Some(xwayland) = client.get_data::<XWaylandClientData>() {
            return &xwayland.compositor_state;
        }
        let state = client.get_data::<ClientState>();
        &state.expect("every app gets one").compositor
    }

    fn new_surface(&mut self, surface: &WlSurface) {
        add_pre_commit_hook::<Self, _>(surface, |state, _, surface| {
            state.wait_for_buffer(surface);
        });
    }

    fn destroyed(&mut self, surface: &WlSurface) {
        self.forget_uses(surface);
    }

    fn commit(&mut self, surface: &WlSurface) {
        let buffer = || with_renderer_surface_state(surface, |state| state.buffer().cloned());
        let old = buffer().flatten();
        on_commit_buffer_handler::<Self>(surface);
        let is_replaced = |old: &Buffer| {
            get_dmabuf(old).is_ok() && buffer().flatten().is_none_or(|new| *new != **old)
        };
        let old = old.filter(is_replaced);
        let uses = with_states(surface, |states| {
            let mut uses = states.cached_state.get::<Uses>();
            std::mem::take(&mut uses.current().replaced)
        });
        if let Some(id) = self.window_of(surface)
            && let Some(window) = self.window_mut(id)
        {
            window.replaced.buffers.extend(old);
            window.replaced.uses.extend(uses);
        }
        self.cursor.committed(surface, self.link.as_ref());
        if !is_sync_subsurface(surface) {
            self.committed(surface);
        }
    }
}

impl BufferHandler for State {
    fn buffer_destroyed(&mut self, _: &WlBuffer) {}
}

impl DmabufHandler for State {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf
    }

    fn dmabuf_imported(&mut self, _: &DmabufGlobal, buffer: Dmabuf, notifier: ImportNotifier) {
        let _ = self.presenter.send(ToPresenter::Import(buffer, notifier));
    }
}

impl ShmHandler for State {
    fn shm_state(&self) -> &ShmState {
        &self.shm
    }
}

impl SeatHandler for State {
    type KeyboardFocus = Focus;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seats
    }

    fn focus_changed(&mut self, seat: &Seat<Self>, focus: Option<&Focus>) {
        let surface = focus.and_then(smithay::wayland::seat::WaylandFocus::wl_surface);
        let client = surface.and_then(|surface| self.display.get_client(surface.id()).ok());
        set_data_device_focus(&self.display, seat, client.clone());
        set_primary_focus(&self.display, seat, client);
    }

    fn cursor_image(&mut self, _: &Seat<Self>, status: CursorImageStatus) {
        self.cursor.set(status, self.link.as_ref());
    }
}

impl DataDeviceHandler for State {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data_device
    }
}

impl ClientDndGrabHandler for State {}
impl ServerDndGrabHandler for State {}
impl OutputHandler for State {}
// The protocol for the shapes of the pointer includes those of tablets.
impl TabletSeatHandler for State {}

smithay::delegate_compositor!(State);
smithay::delegate_cursor_shape!(State);
smithay::delegate_data_device!(State);
smithay::delegate_dmabuf!(State);
smithay::delegate_output!(State);
smithay::delegate_seat!(State);
smithay::delegate_shm!(State);
smithay::delegate_single_pixel_buffer!(State);
smithay::delegate_viewporter!(State);
smithay::delegate_xwayland_shell!(State);

pub fn new_client_data() -> Arc<ClientState> {
    Arc::default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_real_areas_are_taken_from_the_client() {
        let area = Rectangle::new((-5, 10).into(), (15, 20).into());
        assert_eq!(from_edges(-5_i16, 10, 10, 30), Some(area));
        assert_eq!(from_edges(0_u16, 900, 1300, 0), None);
        assert_eq!(from_edges(i16::MAX, 0, i16::MIN, 10), None);
        assert_eq!(from_edges(3_i16, 3, 3, 30), None);
    }
}
