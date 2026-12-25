//! Apps that speak X11, which includes most games.

use std::{os::fd::OwnedFd, process::Stdio};

use smithay::{
    reexports::{
        calloop::{LoopHandle, RegistrationToken},
        wayland_server::{DisplayHandle, protocol::wl_surface::WlSurface},
    },
    utils::{Logical, Point, Rectangle, Size},
    wayland::{
        selection::SelectionTarget,
        xwayland_shell::{XWaylandShellHandler, XWaylandShellState},
    },
    xwayland::{
        X11Surface, X11Wm, XWayland, XWaylandEvent, XwmHandler,
        xwm::{Reorder, ResizeEdge, WmWindowProperty, X11Window, XwmId},
    },
};
use tracing::warn;

use crate::{icons, shown::Mode, state::State, window::Kind};

/// Starts Xwayland, and calls `ready` with the number of its display once apps
/// can use it, or with nothing if there will be none.
pub fn start(
    handle: &LoopHandle<'static, State>,
    display: &DisplayHandle,
    ready: impl FnOnce(Option<u32>) + 'static,
) -> Option<RegistrationToken> {
    let no_environment: [(&str, &str); 0] = [];
    let started = XWayland::spawn(
        display,
        None,
        no_environment,
        false,
        Stdio::null(),
        Stdio::null(),
        |_| {},
    );
    let (xwayland, client) = match started {
        Ok(started) => started,
        Err(error) => {
            warn!(%error, "could not start Xwayland, so there are no X11 apps");
            ready(None);
            return None;
        }
    };
    let mut ready = Some(ready);
    let mut tell = move |number| {
        if let Some(ready) = ready.take() {
            ready(number);
        }
    };
    let wm_handle = handle.clone();
    let inserted = handle.insert_source(xwayland, move |event, (), state| match event {
        XWaylandEvent::Ready {
            x11_socket,
            display_number,
        } => match X11Wm::start_wm(wm_handle.clone(), x11_socket, client.clone()) {
            Ok(mut xwm) => {
                state.give_x11_a_pointer(&mut xwm);
                state.xwm = Some(xwm);
                state.clipboard_for_x11();
                icons::connect(&state.icons, display_number);
                tell(Some(display_number));
            }
            Err(error) => {
                warn!(%error, "could not manage X11 windows");
                tell(None);
            }
        },
        XWaylandEvent::Error => {
            warn!("Xwayland did not start, so there are no X11 apps");
            tell(None);
        }
    });
    inserted
        .inspect_err(|error| warn!(%error, "could not wait for Xwayland"))
        .ok()
}

impl State {
    fn give_x11_a_pointer(&self, xwm: &mut X11Wm) {
        let Some(image) = self.cursor.arrow() else {
            return;
        };
        let short = |(x, y): (u32, u32)| Some((u16::try_from(x).ok()?, u16::try_from(y).ok()?));
        let (Some(size), Some(hotspot)) = (short(image.size), short(image.hotspot)) else {
            return;
        };
        if let Err(error) = xwm.set_cursor(&image.bytes, size.into(), hotspot.into()) {
            warn!(%error, "X11 apps have no pointer of their own");
        }
    }

    pub fn find_x11(&self, surface: &X11Surface) -> Option<u32> {
        let is_it = |kind: &Kind| matches!(kind, Kind::X11(other) if other == surface);
        let window = self.windows.iter().find(|window| is_it(&window.kind));
        window.map(|window| window.id)
    }

    fn find_x11_id(&self, id: X11Window) -> Option<u32> {
        let is_it = |kind: &Kind| matches!(kind, Kind::X11(other) if other.window_id() == id);
        let window = self.windows.iter().find(|window| is_it(&window.kind));
        window.map(|window| window.id)
    }

