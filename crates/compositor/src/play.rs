//! Games that take the pointer.
//!
//! They hide it and want to know how far the mouse moves, without an end at the
//! edge of the screen. The client can do that only while it shows a desktop. So
//! a window that holds the pointer for a while gets the client's whole screen,
//! and all windows come back when it lets go.
//!
//! xfreerdp3 then reports the mouse itself. FreeRDP's SDL client reports how its
//! pointer moves, which ends at the edge. So its pointer, which nobody sees, is
//! put back into the middle.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ironrdp_pdu::{
    pointer::PointerPositionAttribute,
    window::{DesktopOrder, WindowingOrder},
};
use ironrdp_server::DisplayUpdate;
use smithay::{
    input::pointer::{PointerHandle, RelativeMotionEvent},
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Logical, Point, Size},
    wayland::{
        pointer_constraints::{
            PointerConstraint, PointerConstraintsHandler, with_pointer_constraint,
        },
        seat::WaylandFocus,
        xwayland_keyboard_grab::XWaylandKeyboardGrabHandler,
    },
};
use tracing::info;

use crate::{
    focus::Focus,
    link::Link,
    present::ToPresenter,
    shown,
    state::{self, State},
};

/// Some apps hold the pointer only while a button is down, or for a moment.
const PATIENCE: Duration = Duration::from_millis(400);
/// A game lets go for its menu. If that is short, switching is not worth it.
const REST: Duration = Duration::from_millis(1000);
/// SDL may miss that this is a game while it is busy, so it is told this many
/// times, with this much time in between.
const TELLINGS: u32 = 8;
const TELL_AGAIN: Duration = Duration::from_millis(100);

/// Which window has the pointer or the screen for itself.
#[derive(Default)]
pub struct Play {
    /// The window that has the client's screen.
    pub window: Option<u32>,
    /// The window that should have it, and since when it is so.
    wanted: Option<(Option<u32>, Instant)>,
    /// How far the client's pointer is from the middle of the screen, once it
    /// has been put there.
    strayed: Option<Point<f64, Logical>>,
    /// How often it has been put there, and when it is due again even if it does
    /// not stray.
    told: (u32, Option<Instant>),
}

#[derive(Debug, PartialEq)]
enum Next {
    Stay,
    /// Not yet. Look again then.
    Look(Instant),
    Give(Option<u32>),
}

impl Play {
    fn next(&mut self, holder: Option<u32>, is_shown: bool, pressed: bool, now: Instant) -> Next {
        if holder == self.window {
            self.wanted = None;
            return Next::Stay;
        }
        let since = match self.wanted {
            Some((wanted, since)) if wanted == holder => since,
            _ => now,
        };
        self.wanted = Some((holder, since));
        let wait = match self.window {
            Some(_) if !is_shown => Duration::ZERO,
            Some(_) => REST,
            None if pressed => return Next::Look(now + PATIENCE),
            None => PATIENCE,
        };
        if since + wait > now {
            return Next::Look(since + wait);
        }
        self.wanted = None;
        Next::Give(holder)
    }

    /// The client says where its pointer is, not how far it has moved. So it has
    /// not hidden it yet, and was not ready when we put it into the middle.
    pub fn lose_pointer(&mut self) {
        self.strayed = None;
        self.told = (0, None);
    }

    /// Returns whether the client's pointer comes too close to the edge.
    ///
    /// Half of the way is left for what the mouse does in the meantime.
    fn strays(&mut self, delta: Point<f64, Logical>, desktop: Size<f64, Logical>) -> bool {
        let Some(strayed) = &mut self.strayed else {
            return true;
        };
        *strayed += delta;
        strayed.x.abs() > desktop.w / 4.0 || strayed.y.abs() > desktop.h / 4.0
    }

    /// The client's pointer is put into the middle.
    fn center(&mut self, now: Instant) {
        self.strayed = Some(Point::default());
        let (times, _) = self.told;
        let again = (times + 1 < TELLINGS).then(|| now + TELL_AGAIN);
        self.told = (times + 1, again);
    }
}

/// What an app does with the pointer.
#[derive(Clone, Copy, PartialEq)]
pub enum Hold {
    Locked,
    Confined,
}

