//! The desktop: its windows, and what the user does with them.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use smithay::{
    backend::{
        input::{ButtonState, KeyState},
        renderer::utils::with_renderer_surface_state,
    },
    desktop::{
        PopupManager, WindowSurfaceType,
        utils::{send_frames_surface_tree, under_from_surface_tree},
    },
    input::{
        Seat, SeatState,
        keyboard::{FilterResult, KeyboardHandle, XkbConfig},
        pointer::{ButtonEvent, MotionEvent, PointerHandle, RelativeMotionEvent},
    },
    output::{Mode as OutputMode, Output, PhysicalProperties, Scale, Subpixel},
    reexports::{
        wayland_protocols::xdg::{
            shell::server::xdg_toplevel::ResizeEdge,
            toplevel_icon::v1::server::xdg_toplevel_icon_manager_v1::XdgToplevelIconManagerV1,
        },
        wayland_server::{
            DisplayHandle,
            backend::GlobalId,
            protocol::{wl_shm::Format, wl_surface::WlSurface},
        },
    },
    utils::{Logical, Point, Rectangle, SERIAL_COUNTER, Size, Transform},
    wayland::{
        compositor::{CompositorState, TraversalAction, get_parent, with_surface_tree_upward},
        cursor_shape::CursorShapeManagerState,
        output::OutputManagerState,
        pointer_constraints::{
            PointerConstraint, PointerConstraintsState, with_pointer_constraint,
        },
        relative_pointer::RelativePointerManagerState,
        selection::{data_device::DataDeviceState, ext_data_control, wlr_data_control},
        shell::xdg::{XdgShellState, decoration::XdgDecorationState},
        shm::{ShmState, with_buffer_contents},
    },
};

use crate::window::{BAR, GRIP, Mode, Window, geometry};

const LEFT_BUTTON: u32 = 0x110;
/// So far the pointer goes before a window leaves the edges of the screen.
const DRAG_START: i32 = 8;
/// The buttons of a title bar: their middle from the right end, and half of their width.
const BUTTONS: [i32; 3] = [20, 48, 76];
const BUTTON: i32 = 12;
const BAR_COLOR: [u8; 4] = [0x60, 0x50, 0x40, 0xFF];
const BUTTON_COLOR: [u8; 4] = [0xC0, 0xB0, 0xA0, 0xFF];
/// The cells in which dev/smooth/game.py writes the number of each picture, in its upper
/// left corner: their size, and how many bits there are. A white and a black one come first.
const CELL: usize = 16;
const BITS: usize = 24;

enum Drag {
    Move {
        window: WlSurface,
        /// Where the pointer is in the contents, and where it was at the start.
        inside: Point<i32, Logical>,
        start: Point<i32, Logical>,
    },
    Resize {
        window: WlSurface,
        edge: ResizeEdge,
        start: Point<i32, Logical>,
        contents: Rectangle<i32, Logical>,
    },
}

pub struct State {
    pub display: DisplayHandle,
    started: Instant,
    pub compositor: CompositorState,
    pub xdg_shell: XdgShellState,
    pub shm: ShmState,
    pub seats: SeatState<Self>,
    pub seat: Seat<Self>,
    pub keyboard: KeyboardHandle<Self>,
    pub pointer: PointerHandle<Self>,
    pub data_device: DataDeviceState,
    pub data_control: ext_data_control::DataControlState,
    pub old_data_control: wlr_data_control::DataControlState,
    _globals: (
        OutputManagerState,
        CursorShapeManagerState,
        XdgDecorationState,
        PointerConstraintsState,
        RelativePointerManagerState,
        GlobalId,
    ),
    output: Output,
    /// The last one is in front of the others.
    pub windows: Vec<Window>,
    pub popups: PopupManager,
    drag: Option<Drag>,
    /// When the screen has shown something new, and the number of the picture in the
    /// window in front, while somebody wants to know.
    seen: Option<Vec<(u64, Option<u32>)>>,
}

