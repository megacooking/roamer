//! What the user does with the keyboard and the mouse.

use ironrdp_server::{KeyboardEvent, MouseButton, MouseEvent};
use smithay::{
    backend::input::{Axis, AxisSource, ButtonState, KeyState},
    input::{
        keyboard::{FilterResult, Keycode, ModifiersState},
        pointer::{AxisFrame, ButtonEvent, MotionEvent},
    },
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Logical, Point, SERIAL_COUNTER},
};

use crate::{keys, shown::Mode, state::State};

/// The buttons have numbers from `linux/input-event-codes.h`.
const BUTTON_LEFT: u32 = 0x110;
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

    fn key(&mut self, key: Keycode, pressed: bool) {
        let state = if pressed {
            KeyState::Pressed
        } else {
            KeyState::Released
        };
        let keyboard = self.keyboard.clone();
        let serial = SERIAL_COUNTER.next_serial();
        let time = self.time();
        keyboard.input::<(), _>(self, key, state, serial, time, |_, _, _| {
            FilterResult::Forward
        });
    }

    /// Nobody is there to let go of anything.
    pub fn release_all(&mut self) {
        for key in self.keyboard.pressed_keys() {
            self.key(key, false);
        }
        for button in std::mem::take(&mut self.buttons) {
            self.button(button, false);
        }
    }

    fn surface_under(
        &self,
        position: Point<f64, Logical>,
    ) -> Option<(WlSurface, Point<f64, Logical>)> {
        let window = self.window_under(position)?;
        let window = self.window(window)?;
        let origin = self.area(window).loc.to_f64();
        let (surface, start) = window.surface_at(position - origin)?;
        Some((surface, start + origin))
    }

    pub fn window_under(&self, position: Point<f64, Logical>) -> Option<u32> {
        let under = |window: &&crate::window::Window| {
            window.mode != Mode::Minimized && self.area(window).to_f64().contains(position)
        };
        self.windows.iter().rfind(under).map(|window| window.id)
    }

    fn move_pointer(&mut self, x: u16, y: u16) {
        let location = Point::from((f64::from(x), f64::from(y)));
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
        pointer.motion(self, under, &event);
        pointer.frame(self);
    }

    fn button(&mut self, button: u32, pressed: bool) {
        let pointer = self.pointer.clone();
        if pressed {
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
        if button == BUTTON_LEFT && !pressed {
            self.finish_drag();
        }
    }

    fn scroll(&mut self, axis: Axis, steps: i32) {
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
            MouseEvent::Move { x, y } => self.move_pointer(x, y),
            MouseEvent::Button {
                x,
                y,
                button,
                pressed,
            } => {
                self.move_pointer(x, y);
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