    fn add_x11(&mut self, surface: X11Surface) -> u32 {
        let owner = surface
            .is_transient_for()
            .and_then(|owner| self.find_x11_id(owner));
        let title = title(&surface);
        let position = surface.geometry().loc;
        let id = self.add(Kind::X11(surface));
        if let Some(window) = self.window_mut(id) {
            window.owner = owner;
            window.title = title;
            window.position = position;
        }
        id
    }

    fn set_x11_mode(&mut self, surface: &X11Surface, mode: Mode) {
        if let Some(id) = self.find_x11(surface) {
            self.set_mode(id, mode);
        }
    }
}

/// Old apps can have a title that nobody can read.
fn title(surface: &X11Surface) -> String {
    let title = surface.title();
    if title.is_empty() {
        surface.class()
    } else {
        title
    }
}

impl XWaylandShellHandler for State {
    fn xwayland_shell_state(&mut self) -> &mut XWaylandShellState {
        &mut self.xwayland_shell
    }

    fn surface_associated(&mut self, _: XwmId, surface: WlSurface, _: X11Surface) {
        self.committed(&surface);
    }
}

impl XwmHandler for State {
    fn xwm_state(&mut self, _: XwmId) -> &mut X11Wm {
        self.xwm.as_mut().expect("it is what calls this")
    }

    fn new_window(&mut self, _: XwmId, _: X11Surface) {}

    fn new_override_redirect_window(&mut self, _: XwmId, _: X11Surface) {}

    fn map_window_request(&mut self, _: XwmId, surface: X11Surface) {
        if let Err(error) = surface.set_mapped(true) {
            warn!(%error, "could not show an X11 window");
            return;
        }
        let id = self.add_x11(surface.clone());
        if surface.is_fullscreen() {
            self.set_mode(id, Mode::Fullscreen);
        } else if surface.is_maximized() {
            self.set_mode(id, Mode::Maximized);
        }
    }

    fn mapped_override_redirect_window(&mut self, _: XwmId, surface: X11Surface) {
        self.add_x11(surface);
    }

    fn unmapped_window(&mut self, _: XwmId, surface: X11Surface) {
        if let Some(id) = self.find_x11(&surface) {
            self.remove(id);
        }
        if !surface.is_override_redirect() {
            let _ = surface.set_mapped(false);
        }
    }

    fn destroyed_window(&mut self, _: XwmId, surface: X11Surface) {
        if let Some(id) = self.find_x11(&surface) {
            self.remove(id);
        }
    }

    fn configure_request(
        &mut self,
        _: XwmId,
        surface: X11Surface,
        x: Option<i32>,
        y: Option<i32>,
        width: Option<u32>,
        height: Option<u32>,
        _: Option<Reorder>,
    ) {
        let old = surface.geometry();
        let window = self.find_x11(&surface).and_then(|id| self.window_mut(id));
        let mut area = old;
        // The mode of a window decides about its size, and not the app.
        if window
            .as_ref()
            .is_none_or(|window| window.mode == Mode::Normal)
        {
            let length = |length: u32| i32::try_from(length).unwrap_or(i32::MAX);
            area.size = Size::from((
                width.map_or(old.size.w, length),
                height.map_or(old.size.h, length),
            ));
            if let Some(window) = window {
                area.loc = Point::from((x.unwrap_or(old.loc.x), y.unwrap_or(old.loc.y)));
                let position = area.loc - Point::from((0, window.bar_height()));
                window.position = Point::from((position.x, position.y.max(0)));
                area.loc.y += window.position.y - position.y;
            }
        }
        // The app waits for an answer even if nothing changes.
        if let Err(error) = surface.configure(area) {
            warn!(%error, "could not place an X11 window");
        }
    }

    fn configure_notify(
        &mut self,
        _: XwmId,
        surface: X11Surface,
        area: Rectangle<i32, Logical>,
        _: Option<X11Window>,
    ) {
        let window = self.find_x11(&surface).and_then(|id| self.window_mut(id));
        if let Some(window) = window
            && surface.is_override_redirect()
        {
            window.position = area.loc;
        }
    }