impl State {
    pub fn new(display: DisplayHandle, size: Size<i32, Logical>) -> anyhow::Result<Self> {
        let mut seats = SeatState::new();
        let mut seat = seats.new_wl_seat(&display, "seat0");
        let keyboard = seat.add_keyboard(XkbConfig::default(), 400, 30)?;
        let pointer = seat.add_pointer();
        let about = PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "Roamer".to_owned(),
            model: "Test".to_owned(),
        };
        let output = Output::new("TEST-1".to_owned(), about);
        output.create_global::<Self>(&display);
        let mode = OutputMode {
            size: size.to_physical(1),
            refresh: 60_000,
        };
        let scale = Some(Scale::Integer(1));
        output.change_current_state(Some(mode), Some(Transform::Normal), scale, None);
        output.set_preferred(mode);
        Ok(Self {
            started: Instant::now(),
            compositor: CompositorState::new_v6::<Self>(&display),
            xdg_shell: XdgShellState::new::<Self>(&display),
            shm: ShmState::new::<Self>(&display, []),
            seats,
            seat,
            keyboard,
            pointer,
            data_device: DataDeviceState::new::<Self>(&display),
            data_control: ext_data_control::DataControlState::new::<Self, _>(
                &display,
                None,
                |_| true,
            ),
            old_data_control: wlr_data_control::DataControlState::new::<Self, _>(
                &display,
                None,
                |_| true,
            ),
            _globals: (
                OutputManagerState::new_with_xdg_output::<Self>(&display),
                CursorShapeManagerState::new::<Self>(&display),
                XdgDecorationState::new::<Self>(&display),
                PointerConstraintsState::new::<Self>(&display),
                RelativePointerManagerState::new::<Self>(&display),
                display.create_global::<Self, XdgToplevelIconManagerV1, ()>(1, ()),
            ),
            display,
            output,
            windows: Vec::new(),
            popups: PopupManager::default(),
            drag: None,
            seen: None,
        })
    }

    fn time(&self) -> u32 {
        self.started.elapsed().as_millis() as u32
    }

    pub fn screen(&self) -> Rectangle<i32, Logical> {
        let mode = self.output.current_mode().expect("it was set at the start");
        Rectangle::from_size(mode.size.to_logical(1))
    }

    // ---- Windows ----

    /// The window that a surface belongs to, also through popups.
    pub fn window_of(&self, surface: &WlSurface) -> Option<usize> {
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        self.windows
            .iter()
            .position(|window| *window.surface() == root)
    }

    /// Where a surface that has popups is on the screen.
    pub fn place_of(&self, surface: &WlSurface) -> Option<Point<i32, Logical>> {
        self.shown()
            .into_iter()
            .find(|(shown, _)| shown == surface)
            .map(|(_, place)| place)
    }

    /// The windows and their popups from the back to the front, and where the part of them
    /// that counts begins.
    fn shown(&self) -> Vec<(WlSurface, Point<i32, Logical>)> {
        let mut all = Vec::new();
        for window in self.windows.iter().filter(|window| window.is_shown()) {
            all.push((window.surface().clone(), window.place));
            // The first one is the last that has opened.
            let popups: Vec<_> = PopupManager::popups_for_surface(window.surface()).collect();
            for (popup, place) in popups.into_iter().rev() {
                all.push((popup.wl_surface().clone(), window.place + place));
            }
        }
        all
    }

    /// An app has drawn something.
    pub fn committed(&mut self, surface: &WlSurface) {
        if let Some(popup) = self.popups.find_popup(surface) {
            if let smithay::desktop::PopupKind::Xdg(popup) = popup
                && !popup.is_initial_configure_sent()
            {
                let _ = popup.send_configure();
            }
            return;
        }
        let Some(at) = self.window_of(surface) else {
            return;
        };
        let screen = self.screen();
        let window = &self.windows[at];
        if !window.toplevel.is_initial_configure_sent() {
            window.toplevel.send_configure();
            return;
        }
        let has_buffer = with_renderer_surface_state(surface, |state| state.buffer().is_some());
        if has_buffer != Some(true) {
            return;
        }
        if !window.mapped {
            let parent = window
                .toplevel
                .parent()
                .and_then(|parent| self.window_of(&parent));
            let around = parent.map_or(screen, |parent| self.windows[parent].contents());
            let window = &mut self.windows[at];
            if window.mode == Mode::Free {
                let size = window.frame().size;
                let middle = (around.size.to_point() - size.to_point()).downscale(2);
                window.place = around.loc + middle + Point::from((0, window.bar()));
                window.place.y = window.place.y.max(window.bar());
            }
            window.mapped = true;
            self.output.enter(surface);
            self.activate(at);
            return;
        }
        let window = &mut self.windows[at];
        let size = window.contents().size;
        if let Some(right) = window.anchor.0 {
            window.place.x = right - size.w;
        }
        if let Some(bottom) = window.anchor.1 {
            window.place.y = bottom - size.h;
        }
    }

    fn activate(&mut self, at: usize) {
        let window = self.windows.remove(at);
        let surface = window.surface().clone();
        self.windows.push(window);
        for window in &self.windows {
            window.set_active(*window.surface() == surface);
        }
        let keyboard = self.keyboard.clone();
        keyboard.set_focus(self, Some(surface), SERIAL_COUNTER.next_serial());
    }

    pub fn activate_top(&mut self) {
        match self.windows.iter().rposition(Window::is_shown) {
            Some(top) => self.activate(top),
            None => self
                .keyboard
                .clone()
                .set_focus(self, None, SERIAL_COUNTER.next_serial()),
        }
    }

    pub fn minimize(&mut self, at: usize) {
        self.windows[at].minimized = true;
        self.windows[at].set_active(false);
        self.activate_top();
    }

    pub fn set_mode(&mut self, at: usize, mode: Mode) {
        let screen = self.screen();
        let window = &mut self.windows[at];
        if window.mode == mode {
            return;
        }
        if window.mode == Mode::Free && window.mapped {
            window.free = Some(window.contents());
        }
        window.mode = mode;
        let half = screen.size.w / 2;
        let mut area = match mode {
            Mode::Free => {
                if let Some(free) = window.free {
                    window.place = free.loc;
                }
                return window.configure(window.free.map(|free| free.size), false);
            }
            Mode::LeftHalf => Rectangle::new((0, 0).into(), (half, screen.size.h).into()),
            Mode::RightHalf => Rectangle::new(
                (half, 0).into(),
                (screen.size.w - half, screen.size.h).into(),
            ),
            Mode::Maximized | Mode::Fullscreen => screen,
        };
        area.loc.y += window.bar();
        area.size.h -= window.bar();
        window.place = area.loc;
        window.configure(Some(area.size), false);
    }

    // ---- The user ----

    /// The surface at a place, and where it begins.
    fn under(&self, at: Point<f64, Logical>) -> Option<(WlSurface, Point<f64, Logical>)> {
        for (surface, place) in self.shown().into_iter().rev() {
            let origin = place - geometry(&surface).loc;
            let found = under_from_surface_tree(&surface, at, origin, WindowSurfaceType::ALL);
            if let Some((surface, origin)) = found {
                return Some((surface, origin.to_f64()));
            }
            let window = self.window_of(&surface).map(|at| &self.windows[at]);
            if window.is_some_and(|window| window.frame().to_f64().contains(at)) {
                return None;
            }
        }
        None
    }

    fn point(&mut self, location: Point<f64, Logical>) {
        let screen = self.screen().to_f64();
        let location = location.constrain(Rectangle::new(
            screen.loc,
            screen.size - Size::from((1.0, 1.0)),
        ));
        let pointer = self.pointer.clone();
        let delta = location - pointer.current_location();
        let is_dragging = self.continue_drag(location.to_i32_round());
        let under = if is_dragging {
            None
        } else {
            self.under(location)
        };
        self.tell_relative(delta);
        let event = MotionEvent {
            location,
            serial: SERIAL_COUNTER.next_serial(),
            time: self.time(),
        };
        pointer.motion(self, under.clone(), &event);
        if pointer.current_location() != location {
            // The grab of a menu that is gone ends with this instead of moving it.
            pointer.motion(self, under, &event);
        }
        pointer.frame(self);
        self.allow_lock();
    }

    fn tell_relative(&mut self, delta: Point<f64, Logical>) {
        let pointer = self.pointer.clone();
        let under = self.under(pointer.current_location());
        let event = RelativeMotionEvent {
            delta,
            delta_unaccel: delta,
            utime: self.started.elapsed().as_micros() as u64,
        };
        pointer.relative_motion(self, under, &event);
    }

    /// The mouse has moved by so much.
    fn push(&mut self, delta: Point<f64, Logical>) {
        let pointer = self.pointer.clone();
        let is_locked = pointer.current_focus().is_some_and(|surface| {
            with_pointer_constraint(&surface, &pointer, |constraint| {
                constraint.is_some_and(|it| {
                    it.is_active() && matches!(&*it, PointerConstraint::Locked(_))
                })
            })
        });
        if is_locked {
            self.tell_relative(delta);
            return pointer.frame(self);
        }
        self.point(pointer.current_location() + delta);
    }

    /// Gives the pointer to an app that wants to have it for itself.
    pub fn allow_lock(&mut self) {
        let pointer = self.pointer.clone();
        if let Some(surface) = pointer.current_focus() {
            with_pointer_constraint(&surface, &pointer, |constraint| {
                if let Some(constraint) = constraint.filter(|it| !it.is_active()) {
                    constraint.activate();
                }
            });
        }
    }

    fn button(&mut self, button: u32, pressed: bool) {
        let pointer = self.pointer.clone();
        let location = pointer.current_location();
        if !pressed && button == LEFT_BUTTON && self.drag.is_some() {
            self.finish_drag(location.to_i32_round());
        }
        // Not while a menu is open.
        if pressed && !pointer.is_grabbed() {
            self.press(location.to_i32_round());
        }
        let state = if pressed {
            ButtonState::Pressed
        } else {
            ButtonState::Released
        };
        let event = ButtonEvent {
            serial: SERIAL_COUNTER.next_serial(),
            time: self.time(),
            button,
            state,
        };
        pointer.button(self, &event);
        pointer.frame(self);
        if !pressed {
            // What is under the pointer may have changed with it.
            self.point(location);
        }
    }

    /// Does what a click on a window or its frame does.
    fn press(&mut self, at: Point<i32, Logical>) {
        let grown = |window: &Window| {
            let mut frame = window.frame();
            if window.bar() > 0 && window.mode == Mode::Free {
                frame.loc -= Point::from((GRIP, GRIP));
                frame.size += Size::from((2 * GRIP, 2 * GRIP));
            }
            frame
        };
        let hit = |window: &Window| window.is_shown() && grown(window).contains(at);
        let Some(index) = self.windows.iter().rposition(hit) else {
            return;
        };
        self.activate(index);
        let index = self.windows.len() - 1;
        let window = &self.windows[index];
        let (frame, contents) = (window.frame(), window.contents());
        if contents.contains(at) {
            return;
        }
        if !frame.contains(at) {
            let left = at.x < frame.loc.x;
            let right = at.x >= frame.loc.x + frame.size.w;
            let top = at.y < frame.loc.y;
            let bottom = at.y >= frame.loc.y + frame.size.h;
            return self.start_resize(index, edge(left, right, top, bottom));
        }
        let from_right = frame.loc.x + frame.size.w - at.x;
        match BUTTONS.map(|middle| (from_right - middle).abs() <= BUTTON) {
            [true, ..] => window.toplevel.send_close(),
            [_, true, _] if window.mode == Mode::Maximized => self.set_mode(index, Mode::Free),
            [_, true, _] => self.set_mode(index, Mode::Maximized),
            [.., true] => self.minimize(index),
            _ => self.start_move(index),
        }
    }

    pub fn start_move(&mut self, at: usize) {
        let window = &self.windows[at];
        let start = self.pointer.current_location().to_i32_round();
        self.drag = Some(Drag::Move {
            window: window.surface().clone(),
            inside: start - window.place,
            start,
        });
        self.take_pointer();
    }

    pub fn start_resize(&mut self, at: usize, edge: ResizeEdge) {
        let window = &self.windows[at];
        self.drag = Some(Drag::Resize {
            window: window.surface().clone(),
            edge,
            start: self.pointer.current_location().to_i32_round(),
            contents: window.contents(),
        });
        self.take_pointer();
    }

    /// The app hears nothing more of the pointer.
    fn take_pointer(&mut self) {
        let (serial, time) = (SERIAL_COUNTER.next_serial(), self.time());
        let pointer = self.pointer.clone();
        pointer.unset_grab(self, serial, time);
        let location = pointer.current_location();
        pointer.motion(
            self,
            None,
            &MotionEvent {
                location,
                serial,
                time,
            },
        );
        pointer.frame(self);
    }

    fn continue_drag(&mut self, pointer: Point<i32, Logical>) -> bool {
        match &mut self.drag {
            None => return false,
            Some(Drag::Move {
                window,
                inside,
                start,
            }) => {
                let window = self.windows.iter_mut().find(|it| it.surface() == window);
                let Some(window) = window else { return false };
                let way = pointer - *start;
                if window.mode != Mode::Free {
                    if way.x.abs().max(way.y.abs()) < DRAG_START {
                        return true;
                    }
                    let width = window.contents().size.w.max(1);
                    let free = window.free.map(|free| free.size);
                    inside.x = inside.x * free.map_or(width, |free| free.w) / width;
                    window.mode = Mode::Free;
                    window.configure(free, false);
                }
                window.place = pointer - *inside;
            }
            Some(Drag::Resize {
                window,
                edge,
                start,
                contents,
            }) => {
                let window = self.windows.iter_mut().find(|it| it.surface() == window);
                let Some(window) = window else { return false };
                let (left, right, top, bottom) = sides(*edge);
                let way = pointer - *start;
                let grown = |before: i32, way: i32, start: bool, end: bool| match (start, end) {
                    (true, _) => before - way,
                    (_, true) => before + way,
                    _ => before,
                };
                let (min, max) = window.limits();
                let within = |length: i32, min: i32, max: i32| {
                    length
                        .min(if max > 0 { max } else { i32::MAX })
                        .max(min)
                        .max(1)
                };
                let width = grown(contents.size.w, way.x, left, right);
                let height = grown(contents.size.h, way.y, top, bottom);
                let size = (within(width, min.w, max.w), within(height, min.h, max.h));
                window.anchor = (
                    left.then_some(contents.loc.x + contents.size.w),
                    top.then_some(contents.loc.y + contents.size.h),
                );
                window.configure(Some(size.into()), true);
            }
        }
        true
    }

    fn finish_drag(&mut self, pointer: Point<i32, Logical>) {
        self.continue_drag(pointer);
        let screen = self.screen();
        match self.drag.take() {
            Some(Drag::Move { window, start, .. }) => {
                let Some(at) = self.window_of(&window) else {
                    return;
                };
                let way = pointer - start;
                if way.x.abs().max(way.y.abs()) < DRAG_START {
                    return;
                }
                if pointer.y <= 0 {
                    self.set_mode(at, Mode::Maximized);
                } else if pointer.x <= 0 {
                    self.set_mode(at, Mode::LeftHalf);
                } else if pointer.x >= screen.size.w - 1 {
                    self.set_mode(at, Mode::RightHalf);
                }
            }
            Some(Drag::Resize { window, .. }) => {
                if let Some(at) = self.window_of(&window) {
                    let window = &self.windows[at];
                    let size = window.toplevel.with_pending_state(|pending| pending.size);
                    window.configure(size, false);
                }
            }
            None => {}
        }
    }

    fn key(&mut self, code: u32, pressed: bool) {
        let state = if pressed {
            KeyState::Pressed
        } else {
            KeyState::Released
        };
        let (keyboard, serial, time) = (
            self.keyboard.clone(),
            SERIAL_COUNTER.next_serial(),
            self.time(),
        );
        keyboard.input::<(), _>(self, (code + 8).into(), state, serial, time, |_, _, _| {
            FilterResult::Forward
        });
    }

    // ---- What it looks like ----

    /// From one refresh of the screen to the next.
    pub fn frame(&self) -> Duration {
        let mode = self.output.current_mode().expect("it was set at the start");
        Duration::from_secs(1000) / mode.refresh as u32
    }

    /// The screen shows something new so often in a second from now on.
    fn set_refresh(&self, hertz: f64) {
        let mut mode = self.output.current_mode().expect("it was set at the start");
        self.output.delete_mode(mode);
        mode.refresh = (hertz * 1000.0).max(1000.0) as i32;
        self.output
            .change_current_state(Some(mode), None, None, None);
        self.output.set_preferred(mode);
    }

    /// Shows what is there, and lets every app that shows something draw its next picture.
    pub fn draw_again(&mut self) {
        let number = self.windows.last().map(|window| number(window.surface()));
        if let Some(seen) = &mut self.seen {
            let time = SystemTime::now().duration_since(UNIX_EPOCH);
            let time = time.map_or(0, |time| time.as_nanos() as u64);
            seen.push((time, number.flatten()));
        }
        let time = self.started.elapsed();
        for (surface, _) in self.shown() {
            let output = self.output.clone();
            send_frames_surface_tree(
                &surface,
                &self.output,
                time,
                Some(Duration::ZERO),
                |_, _| Some(output.clone()),
            );
        }
    }

    /// The pixels of the screen as BGRX.
    fn picture(&self) -> Vec<u8> {
        let screen = self.screen();
        let mut canvas = Canvas {
            size: screen.size,
            pixels: vec![0; (screen.size.w * screen.size.h * 4) as usize],
        };
        for (surface, place) in self.shown() {
            let window = self
                .windows
                .iter()
                .find(|window| *window.surface() == surface);
            if let Some(window) = window.filter(|window| window.bar() > 0) {
                let frame = window.frame();
                canvas.fill(
                    Rectangle::new(frame.loc, (frame.size.w, BAR).into()),
                    BAR_COLOR,
                );
                for middle in BUTTONS {
                    let start = (frame.loc.x + frame.size.w - middle - 5, frame.loc.y + 10);
                    canvas.fill(Rectangle::new(start.into(), (10, 10).into()), BUTTON_COLOR);
                }
            }
            let origin = place - geometry(&surface).loc;
            with_surface_tree_upward(
                &surface,
                origin,
                |_, _, at| TraversalAction::DoChildren(*at),
                |surface, states, at| canvas.draw_states(surface, states, *at),
                |_, _, _| true,
            );
        }
        canvas.pixels
    }

    // ---- The tests ----

    /// Does what a line says, and returns the answer.
    pub fn command(&mut self, line: &str) -> Vec<u8> {
        let mut words = line.split_whitespace();
        let name = words.next().unwrap_or_default();
        let numbers: Vec<f64> = words.filter_map(|word| word.parse().ok()).collect();
        let mut answer = b"done\n".to_vec();
        match (name, numbers.as_slice()) {
            ("point", &[x, y]) => self.point((x, y).into()),
            ("push", &[x, y]) => self.push((x, y).into()),
            ("button", &[code, down]) => self.button(code as u32, down != 0.0),
            ("key", &[code, down]) => self.key(code as u32, down != 0.0),
            ("refresh", &[hertz]) => self.set_refresh(hertz),
            ("windows", []) => answer = self.windows_as_json(),
            ("icons", []) => answer = self.icons_as_json(),
            ("watch", []) => {
                let seen = self.seen.replace(Vec::new());
                answer = serde_json::json!(seen).to_string().into_bytes();
                answer.push(b'\n');
            }
            ("picture", []) => {
                let size = self.screen().size;
                answer = format!("{} {}\n", size.w, size.h).into_bytes();
                answer.extend(self.picture());
            }
            _ => answer = format!("what is {line:?}?\n").into_bytes(),
        }
        answer
    }

    /// For every window: its title, the name of its icon, and the side and the pixels of
    /// each picture.
    fn icons_as_json(&self) -> Vec<u8> {
        let all = self.windows.iter().map(|window| {
            let icon = &window.icon;
            serde_json::json!([window.names().0, icon.name, icon.pictures])
        });
        format!("{}\n", serde_json::Value::from_iter(all)).into_bytes()
    }

    /// For every window and popup: its title and app, whether it is minimized and active,
    /// its place with the title bar, the size of its picture and the height of the bar.
    fn windows_as_json(&self) -> Vec<u8> {
        let list =
            |area: Rectangle<i32, Logical>| [area.loc.x, area.loc.y, area.size.w, area.size.h];
        let mut all = Vec::new();
        for window in self.windows.iter().filter(|window| window.minimized) {
            let (title, app) = window.names();
            all.push(serde_json::json!([
                title,
                app,
                true,
                false,
                list(window.frame()),
                [0, 0],
                0
            ]));
        }
        let focus = self.keyboard.current_focus();
        for (surface, place) in self.shown() {
            let picture = with_renderer_surface_state(&surface, |state| state.surface_size());
            let picture = picture.flatten().unwrap_or_default();
            let picture = [picture.w, picture.h];
            let active = focus.as_ref() == Some(&surface);
            let window = self
                .windows
                .iter()
                .find(|window| *window.surface() == surface);
            let (names, frame, bar) = match window {
                Some(window) => (window.names(), window.frame(), window.bar()),
                None => {
                    let size = geometry(&surface).size;
                    (Default::default(), Rectangle::new(place, size), 0)
                }
            };
            all.push(serde_json::json!([
                names.0,
                names.1,
                false,
                active,
                list(frame),
                picture,
                bar
            ]));
        }
        format!("{}\n", serde_json::Value::from(all)).into_bytes()
    }
}

