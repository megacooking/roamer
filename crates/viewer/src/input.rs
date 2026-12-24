//! The mouse, the keyboard, and the pointer that the host draws.

use std::{
    fs::File,
    os::{fd::OwnedFd, unix::fs::FileExt},
    time::{Duration, Instant},
};

use roamer_protocol::stream::ToHost;
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, WEnum, delegate_noop,
    globals::{BindError, GlobalList},
    protocol::{
        wl_keyboard::{self, WlKeyboard},
        wl_pointer::{self, WlPointer},
        wl_seat::{self, WlSeat},
        wl_surface::WlSurface,
    },
};
use wayland_protocols::wp::{
    cursor_shape::v1::client::{
        wp_cursor_shape_device_v1::{Shape, WpCursorShapeDeviceV1},
        wp_cursor_shape_manager_v1::WpCursorShapeManagerV1,
    },
    pointer_constraints::zv1::client::{
        zwp_locked_pointer_v1::ZwpLockedPointerV1,
        zwp_pointer_constraints_v1::{Lifetime, ZwpPointerConstraintsV1},
    },
    relative_pointer::zv1::client::{
        zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1,
        zwp_relative_pointer_v1::{self, ZwpRelativePointerV1},
    },
};

use crate::{desktop::App, window::Buffer};

/// A popup that comes this soon after a click or a key belongs to it.
const CAUSE: Duration = Duration::from_millis(1500);
/// One step of a wheel for the host.
const STEP: i32 = 120;
/// So far a touchpad moves for one step of a wheel.
const TOUCHPAD_STEP: f64 = 15.0;
/// Since this version the desktop says itself how many steps it is.
const HAS_STEPS: u32 = 8;
const LARGEST_KEYMAP: u32 = 16 << 20;

pub struct Input {
    seat: WlSeat,
    constraints: Option<ZwpPointerConstraintsV1>,
    relative: Option<ZwpRelativePointerManagerV1>,
    shapes: Option<WpCursorShapeManagerV1>,
    pointer: Option<WlPointer>,
    keyboard: Option<WlKeyboard>,
    pub keymap: Option<String>,
    /// The window that has the pointer, and where in it if the host does not know yet.
    over: Option<u32>,
    at: Option<(f64, f64)>,
    cursor: Cursor,
    cursor_surface: Option<WlSurface>,
    cursor_serial: u32,
    /// The last click or key.
    cause: Option<(u32, Instant)>,
    /// The last click.
    pressed: Option<u32>,
    wheel: [Wheel; 2],
    /// The window that has the keyboard, which is never a popup.
    pub focus: Option<u32>,
    told_focus: Option<u32>,
    held: Vec<u32>,
    locks: Option<(bool, bool, u32)>,
    /// The window whose game wants the pointer.
    pub locked: Option<u32>,
    /// It has it.
    lock: Option<(ZwpLockedPointerV1, ZwpRelativePointerV1)>,
}

#[derive(Default)]
enum Cursor {
    /// The arrow of the desktop.
    #[default]
    Default,
    Hidden,
    Drawn(Buffer, i32, i32),
}

/// Down or right, since the last frame.
#[derive(Clone, Copy, Default)]
struct Wheel {
    steps: i32,
    /// Of a touchpad, with what was too little for the last time.
    way: f64,
}

impl Wheel {
    fn take(&mut self) -> i32 {
        let steps = std::mem::take(&mut self.steps);
        if steps != 0 {
            // It says the same twice.
            self.way = 0.0;
            return steps;
        }
        let steps = (self.way * f64::from(STEP) / TOUCHPAD_STEP).trunc();
        self.way -= steps * TOUCHPAD_STEP / f64::from(STEP);
        #[expect(clippy::cast_possible_truncation, reason = "it is a whole number")]
        let steps = steps as i32;
        steps
    }
}

