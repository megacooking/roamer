//! What the user does with the keyboard and the mouse.

use std::time::{Duration, Instant};

use ironrdp_rail::MoveSizeType;
use ironrdp_server::{KeyboardEvent, MouseButton, MouseEvent};
use smithay::{
    backend::input::{Axis, AxisSource, ButtonState, KeyState},
    input::{
        keyboard::{FilterResult, Keycode, Keysym, ModifiersState},
        pointer::{AxisFrame, ButtonEvent, CursorIcon, CursorImageStatus, MotionEvent},
    },
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Logical, Point, SERIAL_COUNTER},
};

use crate::{keys, play::Hold, shown::Mode, snap::Arrow, state::State, title::Part};

/// The buttons have numbers from `linux/input-event-codes.h`.
pub const BUTTON_LEFT: u32 = 0x110;
/// The most time between two clicks that belong together.
const DOUBLE_CLICK: Duration = Duration::from_millis(400);
/// One step of a mouse wheel, in RDP and in Wayland.
const WHEEL_STEP: i32 = 120;
/// How far one step scrolls, in pixels.
const WHEEL_PIXELS: f64 = 15.0;

impl State {
    pub fn keyboard_event(&mut self, event: &KeyboardEvent) {
        if let KeyboardEvent::Synchronize(flags) = event {
            use ironrdp_pdu::input::fast_path::SynchronizeFlags;
            let keyboard = self.keyboard.clone();
            keyboard.set_modifier_state(ModifiersState {
                caps_lock: flags.contains(SynchronizeFlags::CAPS_LOCK),
                num_lock: flags.contains(SynchronizeFlags::NUM_LOCK),
                ..ModifiersState::default()
            });
            return;
        }
        if let Some((key, pressed)) = keys::key(event) {
            // The client repeats a key that is held. Apps do that by themselves.
            if pressed != self.keyboard.pressed_keys().contains(&key) {
                self.key(key, pressed);
            }
        }
    }

    pub fn key(&mut self, key: Keycode, pressed: bool) {
        let state = if pressed {
            KeyState::Pressed
        } else {
            KeyState::Released
        };
        let keyboard = self.keyboard.clone();
        let serial = SERIAL_COUNTER.next_serial();
        let time = self.time();
        let arrow = keyboard.input(self, key, state, serial, time, |state, modifiers, key| {
            let is_ours = pressed && is_snapping(modifiers);
            let arrow = arrow(key.modified_sym()).filter(|_| is_ours);
            match arrow.filter(|_| state.can_snap()) {
                Some(arrow) => FilterResult::Intercept(arrow),
                None => FilterResult::Forward,
            }
        });
        if let Some(arrow) = arrow {
            self.snap_with(arrow);
        }
    }

    /// Nobody is there to let go of anything.
    pub fn release_all(&mut self) {
        for key in self.keyboard.pressed_keys() {
            self.key(key, false);
        }
        for button in self.buttons.clone() {
            self.button(button, false);
        }
    }

    pub fn surface_under(
        &self,
        position: Point<f64, Logical>,
    ) -> Option<(WlSurface, Point<f64, Logical>)> {
        let window = self.window_under(position)?;
        let window = self.window(window)?;
        if self.part_under(position).is_some() {
            return None;
        }
        let origin = self.area(window).loc.to_f64();
        let (surface, start) = window.surface_at(position - origin)?;
        Some((surface, start + origin))
    }

    pub fn window_under(&self, position: Point<f64, Logical>) -> Option<u32> {
        // On the client the windows may lie elsewhere, and it says which one it is.
        if self.pointed.is_some_and(|id| self.window(id).is_some()) {
            return self.pointed;
        }
        let under = |window: &&crate::window::Window| {
            !window.minimized && self.area(window).to_f64().contains(position)
        };
        self.windows.iter().rfind(under).map(|window| window.id)
    }