/// The number that is written in the picture of a window, if there is one.
fn number(surface: &WlSurface) -> Option<u32> {
    let buffer = with_renderer_surface_state(surface, |state| state.buffer().cloned())??;
    let read = |memory: *const u8, length: usize, about: smithay::wayland::shm::BufferData| {
        let middle = |cell: usize| {
            let (x, y) = (cell * CELL + CELL / 2, CELL / 2);
            let at = about.offset as usize + y * about.stride as usize + x * 4 + 1;
            // SAFETY: it lies in the memory. The app may write there now, and then it is
            // the old or the new one.
            #[expect(unsafe_code)]
            (at < length && x < about.width as usize).then(|| unsafe { *memory.add(at) } > 127)
        };
        if (middle(0)?, middle(1)?) != (true, false) {
            return None;
        }
        (2..2 + BITS).try_fold(0, |number, cell| {
            Some(number << 1 | u32::from(middle(cell)?))
        })
    };
    with_buffer_contents(&buffer, read).ok()?
}

fn sides(edge: ResizeEdge) -> (bool, bool, bool, bool) {
    use ResizeEdge::{Bottom, BottomLeft, BottomRight, Left, Right, Top, TopLeft, TopRight};
    (
        matches!(edge, Left | TopLeft | BottomLeft),
        matches!(edge, Right | TopRight | BottomRight),
        matches!(edge, Top | TopLeft | TopRight),
        matches!(edge, Bottom | BottomLeft | BottomRight),
    )
}

