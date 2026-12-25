//! Windows and popups of Wayland apps.

use ironrdp_rail::MoveSizeType;
use smithay::{
    reexports::{
        wayland_protocols::xdg::{
            decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecorationMode,
            shell::server::xdg_toplevel,
        },
        wayland_server::protocol::{wl_output::WlOutput, wl_seat::WlSeat},
    },
    utils::{Logical, Point, Serial},
    wayland::{
        compositor::with_states,
        shell::xdg::{
            PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
            XdgToplevelSurfaceData, decoration::XdgDecorationHandler,
        },
    },
};

use crate::{focus::Focus, shown::Mode, state::State, window::Kind};

impl XdgShellHandler for State {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        self.add(Kind::Toplevel(surface));
    }

    fn new_popup(&mut self, surface: PopupSurface, positioner: PositionerState) {
        let position = self.unconstrain(&surface, positioner);
        let owner = surface
            .get_parent_surface()
            .and_then(|parent| self.window_of(&parent));
        let id = self.add(Kind::Popup(surface));
        if let Some(window) = self.window_mut(id) {
            window.owner = owner;
            window.position = position.unwrap_or_default();
        }
    }

    fn grab(&mut self, surface: PopupSurface, _: WlSeat, _: Serial) {
        self.focus(Some(Focus::Wayland(surface.wl_surface().clone())));
        self.grabs.push(surface);
    }

    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        let position = self.unconstrain(&surface, positioner);
        surface.send_repositioned(token);
        let id = self.window_of(surface.wl_surface());
        if let (Some(position), Some(window)) = (position, id.and_then(|id| self.window_mut(id))) {
            window.position = position;
        }
    }

    fn move_request(&mut self, surface: ToplevelSurface, _: WlSeat, _: Serial) {
        if let Some(id) = self.window_of(surface.wl_surface()) {
            self.start_move(id);
        }
    }

    fn resize_request(
        &mut self,
        surface: ToplevelSurface,
        _: WlSeat,
        _: Serial,
        edges: xdg_toplevel::ResizeEdge,
    ) {
        use xdg_toplevel::ResizeEdge;
        let edge = match edges {
            ResizeEdge::Top => MoveSizeType::Top,
            ResizeEdge::Bottom => MoveSizeType::Bottom,
            ResizeEdge::Left => MoveSizeType::Left,
            ResizeEdge::TopLeft => MoveSizeType::TopLeft,
            ResizeEdge::BottomLeft => MoveSizeType::BottomLeft,
            ResizeEdge::Right => MoveSizeType::Right,
            ResizeEdge::TopRight => MoveSizeType::TopRight,
            ResizeEdge::BottomRight => MoveSizeType::BottomRight,
            _ => return,
        };
        if let Some(id) = self.window_of(surface.wl_surface()) {
            self.start_resize(id, edge);
        }
    }

    fn maximize_request(&mut self, surface: ToplevelSurface) {
        self.request_mode(&surface, Mode::Maximized);
    }

    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        self.request_mode(&surface, Mode::Normal);
    }

    fn fullscreen_request(&mut self, surface: ToplevelSurface, _: Option<WlOutput>) {
        self.request_mode(&surface, Mode::Fullscreen);
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        self.request_mode(&surface, Mode::Normal);
    }

    fn minimize_request(&mut self, surface: ToplevelSurface) {
        if let Some(id) = self.window_of(surface.wl_surface()) {
            self.set_minimized(id, true);
        }
    }

    fn title_changed(&mut self, surface: ToplevelSurface) {
        let title = with_states(surface.wl_surface(), |states| {
            let data = states.data_map.get::<XdgToplevelSurfaceData>()?;
            data.lock().ok()?.title.clone()
        });
        let id = self.window_of(surface.wl_surface());
        if let Some(window) = id.and_then(|id| self.window_mut(id)) {
            window.title = title.unwrap_or_default();
            window.changed = true;
        }
    }

    fn app_id_changed(&mut self, surface: ToplevelSurface) {
        let id = self.window_of(surface.wl_surface());
        if let Some(window) = id.and_then(|id| self.window_mut(id)) {
            window.icon.is_old = true;
        }
    }

    fn parent_changed(&mut self, surface: ToplevelSurface) {
        let owner = surface.parent().and_then(|parent| self.window_of(&parent));
        let id = self.window_of(surface.wl_surface());
        if let Some(window) = id.and_then(|id| self.window_mut(id)) {
            window.owner = owner.filter(|owner| *owner != window.id);
            window.changed = true;
        }
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        self.remove_surface(surface.wl_surface());
    }

    fn popup_destroyed(&mut self, surface: PopupSurface) {
        self.remove_surface(surface.wl_surface());
    }
}

impl State {
    /// Keeps a popup on the desktop.
    fn unconstrain(
        &self,
        popup: &PopupSurface,
        positioner: PositionerState,
    ) -> Option<Point<i32, Logical>> {
        let owner = self.window_of(&popup.get_parent_surface()?)?;
        let owner = self.window(owner)?;
        let area = self.area(owner);
        let mut target = if self.places_windows() {
            self.room(area)
        } else {
            self.work_area
        };
        target.loc -= area.loc + Point::from((0, owner.bar_height()));
        let geometry = positioner.get_unconstrained_geometry(target);
        popup.with_pending_state(|pending| {
            pending.geometry = geometry;
            pending.positioner = positioner;
        });
        Some(geometry.loc)
    }
    /// The protocol wants an answer even if nothing changes.
    fn request_mode(&mut self, surface: &ToplevelSurface, mode: Mode) {
        if let Some(id) = self.window_of(surface.wl_surface()) {
            self.set_mode(id, mode);
        }
        if surface.is_initial_configure_sent() {
            surface.send_configure();
        }
    }
}

/// Apps that can do without get the same title bar as X11 apps.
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

smithay::delegate_xdg_shell!(State);
smithay::delegate_xdg_decoration!(State);