impl State {
    pub fn hold(&self) -> Option<(WlSurface, Hold)> {
        let surface = self.pointer.current_focus()?;
        let hold = with_pointer_constraint(&surface, &self.pointer, |constraint| {
            let constraint = constraint.filter(|constraint| constraint.is_active())?;
            Some(match &*constraint {
                PointerConstraint::Locked(_) => Hold::Locked,
                PointerConstraint::Confined(_) => Hold::Confined,
            })
        })?;
        Some((surface, hold))
    }

    /// The app that has the pointer now gets what it has asked for.
    pub fn allow_hold(&self) {
        if let Some(surface) = self.pointer.current_focus() {
            with_pointer_constraint(&surface, &self.pointer, |constraint| {
                if let Some(constraint) = constraint.filter(|constraint| !constraint.is_active()) {
                    constraint.activate();
                }
            });
        }
    }

    pub fn end_hold(&self) {
        if let Some(surface) = self.pointer.current_focus() {
            with_pointer_constraint(&surface, &self.pointer, |constraint| {
                if let Some(constraint) = constraint.filter(|constraint| constraint.is_active()) {
                    constraint.deactivate();
                }
            });
        }
    }

    pub fn relative_motion(&mut self, delta: Point<f64, Logical>) {
        if delta == Point::default() {
            return;
        }
        let time = SystemTime::now().duration_since(UNIX_EPOCH);
        let utime = time.map_or(0, |time| time.as_micros());
        let event = RelativeMotionEvent {
            delta,
            delta_unaccel: delta,
            utime: u64::try_from(utime).unwrap_or(0),
        };
        let pointer = self.pointer.clone();
        let under = self.surface_under(pointer.current_location());
        pointer.relative_motion(self, under, &event);
    }

    /// The client has reported how far its pointer has moved.
    pub fn keep_from_edge(&mut self, delta: Point<f64, Logical>) {
        let desktop = self.desktop().size.to_f64();
        let now = Instant::now();
        if self.play.window.is_none() {
            return;
        }
        let is_due = self.play.told.1.is_some_and(|at| at <= now);
        if self.play.strays(delta, desktop) || is_due {
            self.play.center(now);
            self.center_pointer();
        }
    }

    fn center_pointer(&self) {
        let middle = self.desktop().size / 2;
        if let Some(link) = self.link.as_ref().filter(|link| !link.is_xfreerdp()) {
            let position = PointerPositionAttribute {
                x: u16::try_from(middle.w).unwrap_or(0),
                y: u16::try_from(middle.h).unwrap_or(0),
            };
            // After two in quick succession SDL knows that this is a game, and
            // reports the mouse itself from then on.
            for _ in 0..2 {
                link.pointer(DisplayUpdate::PointerPosition(position));
            }
        }
    }

    /// Returns when to look again.
    pub fn play(&mut self, now: Instant) -> Option<Instant> {
        // Roamer's own viewer locks the pointer, so there a game needs nothing else.
        let link = self.link.as_ref()?.rdp()?;
        let is_started = link.is_started();
        let held = self.hold().filter(|(_, hold)| *hold == Hold::Locked);
        let holder = held
            .and_then(|(surface, _)| self.window_of(&surface))
            .filter(|_| is_started);
        let is_shown = self.play.window.is_none_or(|id| {
            self.window(id)
                .is_some_and(|window| window.is_shown() && !window.minimized)
        });
        let pressed = !self.buttons.is_empty();
        match self.play.next(holder, is_shown, pressed, now) {
            Next::Stay => None,
            Next::Look(at) => Some(at),
            Next::Give(window) => {
                self.give_screen(window);
                None
            }
        }
    }

    fn give_screen(&mut self, window: Option<u32>) {
        self.play.window = window;
        let Some(Link::Rdp(link)) = self.link.clone() else {
            return;
        };
        info!(?window, "the screen of the client changes hands");
        let mut orders = Vec::new();
        for window in &mut self.windows {
            let _ = self.presenter.send(ToPresenter::Remove(window.id));
            if window.told.is_some() {
                orders.push(shown::deleted(window.id));
            }
            window.forget();
            (window.busy, window.queued) = (false, false);
        }
        link.windows(orders);
        if window.is_some() {
            link.windows(vec![WindowingOrder::Desktop(DesktopOrder::NonMonitored)]);
        } else {
            state::begin(&link);
        }
        // Its next position has nothing to do with the last one.
        self.last_position = None;
        self.cursor.forget();
        self.cursor.send(self.link.as_ref());
        // Only the first motion shows that the client is ready to move it.
        self.play.lose_pointer();
    }