fn edge(left: bool, right: bool, top: bool, bottom: bool) -> ResizeEdge {
    match (left, right, top, bottom) {
        (true, _, true, _) => ResizeEdge::TopLeft,
        (true, _, _, true) => ResizeEdge::BottomLeft,
        (true, ..) => ResizeEdge::Left,
        (_, true, true, _) => ResizeEdge::TopRight,
        (_, true, _, true) => ResizeEdge::BottomRight,
        (_, true, ..) => ResizeEdge::Right,
        (_, _, true, _) => ResizeEdge::Top,
        _ => ResizeEdge::Bottom,
    }
}

struct Canvas {
    size: Size<i32, Logical>,
    pixels: Vec<u8>,
}

impl Canvas {
    /// The part of a row that is on the screen.
    fn row(&mut self, x: i32, y: i32, width: i32) -> Option<(&mut [u8], usize)> {
        if y < 0 || y >= self.size.h {
            return None;
        }
        let (start, end) = (x.clamp(0, self.size.w), (x + width).clamp(0, self.size.w));
        let at = |x: i32| ((y * self.size.w + x) * 4) as usize;
        (start < end).then(|| (&mut self.pixels[at(start)..at(end)], (start - x) as usize))
    }

    fn fill(&mut self, area: Rectangle<i32, Logical>, color: [u8; 4]) {
        for y in area.loc.y..area.loc.y + area.size.h {
            if let Some((row, _)) = self.row(area.loc.x, y, area.size.w) {
                row.as_chunks_mut::<4>().0.fill(color);
            }
        }
    }

