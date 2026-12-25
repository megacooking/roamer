//! How many pictures in a second a window gets.
//!
//! That is as many as the screen of the client shows, if both computers manage it. If they
//! do not, some refreshes of the screen would have no new picture, and things would move
//! unevenly. So the window then gets one for every second refresh, or every third, but never
//! fewer than 60 in a second. For a screen with 60 there is nothing to decide.

use std::time::{Duration, Instant};

/// What most screens have, in thousandths of a Hz as in all of this.
pub const USUAL: u32 = 60_000;
/// Screens with less or more do not count as what they say.
const SCREENS: std::ops::RangeInclusive<u32> = 20_000..=1_000_000;
/// 59.94 Hz is also usual.
const NEARLY: u32 = 1000;
/// After so many pictures it is decided how to go on.
const ENOUGH: u32 = 60;
/// How long to wait before a faster rate gets another chance. It doubles each time that this
/// was in vain, because each change begins the video again.
const PATIENCE: Duration = Duration::from_secs(5);
const MOST_PATIENCE: Duration = Duration::from_secs(600);
/// A rate that has gone well for so long was not in vain.
const WELL: Duration = Duration::from_secs(60);

/// These work at the same time, each on another picture, so the slowest one counts.
#[derive(Debug, Clone, Copy)]
pub enum Stage {
    /// The app draws.
    App,
    /// The host waits until the client can take a picture, and makes it.
    Host,
    /// The client decodes and draws.
    Client,
}

/// How long a stage took, for all pictures together, and how many these are.
type Spent = (Duration, u32);

#[derive(Debug, Clone)]
pub struct Rate {
    /// Those to choose from, the fastest first.
    steps: Vec<u32>,
    step: usize,
    spent: [Spent; 3],
    pictures: u32,
    left_out: u32,
    /// When it last changed, and how long to wait before the next faster one.
    since: Option<Instant>,
    patience: Duration,
}

/// What a screen can be shown.
fn steps(screen: u32) -> Vec<u32> {
    let even = (1..).map(|every| screen / every);
    let mut steps: Vec<_> = even.take_while(|it| *it >= USUAL - NEARLY).collect();
    if steps.last().is_none_or(|last| *last > USUAL + NEARLY) {
        steps.push(screen.min(USUAL));
    }
    steps
}

impl Rate {
    /// `screen` is what the client has said, so it can be any number. It never gets more
    /// than `most`.
    #[must_use]
    pub fn new(screen: u32, most: u32) -> Self {
        let screen = screen.clamp(*SCREENS.start(), *SCREENS.end());
        Self {
            steps: steps(screen.min(most.max(1000))),
            step: 0,
            spent: Default::default(),
            pictures: 0,
            left_out: 0,
            since: None,
            patience: PATIENCE,
        }
    }

    fn now(&self) -> u32 {
        self.steps[self.step]
    }

    /// In thousandths of a Hz.
    #[must_use]
    pub fn screen(&self) -> u32 {
        self.steps[0]
    }

    /// Pictures in a second, for an encoder.
    #[must_use]
    pub fn pictures(&self) -> u32 {
        (self.now() + 500) / 1000
    }

    /// From one picture to the next.
    #[must_use]
    pub fn interval(&self) -> Duration {
        interval(self.now())
    }

    /// How long a stage had to do with one picture.
    pub fn spent(&mut self, stage: Stage, time: Duration) {
        // One picture that hangs for long says nothing about the others.
        let time = time.min(2 * self.interval());
        let (all, count) = &mut self.spent[stage as usize];
        (*all, *count) = (*all + time, *count + 1);
    }

    /// The client could not show a picture, because newer ones had come already.
    pub fn left_out(&mut self) {
        self.left_out += 1;
    }

    /// A picture goes to the client. Returns whether that changes the rate for the next ones.
    pub fn sent(&mut self, now: Instant) -> bool {
        self.pictures += 1;
        if self.pictures < ENOUGH {
            return false;
        }
        let before = self.step;
        let of_one = |(all, count): Spent| all / count.max(1);
        let slowest = std::mem::take(&mut self.spent).map(of_one);
        let slowest = slowest.into_iter().max().unwrap_or_default();
        // Then the screen shows fewer than it says.
        let are_too_many = self.left_out > self.pictures / 10;
        (self.pictures, self.left_out) = (0, 0);
        // If every fifth refresh has nothing new, that still looks better than half of them.
        let is_too_slow = slowest > self.interval() * 5 / 4;
        if (is_too_slow || are_too_many) && self.step + 1 < self.steps.len() {
            self.step += 1;
            let went_well = self.since.is_none_or(|since| now - since > WELL);
            self.patience = if went_well {
                PATIENCE
            } else {
                (2 * self.patience).min(MOST_PATIENCE)
            };
            self.since = Some(now);
        } else if self.step > 0
            && self.since.is_none_or(|since| now - since > self.patience)
            && slowest < interval(self.steps[self.step - 1]) * 11 / 10
        {
            self.step -= 1;
            self.since = Some(now);
        }
        self.step != before
    }
}

