//! What apps ask for.

use std::os::fd::OwnedFd;

use smithay::{
    backend::renderer::utils::on_commit_buffer_handler,
    desktop::{PopupKeyboardGrab, PopupKind, PopupPointerGrab, find_popup_root_surface},
    input::{
        Seat, SeatHandler, SeatState,
        pointer::{CursorImageStatus, Focus as Take, PointerHandle},
    },
    reexports::{
        wayland_protocols::xdg::{
            decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecorationMode,
            shell::server::xdg_toplevel::ResizeEdge,
        },
        wayland_server::{
            Client, Resource,
            backend::ClientData,
            protocol::{
                wl_buffer::WlBuffer, wl_output::WlOutput, wl_seat::WlSeat, wl_surface::WlSurface,
            },
        },
    },
    utils::{Logical, Point, Serial},
    wayland::{
        buffer::BufferHandler,
        compositor::{CompositorClientState, CompositorHandler, CompositorState, get_parent},
        output::OutputHandler,
        pointer_constraints::PointerConstraintsHandler,
        selection::{
            SelectionHandler,
            data_device::{
                ClientDndGrabHandler, DataDeviceHandler, DataDeviceState, ServerDndGrabHandler,
                set_data_device_focus,
            },
            ext_data_control, wlr_data_control,
        },
        shell::xdg::{
            PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
            decoration::XdgDecorationHandler,
        },
        shm::{ShmHandler, ShmState},
        tablet_manager::TabletSeatHandler,
    },
};

use crate::{
    state::State,
    window::{Mode, Window},
};

#[derive(Default)]
pub struct ClientState(CompositorClientState);

impl ClientData for ClientState {}

impl CompositorHandler for State {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client
            .get_data::<ClientState>()
            .expect("every app gets one")
            .0
    }

    fn commit(&mut self, surface: &WlSurface) {
        on_commit_buffer_handler::<Self>(surface);
        self.popups.commit(surface);
        if get_parent(surface).is_none() {
            self.committed(surface);
        }
    }
}

impl BufferHandler for State {
    fn buffer_destroyed(&mut self, _: &WlBuffer) {}
}

impl ShmHandler for State {
    fn shm_state(&self) -> &ShmState {
        &self.shm
    }
}

impl XdgShellHandler for State {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        self.windows.push(Window::new(surface));
    }

    fn new_popup(&mut self, surface: PopupSurface, positioner: PositionerState) {
        self.place_popup(&surface, positioner);
        let _ = self.popups.track_popup(PopupKind::Xdg(surface));
    }

    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        self.place_popup(&surface, positioner);
        surface.send_repositioned(token);
    }

    fn grab(&mut self, surface: PopupSurface, _: WlSeat, serial: Serial) {
        let popup = PopupKind::Xdg(surface);
        let Ok(root) = find_popup_root_surface(&popup) else {
            return;
        };
        let grab = self.popups.grab_popup(root, popup, &self.seat, serial);
        let Ok(grab) = grab else { return };
        let (keyboard, pointer) = (self.keyboard.clone(), self.pointer.clone());
        keyboard.set_focus(self, grab.current_grab(), serial);
        keyboard.set_grab(self, PopupKeyboardGrab::new(&grab), serial);
        pointer.set_grab(self, PopupPointerGrab::new(&grab), serial, Take::Keep);
    }

    fn move_request(&mut self, surface: ToplevelSurface, _: WlSeat, _: Serial) {
        if let Some(at) = self.window_of(surface.wl_surface()) {
            self.start_move(at);
        }
    }

    fn resize_request(&mut self, surface: ToplevelSurface, _: WlSeat, _: Serial, edge: ResizeEdge) {
        if let Some(at) = self.window_of(surface.wl_surface()) {
            self.start_resize(at, edge);
        }
    }

    fn maximize_request(&mut self, surface: ToplevelSurface) {
        self.wants(&surface, Mode::Maximized);
    }

    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        self.wants(&surface, Mode::Free);
    }

    fn fullscreen_request(&mut self, surface: ToplevelSurface, _: Option<WlOutput>) {
        self.wants(&surface, Mode::Fullscreen);
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        self.wants(&surface, Mode::Free);
    }

    fn minimize_request(&mut self, surface: ToplevelSurface) {
        if let Some(at) = self.window_of(surface.wl_surface()) {
            self.minimize(at);
        }
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        self.windows.retain(|window| window.toplevel != surface);
        self.activate_top();
    }
}