impl Input {
    pub fn new(globals: &GlobalList, handle: &QueueHandle<App>) -> Result<Self, BindError> {
        Ok(Self {
            seat: globals.bind(handle, 5..=8, ())?,
            constraints: globals.bind(handle, 1..=1, ()).ok(),
            relative: globals.bind(handle, 1..=1, ()).ok(),
            shapes: globals.bind(handle, 1..=1, ()).ok(),
            pointer: None,
            keyboard: None,
            keymap: None,
            over: None,
            at: None,
            cursor: Cursor::Default,
            cursor_surface: None,
            cursor_serial: 0,
            cause: None,
            pressed: None,
            wheel: [Wheel::default(); 2],
            focus: None,
            told_focus: None,
            held: Vec::new(),
            locks: None,
            locked: None,
            lock: None,
        })
    }

    pub fn seat(&self) -> &WlSeat {
        &self.seat
    }

    /// The number of the last click or key. The desktop wants to know why.
    pub fn serial(&self) -> Option<u32> {
        self.cause.map(|(serial, _)| serial)
    }

    /// The same, if it was just now.
    pub fn cause(&self) -> Option<u32> {
        let recent = self.cause.filter(|(_, at)| at.elapsed() < CAUSE);
        recent.map(|(serial, _)| serial)
    }

    /// The click with a button that is still held.
    pub fn pressed(&self) -> Option<u32> {
        self.pressed
    }

    pub fn unlock(&mut self) {
        if let Some((lock, relative)) = self.lock.take() {
            lock.destroy();
            relative.destroy();
        }
    }

    pub fn window_is_gone(&mut self, id: u32) {
        if self.locked == Some(id) {
            self.unlock();
        }
        self.over.take_if(|over| *over == id);
        self.focus.take_if(|focus| *focus == id);
    }
}

impl App {
    pub fn take_cursor(&mut self, message: &[u8]) {
        self.input.cursor = self.cursor(message).unwrap_or_default();
        self.set_cursor();
    }

    fn cursor(&self, message: &[u8]) -> Option<Cursor> {
        let (header, pixels) = message.split_first_chunk::<8>()?;
        let number = |at: usize| i32::from(u16::from_le_bytes([header[at], header[at + 1]]));
        let size = (number(0), number(2));
        if size.0 == 0 || size.1 == 0 {
            return Some(Cursor::Hidden);
        }
        let mut buffer = Buffer::new(&self.shm, &self.handle, size).ok()?;
        buffer.fill_upwards(pixels);
        Some(Cursor::Drawn(buffer, number(4), number(6)))
    }

    fn set_cursor(&mut self) {
        let input = &mut self.input;
        let Some(pointer) = &input.pointer else {
            return;
        };
        let serial = input.cursor_serial;
        match &input.cursor {
            Cursor::Hidden => pointer.set_cursor(serial, None, 0, 0),
            Cursor::Drawn(buffer, x, y) => {
                let make = || self.compositor.create_surface(&self.handle, 0);
                let surface = input.cursor_surface.get_or_insert_with(make);
                pointer.set_cursor(serial, Some(surface), *x, *y);
                surface.attach(Some(&buffer.buffer), 0, 0);
                surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
                surface.commit();
            }
            Cursor::Default => {
                // Without this, the pointer stays as it is.
                if let Some(shapes) = &input.shapes {
                    let device = shapes.get_pointer(pointer, &self.handle, ());
                    device.set_shape(serial, Shape::Default);
                    device.destroy();
                }
            }
        }
    }

    /// Gives the pointer to the game that wants it, once it is over that.
    pub fn lock(&mut self) {
        let input = &mut self.input;
        let locked = input.locked.filter(|locked| input.over == Some(*locked));
        let window = locked.and_then(|locked| self.windows.get(&locked));
        let local = window.and_then(|window| window.local.as_ref());
        if let (None, Some(constraints), Some(relative), Some(pointer), Some(local)) = (
            &input.lock,
            &input.constraints,
            &input.relative,
            &input.pointer,
            local,
        ) {
            let (surface, handle) = (&local.surface, &self.handle);
            let lifetime = Lifetime::Persistent;
            let lock = constraints.lock_pointer(surface, pointer, None, lifetime, handle, ());
            let relative = relative.get_relative_pointer(pointer, handle, ());
            input.lock = Some((lock, relative));
        }
    }