/// From one refresh to the next, of a screen with so many thousandths of a Hz.
#[must_use]
pub fn interval(refresh: u32) -> Duration {
    Duration::from_nanos(1_000_000_000_000 / u64::from(refresh.max(1)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

    /// Sends pictures for so many seconds. A stage takes `work` for each, and the client can
    /// show only `most` in a second. Returns the rates that there were.
    fn run(
        rate: &mut Rate,
        now: &mut Instant,
        seconds: u32,
        work: Duration,
        most: u32,
    ) -> Vec<u32> {
        let (end, mut seen) = (*now + seconds * SECOND, Vec::new());
        let mut shown = Instant::now();
        while *now < end {
            if seen.last() != Some(&rate.pictures()) {
                seen.push(rate.pictures());
            }
            if *now < shown {
                rate.left_out();
            } else {
                shown = shown.max(*now - SECOND / most) + SECOND / most;
            }
            rate.spent(Stage::Host, work);
            rate.spent(Stage::App, Duration::from_millis(1));
            rate.sent(*now);
            *now += rate.interval().max(work);
        }
        seen
    }

    #[test]
    fn a_screen_is_shown_evenly_or_as_before() {
        for (screen, expected) in [
            (60_000, &[60_000][..]),
            (59_940, &[59_940]),
            (50_000, &[50_000]),
            (75_000, &[75_000, 60_000]),
            (119_880, &[119_880, 59_940]),
            (120_000, &[120_000, 60_000]),
            (144_000, &[144_000, 72_000, 60_000]),
            (165_000, &[165_000, 82_500, 60_000]),
            (240_000, &[240_000, 120_000, 80_000, 60_000]),
            // Nonsense.
            (0, &[20_000]),
        ] {
            assert_eq!(Rate::new(screen, u32::MAX).steps, expected);
        }
        assert_eq!(Rate::new(u32::MAX, u32::MAX).screen(), 1_000_000);
        assert_eq!(Rate::new(144_000, 10_000).steps, [10_000]);
        assert_eq!(Rate::new(144_000, 0).steps, [1000]);
        let usual = Rate::new(USUAL, USUAL).interval();
        assert_eq!(usual, SECOND / 60, "as it always was");
    }

    #[test]
    fn a_fast_computer_keeps_up_with_the_screen() {
        let (mut rate, mut now) = (Rate::new(144_000, u32::MAX), Instant::now());
        let work = Duration::from_millis(7);
        assert_eq!(run(&mut rate, &mut now, 60, work, 144), [144]);
    }

    #[test]
    fn a_slow_computer_gets_an_even_rate_and_keeps_it() {
        let (mut rate, mut now) = (Rate::new(144_000, u32::MAX), Instant::now());
        let work = Duration::from_millis(12);
        assert_eq!(run(&mut rate, &mut now, 600, work, 144), [144, 72]);
        let work = Duration::from_millis(40);
        assert_eq!(run(&mut rate, &mut now, 600, work, 144), [72, 60]);
    }

    #[test]
    fn a_computer_that_was_only_busy_gets_all_pictures_again() {
        let (mut rate, mut now) = (Rate::new(120_000, u32::MAX), Instant::now());
        let (busy, idle) = (Duration::from_millis(15), Duration::from_millis(5));
        assert_eq!(run(&mut rate, &mut now, 3, busy, 120), [120, 60]);
        assert_eq!(run(&mut rate, &mut now, 10, idle, 120), [60, 120]);
    }

    #[test]
    fn a_screen_that_shows_less_than_it_says_is_not_flooded() {
        let (mut rate, mut now) = (Rate::new(144_000, u32::MAX), Instant::now());
        let work = Duration::from_millis(3);
        run(&mut rate, &mut now, 60, work, 60);
        let begin = now;
        let (mut fast, mut pictures) = (0, 0);
        while now < begin + 600 * SECOND {
            pictures += 1;
            fast += u32::from(run(&mut rate, &mut now, 1, work, 60) != [60]);
        }
        assert!(fast < pictures / 20, "{fast} of {pictures} seconds");
    }
}
