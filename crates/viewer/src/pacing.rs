//! Shows one picture for each refresh of the screen.
//!
//! On a wireless network some pictures come late, and then several at once. If all were
//! drawn right away, only the last one before a refresh would be seen, and the next
//! refresh would have none. So a picture waits if the one before has not been on the
//! screen yet. The first late one makes a gap, and the next ones then have time to spare.

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use roamer_protocol::rate;

/// So many pictures can wait with 60 Hz, and for as long with others. With more, the oldest
/// is left out, because all of them would be old.
const MOST: u32 = 2;
/// After pictures for so many seconds that have all waited for longer than this, one is left
/// out. They would be in time without it, too.
const CALM: u32 = 2;
const SPARE: Duration = Duration::from_millis(4);
/// The desktop may say nothing about a window that nobody can see.
const SILENT: Duration = Duration::from_millis(100);
/// No screen is slower than this.
const ALIVE: Duration = Duration::from_millis(40);

pub struct Pacing<T> {
    /// What the screen has, in thousandths of a Hz.
    refresh: u32,
    /// When the screen has last shown something.
    refreshed: Option<Instant>,
    /// When one was drawn that the screen has not shown yet.
    drawn: Option<Instant>,
    waiting: VecDeque<(T, Instant)>,
    /// How many have waited one after the other, and the shortest time.
    calm: u32,
    least: Duration,
}

impl<T> Default for Pacing<T> {
    fn default() -> Self {
        Self::new(rate::USUAL)
    }
}

impl<T> Pacing<T> {
    pub fn new(refresh: u32) -> Self {
        Self {
            refresh,
            refreshed: None,
            drawn: None,
            waiting: VecDeque::new(),
            calm: 0,
            least: Duration::MAX,
        }
    }

    /// The window is on another screen now.
    pub fn set_refresh(&mut self, refresh: u32) {
        self.refresh = refresh;
    }

    /// As many pictures as the screen shows while it would show so many with 60 Hz.
    fn scaled(&self, pictures: u32) -> u32 {
        (pictures * self.refresh.div_ceil(rate::USUAL / 10) / 10).max(pictures)
    }

    /// Whether the user can see that a picture is left out.
    pub fn is_seen(&self, now: Instant) -> bool {
        self.refreshed.is_some_and(|last| now - last < ALIVE)
    }

    /// Takes a new picture. Returns it if it has to be drawn now. `skip` gets a picture that
    /// is left out, and the one after it.
    pub fn add(&mut self, picture: T, now: Instant, skip: impl FnOnce(T, &mut T)) -> Option<T> {
        let is_free = self.is_free(now);
        self.waiting.push_back((picture, now));
        if is_free {
            self.begin();
            return self.next(now);
        }
        let spare = SPARE.min(rate::interval(self.refresh) / 4);
        let is_calm = self.calm >= CALM * self.refresh / 1000 && self.least > spare;
        if self.waiting.len() > self.scaled(MOST) as usize
            && let Some((old, _)) = self.waiting.pop_front()
            && let Some((next, _)) = self.waiting.front_mut()
        {
            skip(old, next);
        }
        if is_calm || !self.is_drawn(now) {
            self.begin();
            // It takes the place of the one that is drawn, but not shown.
            return self.next(now);
        }
        None
    }

    /// Whether a new picture can be drawn right away.
    pub fn is_free(&self, now: Instant) -> bool {
        self.waiting.is_empty() && !self.is_drawn(now)
    }

    /// Whether the screen will show something else first.
    fn is_drawn(&self, now: Instant) -> bool {
        self.drawn.is_some_and(|drawn| now - drawn <= SILENT)
    }

    /// One was drawn without [`Self::add`], because [`Self::is_free`].
    #[cfg(windows)]
    pub fn drew(&mut self, now: Instant) {
        self.begin();
        self.drawn = Some(now);
    }

    fn begin(&mut self) {
        self.calm = 0;
        self.least = Duration::MAX;
    }

    /// The screen has shown what was drawn. Returns what to draw now.
    pub fn refreshed(&mut self, now: Instant) -> Option<T> {
        self.drawn = None;
        self.refreshed = Some(now);
        if let Some((_, since)) = self.waiting.front() {
            self.calm += 1;
            self.least = self.least.min(now - *since);
        }
        self.next(now)
    }

    fn next(&mut self, now: Instant) -> Option<T> {
        let (picture, _) = self.waiting.pop_front()?;
        self.drawn = Some(now);
        Some(picture)
    }