    /// Only the last of several places in a row counts, so this comes late.
    fn tell_place(&mut self) {
        if let (Some(over), Some((x, y))) = (self.input.over, self.input.at.take()) {
            self.replies.tell(&ToHost::Point(over, x, y));
        }
    }

    /// The window that a popup belongs to has the keyboard, not the popup.
    fn toplevel_of(&self, mut id: u32) -> u32 {
        while let Some(window) = self.windows.get(&id)
            && let Some(known) = window.known.as_ref().filter(|known| known.popup)
            && let Some(owner) = known.owner
        {
            id = owner;
        }
        id
    }

    pub fn tell_focus(&mut self) {
        let focus = self.input.focus;
        if focus == self.input.told_focus {
            return;
        }
        if let Some(id) = focus
            && let Some(window) = self.windows.get(&id)
            && window.known.as_ref().is_some_and(|known| known.minimized)
        {
            self.replies.tell(&ToHost::Minimized(id, false));
        }
        self.replies.tell(&ToHost::Focus(focus));
        self.input.told_focus = focus;
    }
}

impl Dispatch<WlSeat, ()> for App {
    fn event(
        app: &mut Self,
        seat: &WlSeat,
        event: wl_seat::Event,
        (): &(),
        _: &Connection,
        handle: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(has),
        } = event
        {
            // They may go away and come back, and then need asking again.
            let input = &mut app.input;
            if !has.contains(wl_seat::Capability::Pointer) {
                if let Some(pointer) = input.pointer.take() {
                    pointer.release();
                }
            } else if input.pointer.is_none() {
                input.pointer = Some(seat.get_pointer(handle, ()));
            }
            if !has.contains(wl_seat::Capability::Keyboard) {
                if let Some(keyboard) = input.keyboard.take() {
                    keyboard.release();
                }
            } else if input.keyboard.is_none() {
                input.keyboard = Some(seat.get_keyboard(handle, ()));
            }
        }
    }
}