    fn property_notify(&mut self, _: XwmId, surface: X11Surface, property: WmWindowProperty) {
        let Some(id) = self.find_x11(&surface) else {
            return;
        };
        let owner = surface
            .is_transient_for()
            .and_then(|owner| self.find_x11_id(owner));
        let Some(window) = self.window_mut(id) else {
            return;
        };
        match property {
            WmWindowProperty::Title => window.title = title(&surface),
            WmWindowProperty::Class => window.icon.is_old = true,
            WmWindowProperty::TransientFor => {
                window.owner = owner.filter(|owner| *owner != id);
            }
            _ => {}
        }
        // The title bar depends on more than the title.
        window.changed = true;
    }

    fn maximize_request(&mut self, _: XwmId, surface: X11Surface) {
        self.set_x11_mode(&surface, Mode::Maximized);
    }

    fn unmaximize_request(&mut self, _: XwmId, surface: X11Surface) {
        self.set_x11_mode(&surface, Mode::Normal);
    }

    fn fullscreen_request(&mut self, _: XwmId, surface: X11Surface) {
        self.set_x11_mode(&surface, Mode::Fullscreen);
    }

    fn unfullscreen_request(&mut self, _: XwmId, surface: X11Surface) {
        self.set_x11_mode(&surface, Mode::Normal);
    }

    fn minimize_request(&mut self, _: XwmId, surface: X11Surface) {
        if let Some(id) = self.find_x11(&surface) {
            self.set_minimized(id, true);
        }
    }

    fn unminimize_request(&mut self, _: XwmId, surface: X11Surface) {
        if let Some(id) = self.find_x11(&surface) {
            self.set_minimized(id, false);
        }
    }

    fn resize_request(&mut self, _: XwmId, surface: X11Surface, _: u32, edge: ResizeEdge) {
        use ironrdp_rail::MoveSizeType;
        let edge = match edge {
            ResizeEdge::Top => MoveSizeType::Top,
            ResizeEdge::Bottom => MoveSizeType::Bottom,
            ResizeEdge::Left => MoveSizeType::Left,
            ResizeEdge::Right => MoveSizeType::Right,
            ResizeEdge::TopLeft => MoveSizeType::TopLeft,
            ResizeEdge::TopRight => MoveSizeType::TopRight,
            ResizeEdge::BottomLeft => MoveSizeType::BottomLeft,
            ResizeEdge::BottomRight => MoveSizeType::BottomRight,
        };
        if let Some(id) = self.find_x11(&surface) {
            self.start_resize(id, edge);
        }
    }

    fn move_request(&mut self, _: XwmId, surface: X11Surface, _: u32) {
        if let Some(id) = self.find_x11(&surface) {
            self.start_move(id);
        }
    }

    fn allow_selection_access(&mut self, _: XwmId, _: SelectionTarget) -> bool {
        true
    }

    fn send_selection(&mut self, _: XwmId, target: SelectionTarget, name: String, fd: OwnedFd) {
        self.provide(target, name, fd);
    }

    fn new_selection(&mut self, _: XwmId, target: SelectionTarget, types: Vec<String>) {
        self.x11_copied(target, types);
    }

    fn cleared_selection(&mut self, _: XwmId, target: SelectionTarget) {
        self.x11_forgot(target);
    }

    fn disconnected(&mut self, _: XwmId) {
        warn!("Xwayland has ended, and all X11 apps with it");
        self.xwm = None;
        self.x11_forgot(SelectionTarget::Clipboard);
        self.x11_forgot(SelectionTarget::Primary);
        let is_x11 = |kind: &Kind| matches!(kind, Kind::X11(_));
        let windows = self.windows.iter().filter(|window| is_x11(&window.kind));
        for id in windows.map(|window| window.id).collect::<Vec<_>>() {
            self.remove(id);
        }
    }
}