    /// Whether the client can see it, as far as [`Play`] is concerned.
    pub fn has_screen(&self, id: u32, owner: Option<u32>) -> bool {
        let window = self.play.window;
        window.is_none_or(|window| window == id || Some(window) == owner)
    }
}

impl PointerConstraintsHandler for State {
    fn new_constraint(&mut self, surface: &WlSurface, pointer: &PointerHandle<Self>) {
        if pointer.current_focus().as_ref() == Some(surface) {
            self.allow_hold();
        }
    }

    fn cursor_position_hint(
        &mut self,
        surface: &WlSurface,
        pointer: &PointerHandle<Self>,
        location: Point<f64, Logical>,
    ) {
        let under = self.surface_under(pointer.current_location());
        if let Some((_, origin)) = under.filter(|(under, _)| under == surface)
            && self.hold().is_some()
        {
            pointer.set_location(origin + location);
        }
    }
}

impl XWaylandKeyboardGrabHandler for State {
    fn keyboard_focus_for_xsurface(&self, surface: &WlSurface) -> Option<Focus> {
        let mut windows = self.windows.iter();
        windows.find_map(|window| {
            let focus = window.focus()?;
            (focus.wl_surface().as_deref() == Some(surface)).then_some(focus)
        })
    }
}

smithay::delegate_pointer_constraints!(State);
smithay::delegate_relative_pointer!(State);
smithay::delegate_xwayland_keyboard_grab!(State);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_long_hold_gets_the_screen() {
        let mut play = Play::default();
        let start = Instant::now();
        let due = start + PATIENCE;
        assert_eq!(play.next(Some(1), true, false, start), Next::Look(due));
        assert_eq!(play.next(None, true, false, start), Next::Stay);
        let later = start + PATIENCE;
        let due = later + PATIENCE;
        assert_eq!(play.next(Some(1), true, false, later), Next::Look(due));
        assert_eq!(play.next(Some(1), true, false, due), Next::Give(Some(1)));
    }

    #[test]
    fn a_pressed_button_delays_it() {
        let mut play = Play::default();
        let start = Instant::now();
        let later = start + 10 * PATIENCE;
        play.next(Some(1), true, true, start);
        let next = play.next(Some(1), true, true, later);
        assert_eq!(next, Next::Look(later + PATIENCE));
        assert_eq!(play.next(Some(1), true, false, later), Next::Give(Some(1)));
    }

    #[test]
    fn windows_come_back_after_a_rest_or_with_the_end_of_the_game() {
        let start = Instant::now();
        let playing = || Play {
            window: Some(1),
            ..Play::default()
        };
        let mut play = playing();
        assert_eq!(
            play.next(None, true, false, start),
            Next::Look(start + REST)
        );
        assert_eq!(play.next(Some(1), true, false, start), Next::Stay);
        let due = start + REST;
        assert_eq!(play.next(None, true, false, due), Next::Look(due + REST));
        assert_eq!(play.next(None, true, false, due + REST), Next::Give(None));
        assert_eq!(playing().next(None, false, false, start), Next::Give(None));
    }

    #[test]
    fn a_pointer_strays_in_any_direction() {
        let desktop = Size::from((1000.0, 600.0));
        assert!(Play::default().strays((0.0, 1.0).into(), desktop));
        let centered = || Play {
            strayed: Some(Point::default()),
            ..Play::default()
        };
        for (step, steps) in [((-50.0, 0.0), 6), ((0.0, 50.0), 4), ((50.0, -1.0), 6)] {
            let mut play = centered();
            let strays = |_: &i32| play.strays(step.into(), desktop);
            assert_eq!((1..).find(strays), Some(steps));
        }
        let mut play = centered();
        let mut back_and_forth = [50.0, -50.0].into_iter().cycle().take(100);
        assert!(!back_and_forth.any(|x| play.strays((x, 0.0).into(), desktop)));
    }

    #[test]
    fn a_busy_client_is_told_again_a_few_times() {
        let mut play = Play::default();
        let now = Instant::now();
        for _ in 1..TELLINGS {
            play.center(now);
            assert_eq!(play.told.1, Some(now + TELL_AGAIN));
        }
        play.center(now);
        assert_eq!(play.told.1, None);
        // It says that it still shows its pointer, so all begins again.
        play.lose_pointer();
        assert!(play.strays(Point::default(), Size::from((1000.0, 600.0))));
        play.center(now);
        assert_eq!(play.told.1, Some(now + TELL_AGAIN));
    }
}