    /// The part of one of our frames at a position.
    fn part_under(&self, position: Point<f64, Logical>) -> Option<Part> {
        let window = self.window(self.window_under(position)?)?;
        window.part_at(position - self.area(window).loc.to_f64())
    }

    /// The client tells where its pointer is.
    fn point(&mut self, x: u16, y: u16) {
        // While a window moves under the pointer, the client for Windows can be wrong by the
        // way that the window went, so that this is negative or beyond the desktop.
        let signed = |value: u16| f64::from(value.cast_signed());
        let desktop = self.desktop().to_f64();
        let location = Point::from((signed(x), signed(y))).constrain(desktop);
        let before = self.last_position.replace(location);
        self.play.lose_pointer();
        self.move_pointer(location, location - before.unwrap_or(location));
    }

    /// The client tells how far the mouse has moved.
    pub fn push(&mut self, x: i32, y: i32) {
        let delta = Point::from((f64::from(x), f64::from(y)));
        let desktop = self.desktop().to_f64();
        let location = (self.pointer.current_location() + delta).constrain(desktop);
        self.keep_from_edge(delta);
        self.move_pointer(location, delta);
    }

    pub fn move_pointer(&mut self, location: Point<f64, Logical>, delta: Point<f64, Logical>) {
        self.relative_motion(delta);
        let hold = self.hold();
        let stays = hold.is_some_and(|(surface, hold)| {
            hold == Hold::Locked
                || self
                    .surface_under(location)
                    .is_none_or(|under| under.0 != surface)
        });
        if stays {
            return self.pointer.clone().frame(self);
        }
        let pointer = self.pointer.clone();
        let under = if self.continue_move(location.to_i32_round()) {
            None
        } else {
            self.surface_under(location)
        };
        let event = MotionEvent {
            location,
            serial: SERIAL_COUNTER.next_serial(),
            time: self.time(),
        };
        self.hover(location, under.is_some());
        pointer.motion(self, under, &event);
        pointer.frame(self);
        self.allow_hold();
    }

    /// Shows what a click on one of our frames would do.
    fn hover(&mut self, location: Point<f64, Logical>, on_app: bool) {
        let part = self.part_under(location);
        let window = self.window_under(location);
        for other in &mut self.windows {
            let hover = part.filter(|_| Some(other.id) == window);
            other.set_hover(hover);
        }
        // Over an app, the app chooses.
        if !on_app && self.moving.is_none() {
            let icon = match part {
                Some(Part::Edge(edge)) => edge_icon(edge),
                _ => CursorIcon::Default,
            };
            let status = CursorImageStatus::Named(icon);
            self.cursor.set(status, self.link.as_ref());
        }
    }

    /// A click on one of our frames.
    fn frame_button(&mut self, pressed: bool) {
        let location = self.pointer.current_location();
        let part = self.part_under(location);
        let (Some(part), Some(id)) = (part, self.window_under(location)) else {
            self.pressed = None;
            return;
        };
        let now = Instant::now();
        let before = self.pressed.take();
        let same = before.filter(|(before, _)| *before == (id, part));
        if !pressed {
            let Some((_, time)) = same else { return };
            let is_maximized = self
                .window(id)
                .is_some_and(|window| window.mode == Mode::Maximized);
            match part {
                Part::Minimize => self.set_minimized(id, true),
                Part::Maximize if is_maximized => self.set_mode(id, Mode::Normal),
                Part::Maximize => self.set_mode(id, Mode::Maximized),
                Part::Close => self.close(id),
                // The next click may be the second of two.
                Part::Title => self.pressed = Some(((id, part), time)),
                Part::Edge(_) => {}
            }
            return;
        }
        match part {
            Part::Edge(edge) => self.start_resize(id, edge),
            Part::Title => {
                let is_double = same.is_some_and(|(_, time)| now - time < DOUBLE_CLICK);
                let window = self.window(id);
                if is_double && let Some(window) = window {
                    match window.mode {
                        Mode::Maximized => self.set_mode(id, Mode::Normal),
                        _ if window.is_resizable() => self.set_mode(id, Mode::Maximized),
                        _ => {}
                    }
                    return;
                }
                self.start_move(id);
            }
            _ => {}
        }
        self.pressed = Some(((id, part), now));
    }