    fn draw_states(
        &mut self,
        _: &WlSurface,
        states: &smithay::wayland::compositor::SurfaceData,
        at: Point<i32, Logical>,
    ) {
        use smithay::backend::renderer::utils::RendererSurfaceStateUserData;
        let Some(data) = states.data_map.get::<RendererSurfaceStateUserData>() else {
            return;
        };
        let data = data.lock().expect("nobody panics");
        let (Some(buffer), Some(view)) = (data.buffer(), data.view()) else {
            return;
        };
        let at = at + view.offset;
        let _ = with_buffer_contents(buffer, |memory, length, about| {
            let is_opaque = about.format == Format::Xrgb8888;
            for row in 0..about.height {
                let start = (about.offset + row * about.stride) as usize;
                let end = start + about.width as usize * 4;
                if end > length {
                    return;
                }
                let Some((target, skipped)) = self.row(at.x, at.y + row, about.width) else {
                    continue;
                };
                // SAFETY: the row lies in the memory. The app may write there now, and
                // then the picture is wrong, but nothing else.
                #[expect(unsafe_code)]
                let source = unsafe { std::slice::from_raw_parts(memory.add(start), end - start) };
                let source = source[skipped * 4..].as_chunks::<4>().0;
                for (target, source) in target.as_chunks_mut::<4>().0.iter_mut().zip(source) {
                    let rest = if is_opaque {
                        0
                    } else {
                        255 - u32::from(source[3])
                    };
                    for (target, source) in target.iter_mut().zip(source) {
                        *target =
                            (u32::from(*source) + u32::from(*target) * rest / 255).min(255) as u8;
                    }
                }
            }
        });
    }
}
