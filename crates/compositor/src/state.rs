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
    LocalMoveSizePdu, MoveSizeType, RailPdu, ServerSystemParameter, ServerSystemParametersPdu,
    SystemCommand, ZOrderSyncPdu,
};
use roamer_protocol::stream::ToClient;
use smithay::{
    backend::{
        allocator::{Format, dmabuf::Dmabuf},
        drm::DrmDeviceFd,
        renderer::utils::{on_commit_buffer_handler, with_renderer_surface_state},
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
            backend::{ClientData, ClientId, DisconnectReason},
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
        drm_syncobj::{
            DrmSyncobjCachedState, DrmSyncobjHandler, DrmSyncobjState, supports_syncobj_eventfd,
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
    focus::Focus,
    input::BUTTON_LEFT,
    keys,
    link::Link,
    play::Play,
    present::{Done, ToPresenter},
    rdp::{self, FromClient},
    shown::{self, MOVING, Mode},
    stream::{self, Out},
    title::Part,
    window::{Kind, RESIZE_TIME, Window},
};

/// Stands for the desktop in the order of windows. It is never shown.
const MARKER_WINDOW: u32 = u32::MAX - 1;
/// How often apps draw while nobody looks.
const UNSEEN_INTERVAL: Duration = Duration::from_millis(200);
/// Mesa asks over and over while it waits for a buffer, as fast as it gets
/// answers. So they do not go out more often than this.
const FLUSH_INTERVAL: Duration = Duration::from_micros(250);
/// How far a new window is from the one before.
const CASCADE: i32 = 32;
/// How far the pointer goes before a click becomes a drag.
const DRAG_START: i32 = 8;
/// While a drag that we have started goes on, xfreerdp3 does not say where the
/// window is, not even at the end. After we have ended it, it does, and the
/// window manager drags on. But if we end it before the window manager has moved
/// the window for the first time, xfreerdp3 stops the drag. It nearly always says
/// by itself that this is done. This is for when it does not.
const HANDING_OVER: Duration = Duration::from_secs(1);
/// How long the client's window manager may take to move a window. xfreerdp3
/// begins a drag where the window is, not where it has asked for it to be.
const APPLYING: Duration = Duration::from_millis(20);
/// How long the client's window manager may take to bring a window off an edge.
const SETTLING: Duration = Duration::from_millis(150);
/// What the client said about the pointer before it knew of the drag is here by
/// then, also over a slow network.
const IN_FLIGHT: Duration = Duration::from_millis(500);

pub struct State {
    pub handle: LoopHandle<'static, Self>,
    stop: LoopSignal,
    pub display: DisplayHandle,
    started: Instant,
    /// The shortest time between two frames of a window.
    interval: Duration,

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
    ),
    pub keyboard: KeyboardHandle<Self>,
    pub pointer: PointerHandle<Self>,
    /// The mouse buttons that are held.
    pub buttons: Vec<u32>,
    output: Output,

    /// The part of the desktop that panels leave free.
    pub work_area: Rectangle<i32, Logical>,
    /// From the bottom to the top.
    pub windows: Vec<Window>,
    next_id: u32,
    placed: i32,
    /// Popups that close when the user clicks elsewhere, the newest last.
    pub grabs: Vec<PopupSurface>,
    pub moving: Option<Move>,
    /// The last press on one of our frames.
    pub pressed: Option<((u32, Part), Instant)>,
    resizing: Option<Resize>,

    pub cursor: Cursor,
    pub link: Option<Link>,
    /// The window with the pointer, if the client says so.
    pub pointed: Option<u32>,
    /// The window whose game has the pointer, as far as a viewer knows.
    pub locked: Option<u32>,
    pub xwm: Option<X11Wm>,
    dmabuf: DmabufState,
    /// Nothing if the GPU or its driver cannot do that.
    syncobj: Option<DrmSyncobjState>,
    pub xwayland_shell: XWaylandShellState,
    pub presenter: mpsc::Sender<ToPresenter>,
    wake: Option<(Instant, RegistrationToken)>,
    pub play: Play,
    pub clipboard: Clipboard,
    /// Where the client's pointer was.
    pub last_position: Option<Point<f64, Logical>>,
    /// When apps last got what there was for them.
    flushed: Instant,
}

/// The user drags a window.
pub struct Move {
    window: u32,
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
    /// We end our part at this time, or else when the button is up.
    Theirs { end: Option<Instant> },
    /// The client's window manager still does, and our part has ended. Next the
    /// client says where the window is. If it only says where the pointer is, and
    /// that is not from before this time, the button was already up.
    Ended { stale: Instant },
}

/// The client resizes this window by itself, because it takes only one size a
/// second from us.
struct Resize {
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
        if supports_syncobj_eventfd(&device) {
            self.syncobj = Some(DrmSyncobjState::new::<Self>(&self.display, device));
        }
        Ok(())
    }

    /// A buffer of the GPU counts only once the GPU has finished it.
    fn wait_for_buffer(&mut self, surface: &WlSurface) {
        let (buffer, acquire) = with_states(surface, |states| {
            let mut attributes = states.cached_state.get::<SurfaceAttributes>();
            let buffer = match &attributes.pending().buffer {
                Some(BufferAssignment::NewBuffer(buffer)) => get_dmabuf(buffer).ok().cloned(),
                _ => None,
            };
            let mut syncobj = states.cached_state.get::<DrmSyncobjCachedState>();
            (buffer, syncobj.pending().acquire_point.clone())
        });
        let (Some(buffer), Some(client)) = (buffer, surface.client()) else {
            return;
        };
        let cleared = move |state: &mut Self| {
            let display = state.display.clone();
            state
                .client_compositor_state(&client)
                .blocker_cleared(state, &display);
        };
        if let Some(acquire) = acquire {
            if let Ok((blocker, source)) = acquire.generate_blocker() {
                let source = self.handle.insert_source(source, move |(), (), state| {
                    cleared(state);
                    Ok(())
                });
                if source.is_ok() {
                    add_blocker(surface, blocker);
                }
            }
        } else if let Ok((blocker, source)) = buffer.generate_blocker(Interest::READ) {
            let source = self.handle.insert_source(source, move |_, _, state| {
                cleared(state);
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
        max_fps: u32,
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
            interval: Duration::from_secs(1) / max_fps,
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
            ),
            display,
            keyboard,
            pointer,
            buttons: Vec::new(),
            output,
            work_area: Rectangle::default(),
            windows: Vec::new(),
            next_id: 1,
            placed: 0,
            grabs: Vec::new(),
            moving: None,
            pressed: None,
            resizing: None,
            cursor: Cursor::new(),
            link: None,
            pointed: None,
            locked: None,
            xwm: None,
            dmabuf: DmabufState::new(),
            syncobj: None,
            presenter,
            wake: None,
            flushed: Instant::now(),
            play: Play::default(),
            clipboard,
            last_position: None,
        };
        let first = rdp::FIRST_DESKTOP;
        state.set_desktop((first.width.into(), first.height.into()).into());
        Ok(state)
    }

    pub fn time(&self) -> u32 {
        // Wraps after 49 days, as the protocol expects.
        self.started.elapsed().as_millis() as u32
    }

    fn set_desktop(&mut self, size: Size<i32, Logical>) {
        let refresh = 1_000_000_000 / i32::try_from(self.interval.as_micros()).unwrap_or(i32::MAX);
        let mode = OutputMode {
            size: size.to_physical(1),
            refresh,
        };
        for old in self.output.modes() {
            self.output.delete_mode(old);
        }
        let origin = Some((0, 0).into());
        let (transform, scale) = (Some(Transform::Normal), Some(Scale::Integer(1)));
        self.output
            .change_current_state(Some(mode), transform, scale, origin);
        self.output.set_preferred(mode);
        self.work_area = Rectangle::from_size(size);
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
        let mut window = Window::new(id, kind);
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
        let (work_area, desktop) = (self.work_area, self.desktop());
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
            Mode::Maximized => Some(work_area),
            Mode::Fullscreen => Some(desktop),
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
        let work_area = self.work_area;
        let Some(window) = self.window_mut(id) else {
            return;
        };
        // Only we place popups.
        if window.is_popup() || window.minimized {
            return;
        }
        let Some(told) = &mut window.told else { return };
        if told.moved_by_client(area, Instant::now()) {
            window.take_area(area, work_area);
            let ended = |change: &mut Move| {
                matches!(change.hand, Hand::Ended { .. }) && change.window == id
            };
            self.moving.take_if(ended);
        }
    }

    pub fn start_move(&mut self, id: u32) {
        let Some(window) = self.window(id) else {
            return;
        };
        if self.buttons.is_empty() || window.mode == Mode::Fullscreen {
            return;
        }
        if let Some(viewer) = self.link.as_ref().and_then(Link::stream) {
            return viewer.tell(&ToClient::Move(id));
        }
        let pointer = self.pointer.clone();
        // An app may take a while to ask for this.
        let start = pointer
            .grab_start_data()
            .map_or(pointer.current_location(), |press| press.location)
            .to_i32_round();
        let inside = start - self.area(window).loc;
        self.moving = Some(Move {
            window: id,
            inside,
            start,
            settled: Instant::now(),
            hand: Hand::Ours,
        });
        // The app gets nothing more of this drag.
        let (serial, time) = (SERIAL_COUNTER.next_serial(), self.time());
        pointer.unset_grab(self, serial, time);
    }

    /// Moves the window that the user drags. Returns whether there is one.
    pub fn continue_move(&mut self, pointer: Point<i32, Logical>) -> bool {
        let Some(change) = &mut self.moving else {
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
                self.finish_move(pointer);
                return false;
            }
        }
        let now = Instant::now();
        let way = pointer - change.start;
        let is_drag = way.x.abs().max(way.y.abs()) >= DRAG_START;
        let width = window.width_off_edges();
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
    fn hand_over(&mut self, now: Instant) -> Option<Instant> {
        let (change, link) = (self.moving.as_ref()?, self.link.clone()?);
        let (id, hand, start) = (change.window, change.hand, change.start);
        let Some(window) = self.window(id) else {
            self.moving = None;
            return None;
        };
        let area = self.area(window);
        match hand {
            Hand::Placed { at } if at > now => return Some(at),
            Hand::Placed { .. } => {
                self.moving.as_mut()?.hand = Hand::Ready;
                self.window_mut(id)?.position.x += 1;
                return Some(now);
            }
            Hand::Theirs { end: Some(end) } if end > now => return Some(end),
            Hand::Theirs { end: Some(_) } => {
                self.tell_move(id, None);
                let change = self.moving.take()?;
                // The client may not say when it is up.
                self.button(BUTTON_LEFT, false);
                let stale = now + IN_FLIGHT;
                let hand = Hand::Ended { stale };
                self.moving = Some(Move { hand, ..change });
            }
            Hand::Ready if self.play.window.is_none() => {
                let told = window.told.as_ref();
                if told.is_none_or(|told| told.shown.area != area) {
                    return None;
                }
                let end = link.is_xfreerdp().then(|| now + HANDING_OVER);
                let change = self.moving.as_mut()?;
                change.hand = Hand::Theirs { end };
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
                return end;
            }
            _ => {}
        }
        None
    }

    /// The button is up before our part of the drag was over.
    pub fn finish_move(&mut self, pointer: Point<i32, Logical>) {
        let Some(change) = self.moving.take() else {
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
        let work_area = self.work_area;
        let is_exact = self.link.as_ref().is_some_and(|link| !link.is_xfreerdp());
        if let Some(window) = self.window_mut(change.window)
            && window.mode == Mode::Normal
        {
            let place = pointer - change.inside;
            if is_exact {
                window.position = place;
                if let Some(told) = &mut window.told {
                    told.moved_by_client(Rectangle::new(place, window.size), Instant::now());
                }
                return;
            }
            let area = Rectangle::new(place, window.size);
            // It ignores places until it knows that the drag is over.
            if let Some(told) = &mut window.told {
                told.resized_by_client(area, Instant::now() + MOVING);
            }
            window.take_area(area, work_area);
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
        let work_area = self.work_area;
        let Some(window) = self.window_mut(change.window) else {
            return;
        };
        if window.mode == Mode::Normal && pointer != change.pointer {
            let area = change.result(pointer, window.size_limits().0);
            if let Some(told) = &mut window.told {
                told.resized_by_client(area, Instant::now());
            }
            window.take_area(area, work_area);
        }
    }

    fn tell_resize(&self, change: &Resize, is_start: bool, pointer: Point<i32, Logical>) {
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
                self.set_desktop((desktop.width.into(), desktop.height.into()).into());
                let keyboard = self.keyboard.clone();
                self.pointed = None;
                self.locked = None;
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
                if self.link.take().is_some_and(|link| link.stream().is_some()) {
                    // The next client cannot have it at the same edge.
                    self.windows.iter_mut().for_each(Window::unsnap);
                }
                self.frame_windows();
                self.pointed = None;
                self.clipboard_left();
                self.play = Play::default();
                self.moving = None;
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
    fn fit_into_desktop(&mut self) {
        let (work_area, desktop) = (self.work_area, self.desktop());
        for window in self.windows.iter_mut().filter(|window| !window.is_popup()) {
            let area = match window.mode {
                Mode::Maximized => work_area,
                Mode::Fullscreen => desktop,
                Mode::Normal => {
                    let corner = |position: i32, start: i32, length: i32| {
                        position.min(start + length - 2 * CASCADE).max(start)
                    };
                    window.position.x =
                        corner(window.position.x, work_area.loc.x, work_area.size.w);
                    window.position.y =
                        corner(window.position.y, work_area.loc.y, work_area.size.h);
                    continue;
                }
            };
            window.position = area.loc;
            window.configure(Some(area.size));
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
                if let Some(area) = from_edges(area.left, area.top, area.right, area.bottom) {
                    self.moved_by_client(change.window_id, area);
                }
            }
            RailPdu::ClientSystemParameters(parameters) => {
                use ironrdp_rail::ClientSystemParameter::WorkArea;
                if let WorkArea(area) = parameters.parameter
                    && let Some(area) = from_edges(area.left, area.top, area.right, area.bottom)
                    && let Some(area) = area.intersection(self.desktop())
                {
                    debug!(?area, "the client has this much room");
                    self.work_area = area;
                    self.fit_into_desktop();
                }
            }
            other => debug!(?other, "nothing to do for this message"),
        }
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
            window.place_x11(area.loc);
            let shown = window.shown(area);
            if let Some(Link::Rdp(link)) = &self.link
                && self.play.window.is_none()
            {
                let told = &mut window.told;
                let (order, retry) = shown::update(window.id, told, &shown, now, link.is_xfreerdp);
                orders.extend(order);
                if let Some(at) = retry {
                    later(at);
                }
            }
        }
        // They go first, because a frame needs its window.
        match self.link.clone() {
            Some(Link::Rdp(link)) => link.windows(orders),
            Some(Link::Stream(out)) => self.tell_viewer(&out),
            None => {}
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
            let interval = if seen { self.interval } else { UNSEEN_INTERVAL };
            if window.changed && window.is_shown() && !window.busy {
                if window.pace.due > now {
                    later(window.pace.due);
                } else {
                    window.pace.presented(now, interval);
                    let frame = seen.then(|| window.frame()).flatten();
                    if let Some(mut frame) = frame {
                        frame.on_screen = on_screen;
                        window.busy = true;
                        let _ = self.presenter.send(ToPresenter::Frame(frame));
                    }
                }
            }
            // What it draws now would replace what nobody has seen yet.
            if window.busy || (seen && window.is_shown() && window.changed) {
                continue;
            }
            match window.pace.ask_at {
                Some(at) if at > now => later(at),
                Some(_) => {
                    window.pace.asked(now);
                    window.replaced.clear();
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

    pub fn presented(&mut self, done: &Done) {
        if let Some(window) = self.window_mut(done.window) {
            window.busy = false;
            window.pace.held(done.held);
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
        window.changed = true;
        window.pace.drawn(Instant::now());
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
fn from_edges<T: Into<i32>>(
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

    fn commit(&mut self, surface: &WlSurface) {
        let buffer = || with_renderer_surface_state(surface, |state| state.buffer().cloned());
        let old = buffer().flatten();
        on_commit_buffer_handler::<Self>(surface);
        if let Some(old) = old.filter(|old| get_dmabuf(old).is_ok())
            && buffer().flatten().is_none_or(|new| *new != *old)
            && let Some(id) = self.window_of(surface)
            && let Some(window) = self.window_mut(id)
        {
            window.replaced.push(old);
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

impl DrmSyncobjHandler for State {
    fn drm_syncobj_state(&mut self) -> Option<&mut DrmSyncobjState> {
        self.syncobj.as_mut()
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
smithay::delegate_drm_syncobj!(State);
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