    pub fn button(&mut self, button: u32, pressed: bool) {
        let pointer = self.pointer.clone();
        // We may have let go of it already.
        if !pressed && !self.buttons.contains(&button) {
            return;
        }
        if pressed {
            self.finish_move(pointer.current_location().to_i32_round());
            let surface = pointer.current_focus();
            self.close_popups_outside(surface.as_ref());
            if let Some(id) = self.window_under(pointer.current_location()) {
                self.activate(id);
            }
        }
        self.buttons.retain(|other| *other != button);
        if pressed {
            self.buttons.push(button);
        }
        let event = ButtonEvent {
            serial: SERIAL_COUNTER.next_serial(),
            time: self.time(),
            button,
            state: if pressed {
                ButtonState::Pressed
            } else {
                ButtonState::Released
            },
        };
        pointer.button(self, &event);
        pointer.frame(self);
        if button == BUTTON_LEFT {
            if !pressed {
                self.finish_drag();
            }
            self.frame_button(pressed);
        }
    }

    fn mouse_button(&mut self, button: MouseButton, pressed: bool) {
        let button = match button {
            MouseButton::Left => BUTTON_LEFT,
            MouseButton::Right => 0x111,
            MouseButton::Middle => 0x112,
            MouseButton::X1 => 0x113,
            MouseButton::X2 => 0x114,
            _ => return,
        };
        self.button(button, pressed);
    }

    pub fn scroll(&mut self, axis: Axis, steps: i32) {
        let pointer = self.pointer.clone();
        let pixels = f64::from(steps) / f64::from(WHEEL_STEP) * WHEEL_PIXELS;
        let frame = AxisFrame::new(self.time())
            .source(AxisSource::Wheel)
            .v120(axis, steps)
            .value(axis, pixels);
        pointer.axis(self, frame);
        pointer.frame(self);
    }

    pub fn mouse_event(&mut self, event: &MouseEvent) {
        match *event {
            MouseEvent::Move { x, y } => self.point(x, y),
            MouseEvent::RelMove { x, y } => self.push(x, y),
            MouseEvent::Button {
                x,
                y,
                button,
                pressed,
            } => {
                self.point(x, y);
                self.mouse_button(button, pressed);
            }
            MouseEvent::ButtonRel {
                x,
                y,
                button,
                pressed,
            } => {
                self.push(x, y);
                self.mouse_button(button, pressed);
            }
            // In RDP up is positive, in Wayland down is.
            MouseEvent::VerticalScroll { value } => {
                self.scroll(Axis::Vertical, -i32::from(value));
            }
            MouseEvent::HorizontalScroll { value } => {
                self.scroll(Axis::Horizontal, i32::from(value));
            }
            _ => {}
        }
    }
}

/// Only the Windows key is held.
fn is_snapping(modifiers: &ModifiersState) -> bool {
    modifiers.logo && !modifiers.ctrl && !modifiers.alt && !modifiers.shift
}

fn arrow(key: Keysym) -> Option<Arrow> {
    Some(match key {
        Keysym::Left => Arrow::Left,
        Keysym::Right => Arrow::Right,
        Keysym::Up => Arrow::Up,
        Keysym::Down => Arrow::Down,
        _ => return None,
    })
}

fn edge_icon(edge: MoveSizeType) -> CursorIcon {
    match edge {
        MoveSizeType::Left | MoveSizeType::Right => CursorIcon::EwResize,
        MoveSizeType::Top | MoveSizeType::Bottom => CursorIcon::NsResize,
        MoveSizeType::TopLeft | MoveSizeType::BottomRight => CursorIcon::NwseResize,
        MoveSizeType::TopRight | MoveSizeType::BottomLeft => CursorIcon::NeswResize,
        _ => CursorIcon::Default,
    }
}