    /// Those that wait.
    #[cfg(target_os = "linux")]
    pub fn waiting(&mut self) -> impl Iterator<Item = &mut T> {
        self.waiting.iter_mut().map(|(picture, _)| picture)
    }

    /// Forgets those that wait.
    pub fn clear(&mut self) {
        self.waiting.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REFRESH: u64 = 16_667;

    /// Shows pictures that come at these times, in microseconds. Returns what each refresh
    /// has shown.
    fn show(arrivals: &[u64]) -> Vec<usize> {
        show_on(60_000, arrivals)
    }

    /// The same on a screen with so many thousandths of a Hz.
    fn show_on(screen: u32, arrivals: &[u64]) -> Vec<usize> {
        let (begin, mut pacing) = (Instant::now(), Pacing::new(screen));
        let length = 1_000_000_000 / u64::from(screen) + 1;
        let at = |time| begin + Duration::from_micros(time);
        let (mut shown, mut drawn) = (Vec::new(), None);
        let mut arrivals = arrivals.iter().copied().enumerate().peekable();
        for refresh in 1.. {
            let now = refresh * length;
            while let Some((number, time)) = arrivals.next_if(|it| it.1 < now) {
                drawn = pacing.add(number, at(time), |_, _| {}).or(drawn);
            }
            let Some(number) = drawn else { continue };
            if shown.last() != Some(&number) {
                shown.push(number);
                drawn = pacing.refreshed(at(now)).or(drawn);
            } else if arrivals.peek().is_none() {
                break;
            }
        }
        shown
    }

    #[test]
    fn a_picture_on_its_own_does_not_wait() {
        let mut pacing = Pacing::default();
        let now = Instant::now();
        assert_eq!(pacing.add(1, now, |_, _| {}), Some(1));
        assert_eq!(pacing.refreshed(now), None);
        assert_eq!(pacing.add(2, now, |_, _| {}), Some(2));
    }

    #[test]
    fn pictures_that_come_unevenly_are_all_shown() {
        // Every fourth one is late, and the next one comes right after it.
        let late = |number| if number % 4 == 3 { 13_000 } else { 0 };
        let arrivals: Vec<_> = (0..60).map(|it| it * REFRESH + 5_000 + late(it)).collect();
        assert_eq!(show(&arrivals), (0..60).collect::<Vec<_>>());
    }

    #[test]
    fn a_faster_screen_does_not_make_the_network_worse() {
        // Now and then nothing comes for 30 ms, on both screens.
        let shown = |screen: u32| {
            let length = 1_000_000_000 / u64::from(screen) + 1;
            let begins = |it: u64| it * length + 1_000;
            let arrives = |it: u64| {
                let since = begins(it) % 500_000;
                begins(it) + 30_000_u64.saturating_sub(since)
            };
            let arrivals: Vec<_> = (0..u64::from(screen / 1000)).map(arrives).collect();
            show_on(screen, &arrivals).len() as u32 * 1000 / (screen / 1000)
        };
        let (usual, fast) = (shown(60_000), shown(144_000));
        assert!(fast >= usual && usual >= 980, "{fast} and {usual} of 1000");
    }

    #[test]
    fn a_crowd_is_not_shown_one_after_the_other() {
        let mut pacing = Pacing::default();
        let now = Instant::now();
        let mut left_out = Vec::new();
        for number in 0..6 {
            pacing.add(number, now, |old, _| left_out.push(old));
        }
        assert_eq!(left_out, [1, 2, 3]);
        assert_eq!(pacing.refreshed(now), Some(4));
        assert_eq!(pacing.refreshed(now), Some(5));
    }

    #[test]
    fn a_window_that_nobody_sees_does_not_wait_forever() {
        let mut pacing = Pacing::default();
        let now = Instant::now();
        assert_eq!(pacing.add(1, now, |_, _| {}), Some(1));
        assert_eq!(pacing.add(2, now, |_, _| {}), None);
        let mut left_out = Vec::new();
        let later = now + 2 * SILENT;
        let drawn = pacing.add(3, later, |old, _| left_out.push(old));
        assert_eq!((drawn, left_out), (Some(2), vec![]));
        assert_eq!(pacing.refreshed(later), Some(3));
    }

    #[test]
    fn nothing_waits_for_long_once_all_are_in_time() {
        let mut arrivals: Vec<_> = (0..300).map(|it| it * REFRESH + 5_000).collect();
        // The first one is so late that the next one is right behind it.
        arrivals[0] = arrivals[1] - 1;
        let shown = show(&arrivals);
        let left_out = 300 - shown.len();
        assert_eq!(
            left_out, 1,
            "one picture is less to see than a delay for all"
        );
    }
}