impl Dispatch<WlPointer, ()> for App {
    fn event(
        app: &mut Self,
        pointer: &WlPointer,
        event: wl_pointer::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use wl_pointer::{Axis, ButtonState, Event};
        let wheel = |axis| match axis {
            WEnum::Value(Axis::VerticalScroll) => Some(0),
            WEnum::Value(Axis::HorizontalScroll) => Some(1),
            _ => None,
        };
        match event {
            Event::Enter {
                serial,
                surface,
                surface_x,
                surface_y,
            } => {
                app.input.over = surface.data::<u32>().copied();
                app.input.at = Some((surface_x, surface_y));
                app.input.cursor_serial = serial;
                app.set_cursor();
                app.lock();
            }
            Event::Leave { .. } => {
                app.input.over = None;
                // Whoever has taken the pointer gets the end of the click.
                app.input.pressed = None;
            }
            Event::Motion {
                surface_x,
                surface_y,
                ..
            } => app.input.at = Some((surface_x, surface_y)),
            Event::Button {
                serial,
                button,
                state,
                ..
            } => {
                let pressed = state == WEnum::Value(ButtonState::Pressed);
                app.tell_place();
                app.input.pressed = pressed.then_some(serial);
                if pressed {
                    app.input.cause = Some((serial, Instant::now()));
                    let under = app.input.over.map(|over| app.toplevel_of(over));
                    app.input.focus = under.or(app.input.focus);
                    app.tell_focus();
                }
                app.replies.tell(&ToHost::Button(button, pressed));
                app.take_clipboard();
            }
            Event::AxisValue120 { axis, value120 } => {
                if let Some(at) = wheel(axis) {
                    app.input.wheel[at].steps += value120;
                }
            }
            Event::AxisDiscrete { axis, discrete } if pointer.version() < HAS_STEPS => {
                if let Some(at) = wheel(axis) {
                    app.input.wheel[at].steps += discrete * STEP;
                }
            }
            Event::Axis { axis, value, .. } => {
                if let Some(at) = wheel(axis) {
                    app.input.wheel[at].way += value;
                }
            }
            Event::Frame => {
                app.tell_place();
                let [down, right] = app.input.wheel.each_mut().map(Wheel::take);
                if (down, right) != (0, 0) {
                    app.replies.tell(&ToHost::Wheel { down, right });
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpRelativePointerV1, ()> for App {
    fn event(
        app: &mut Self,
        _: &ZwpRelativePointerV1,
        event: zwp_relative_pointer_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_relative_pointer_v1::Event::RelativeMotion {
            dx_unaccel,
            dy_unaccel,
            ..
        } = event
        {
            app.replies.tell(&ToHost::Push(dx_unaccel, dy_unaccel));
        }
    }
}

fn read_keymap(file: OwnedFd, size: u32) -> Option<String> {
    let size = usize::try_from(size.min(LARGEST_KEYMAP)).ok()?;
    let mut text = vec![0; size];
    File::from(file).read_exact_at(&mut text, 0).ok()?;
    let end = text.iter().position(|byte| *byte == 0).unwrap_or(size);
    text.truncate(end);
    String::from_utf8(text).ok()
}

impl Dispatch<WlKeyboard, ()> for App {
    fn event(
        app: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use wl_keyboard::{Event, KeyState, KeymapFormat};
        /// Where every keymap has them.
        const CAPS_LOCK: u32 = 1 << 1;
        const NUM_LOCK: u32 = 1 << 4;
        match event {
            Event::Keymap {
                format: WEnum::Value(KeymapFormat::XkbV1),
                fd,
                size,
            } => app.input.keymap = read_keymap(fd, size),
            Event::Enter { surface, .. } => {
                let window = surface.data::<u32>().map(|id| app.toplevel_of(*id));
                app.input.focus = window;
            }
            Event::Leave { .. } => {
                for key in std::mem::take(&mut app.input.held) {
                    app.replies.tell(&ToHost::Key(key, false));
                }
                app.input.focus = None;
            }
            Event::Key {
                serial, key, state, ..
            } => {
                let pressed = state == WEnum::Value(KeyState::Pressed);
                app.input.held.retain(|held| *held != key);
                if pressed {
                    app.input.cause = Some((serial, Instant::now()));
                    app.input.held.push(key);
                }
                app.tell_focus();
                app.replies.tell(&ToHost::Key(key, pressed));
                app.take_clipboard();
            }
            Event::Modifiers {
                mods_locked, group, ..
            } => {
                let is_on = |lock| mods_locked & lock != 0;
                let locks = (is_on(CAPS_LOCK), is_on(NUM_LOCK), group);
                if app.input.locks.replace(locks) != Some(locks) {
                    let (caps, num, layout) = locks;
                    app.replies.tell(&ToHost::Locks { caps, num, layout });
                }
            }
            _ => {}
        }
    }
}

delegate_noop!(App: ZwpPointerConstraintsV1);
delegate_noop!(App: ignore ZwpLockedPointerV1);
delegate_noop!(App: ZwpRelativePointerManagerV1);
delegate_noop!(App: WpCursorShapeManagerV1);
delegate_noop!(App: WpCursorShapeDeviceV1);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_touchpad_loses_nothing() {
        let mut wheel = Wheel::default();
        let mut steps = 0;
        for _ in 0..100 {
            wheel.way += 0.1;
            steps += wheel.take();
        }
        // 10 of 15.
        assert!((79..=80).contains(&steps), "{steps}");
        wheel.way = -30.0;
        assert_eq!(wheel.take(), -2 * STEP);
    }

    #[test]
    fn a_wheel_counts_once() {
        let mut wheel = Wheel {
            steps: 120,
            way: 15.0,
        };
        assert_eq!(wheel.take(), 120);
        assert_eq!(wheel.take(), 0);
    }

    #[test]
    fn a_keymap_ends_with_its_zero() {
        let file = rustix::fs::memfd_create("keymap", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
        rustix::io::write(&file, b"xkb_keymap {}\0\0").unwrap();
        assert_eq!(read_keymap(file, 15).unwrap(), "xkb_keymap {}");
    }
}