impl State {
    /// The protocol wants an answer even if nothing changes.
    fn wants(&mut self, surface: &ToplevelSurface, mode: Mode) {
        if let Some(at) = self.window_of(surface.wl_surface()) {
            self.set_mode(at, mode);
        }
        if surface.is_initial_configure_sent() {
            surface.send_configure();
        }
    }

    /// Keeps all of it on the screen.
    fn place_popup(&self, popup: &PopupSurface, positioner: PositionerState) {
        let parent = popup.get_parent_surface();
        let place = parent
            .and_then(|parent| self.place_of(&parent))
            .unwrap_or_default();
        let mut screen = self.screen();
        screen.loc -= place;
        popup.with_pending_state(|pending| {
            pending.geometry = positioner.get_unconstrained_geometry(screen);
            pending.positioner = positioner;
        });
    }
}

impl XdgDecorationHandler for State {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        decorate(&toplevel, DecorationMode::ServerSide);
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, mode: DecorationMode) {
        decorate(&toplevel, mode);
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        decorate(&toplevel, DecorationMode::ServerSide);
    }
}

fn decorate(toplevel: &ToplevelSurface, mode: DecorationMode) {
    toplevel.with_pending_state(|pending| pending.decoration_mode = Some(mode));
    if toplevel.is_initial_configure_sent() {
        toplevel.send_pending_configure();
    }
}

impl SeatHandler for State {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seats
    }

    fn focus_changed(&mut self, seat: &Seat<Self>, focus: Option<&WlSurface>) {
        let client = focus.and_then(Resource::client);
        set_data_device_focus(&self.display, seat, client);
    }

    fn cursor_image(&mut self, _: &Seat<Self>, _: CursorImageStatus) {}
}

impl PointerConstraintsHandler for State {
    fn new_constraint(&mut self, surface: &WlSurface, pointer: &PointerHandle<Self>) {
        if pointer.current_focus().as_ref() == Some(surface) {
            self.allow_lock();
        }
    }

    fn cursor_position_hint(
        &mut self,
        _: &WlSurface,
        _: &PointerHandle<Self>,
        _: Point<f64, Logical>,
    ) {
    }
}

impl SelectionHandler for State {
    type SelectionUserData = ();

    fn send_selection(
        &mut self,
        _: smithay::wayland::selection::SelectionTarget,
        _: String,
        _: OwnedFd,
        _: Seat<Self>,
        (): &(),
    ) {
    }
}

impl DataDeviceHandler for State {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data_device
    }
}

impl ext_data_control::DataControlHandler for State {
    fn data_control_state(&self) -> &ext_data_control::DataControlState {
        &self.data_control
    }
}

impl wlr_data_control::DataControlHandler for State {
    fn data_control_state(&self) -> &wlr_data_control::DataControlState {
        &self.old_data_control
    }
}

impl ClientDndGrabHandler for State {}
impl ServerDndGrabHandler for State {}
impl OutputHandler for State {}
// The protocol for the shapes of the pointer includes those of tablets.
impl TabletSeatHandler for State {}

smithay::delegate_compositor!(State);
smithay::delegate_cursor_shape!(State);
smithay::delegate_data_control!(State);
smithay::delegate_data_device!(State);
smithay::delegate_ext_data_control!(State);
smithay::delegate_output!(State);
smithay::delegate_pointer_constraints!(State);
smithay::delegate_relative_pointer!(State);
smithay::delegate_seat!(State);
smithay::delegate_shm!(State);
smithay::delegate_xdg_decoration!(State);
smithay::delegate_xdg_shell!(State);
