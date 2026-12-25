//! When a window is shown, and when its app should draw.
//!
//! An app that draws right after a frame was shown has its next one ready long
//! before that is due, and what it shows is old by then. So it is asked to
//! draw only as early as it needs to be ready in time.

use std::time::{Duration, Instant};

/// For what is not measured, such as the way to the app and back.
const RESERVE: Duration = Duration::from_micros(1500);
/// Following every small delay would only make the rate uneven.
const TOLERANCE: Duration = Duration::from_millis(2);

pub struct Pace {
    /// Not before this time comes the next frame.
    pub due: Instant,
    /// When to ask the app to draw. It has been asked if there is nothing here.
    pub ask_at: Option<Instant>,
    asked: Option<Instant>,
    /// How long the app draws, or rather how long it sometimes does.
    drawing: Duration,
    interval: Duration,
}

impl Default for Pace {
    fn default() -> Self {
        let now = Instant::now();
        Self {
            due: now,
            ask_at: Some(now),
            asked: None,
            drawing: Duration::ZERO,
            interval: Duration::ZERO,
        }
    }
}

impl Pace {
    pub fn asked(&mut self, now: Instant) {
        self.ask_at = None;
        self.asked = Some(now);
    }

    /// The app has drawn something. Returns how long that took, if it was asked to and has
    /// done nothing else meanwhile.
    pub fn drawn(&mut self, now: Instant) -> Option<Duration> {
        let Some(asked) = self.asked.take() else {
            // An app that has not been asked draws whenever it wants, and still
            // needs an answer.
            self.ask_at = self.ask_at.or(Some(now));
            return None;
        };
        self.ask_at = Some(self.due.max(now));
        let took = now - asked;
        // It takes the first long time seriously, and forgets it slowly. If it
        // is much longer, the app just had nothing to draw.
        let is_work = took <= 2 * self.interval;
        if is_work {
            self.drawing = took.max(self.drawing * 15 / 16);
        }
        is_work.then_some(took)
    }

    /// The client was not ready for the last frame, so the next ones should come
    /// later instead of waiting too.
    pub fn held(&mut self, time: Duration) {
        if time > TOLERANCE {
            self.due += time;
            self.ask_at = self.ask_at.map(|at| at + time);
        }
    }

    /// The window is shown now.
    pub fn presented(&mut self, now: Instant, interval: Duration) {
        // Counting from when it was due keeps the rate even.
        let next = self.due + interval;
        self.due = if next > now { next } else { now + interval };
        self.interval = interval;
        let early = (self.drawing + RESERVE).min(interval);
        self.ask_at = Some(self.due - early);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INTERVAL: Duration = Duration::from_millis(16);

    /// Shows frames of an app that draws for some time, and returns how old the
    /// last one was.
    fn age(drawing: Duration) -> Duration {
        let mut pace = Pace::default();
        let mut now = pace.due;
        let mut age = Duration::ZERO;
        for _ in 0..10 {
            now = now.max(pace.ask_at.expect("it is to be asked"));
            pace.asked(now);
            let start = now;
            now += drawing;
            pace.drawn(now);
            now = now.max(pace.due);
            pace.presented(now, INTERVAL);
            age = now - start;
        }
        age
    }

    #[test]
    fn a_fast_app_draws_shortly_before_it_is_shown() {
        let drawing = Duration::from_millis(3);
        assert_eq!(age(drawing), drawing + RESERVE);
    }

    #[test]
    fn a_slow_app_draws_all_the_time() {
        let drawing = Duration::from_millis(30);
        assert_eq!(age(drawing), drawing);
    }

    #[test]
    fn an_app_that_draws_unasked_is_answered() {
        let mut pace = Pace::default();
        pace.asked(pace.due);
        pace.drawn(pace.due);
        pace.asked(pace.due);
        let later = pace.due + Duration::from_secs(1);
        pace.drawn(later);
        pace.drawn(later);
        assert!(pace.ask_at.is_some());
    }
}
