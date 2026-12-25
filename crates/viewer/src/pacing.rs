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

/// So many pictures can wait. With more, the oldest is left out, because all of them would
/// be old.
const MOST: usize = 2;
/// After so many pictures that have all waited for longer than this, one is left out. They
/// would be in time without it, too.
const CALM: u32 = 120;
const SPARE: Duration = Duration::from_millis(4);

pub struct Pacing<T> {
    /// One was drawn, and the screen has not shown it yet.
    is_drawn: bool,
    waiting: VecDeque<(T, Instant)>,
    /// How many have waited one after the other, and the shortest time.
    calm: u32,
    least: Duration,
}

impl<T> Default for Pacing<T> {
    fn default() -> Self {
        Self {
            is_drawn: false,
            waiting: VecDeque::new(),
            calm: 0,
            least: Duration::MAX,
        }
    }
}

impl<T> Pacing<T> {
    /// Takes a new picture. Returns it if it has to be drawn now. `skip` gets a picture that
    /// is left out, and the one after it.
    pub fn add(&mut self, picture: T, now: Instant, skip: impl FnOnce(T, &mut T)) -> Option<T> {
        self.waiting.push_back((picture, now));
        if !self.is_drawn {
            self.calm = 0;
            self.least = Duration::MAX;
            return self.next();
        }
        let is_calm = self.calm >= CALM && self.least > SPARE;
        if self.waiting.len() > MOST
            && let Some((old, _)) = self.waiting.pop_front()
            && let Some((next, _)) = self.waiting.front_mut()
        {
            skip(old, next);
        }
        if is_calm {
            self.calm = 0;
            self.least = Duration::MAX;
            // It takes the place of the one that is drawn, but not shown.
            return self.next();
        }
        None
    }

    /// The screen has shown what was drawn. Returns what to draw now.
    pub fn refreshed(&mut self, now: Instant) -> Option<T> {
        self.is_drawn = false;
        if let Some((_, since)) = self.waiting.front() {
            self.calm += 1;
            self.least = self.least.min(now - *since);
        }
        self.next()
    }

    fn next(&mut self) -> Option<T> {
        let (picture, _) = self.waiting.pop_front()?;
        self.is_drawn = true;
        Some(picture)
    }

    /// Those that wait.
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
        let (begin, mut pacing) = (Instant::now(), Pacing::default());
        let at = |time| begin + Duration::from_micros(time);
        let (mut shown, mut drawn) = (Vec::new(), None);
        let mut arrivals = arrivals.iter().copied().enumerate().peekable();
        for refresh in 1.. {
            let now = refresh * REFRESH;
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
