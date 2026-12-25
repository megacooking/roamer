//! When the client is ready for another frame.
//!
//! The client handles one frame after another. One that arrives while it is
//! still busy only gets older, and such a queue never becomes shorter by itself
//! while the client is just fast enough. So a frame should arrive when the
//! client has finished the one before, which has to be predicted, because its
//! answer takes a while to get here.
//!
//! The network can be slower than the pictures, too. Then they would wait there for
//! seconds, so no more are sent while an answer is overdue.

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use tracing::trace;

/// Better a short wait at the client than a client that has nothing to do.
const EARLY: Duration = Duration::from_millis(1);
/// So much later than usual an answer can come before it is overdue. A wireless network
/// needs some of it all the time.
const PATIENCE: Duration = Duration::from_millis(100);
/// A frame without an answer does not hold up everything for longer than this.
const LOST: Duration = Duration::from_secs(1);
/// How much one more frame changes what is known about the client.
const LEARN: f64 = 0.125;

/// What the client has to do for a frame, in pixels.
#[derive(Clone, Copy)]
pub enum Work {
    Video(i32),
    Exact(i32),
}

struct Sent {
    frame: u32,
    at: Instant,
    work: Work,
}

/// What the client needs for a pixel, in seconds.
#[derive(Default)]
struct Speed {
    video: Option<f64>,
    exact: Option<f64>,
}

impl Speed {
    fn entry(&mut self, work: Work) -> (&mut Option<f64>, f64) {
        match work {
            Work::Video(pixels) => (&mut self.video, f64::from(pixels.max(1))),
            Work::Exact(pixels) => (&mut self.exact, f64::from(pixels.max(1))),
        }
    }

    fn learn(&mut self, work: Work, took: Duration) {
        let (known, pixels) = self.entry(work);
        let new = took.as_secs_f64() / pixels;
        *known = Some(known.map_or(new, |old| old + (new - old) * LEARN));
    }

    fn forget(&mut self, work: Work) {
        *self.entry(work).0 = None;
    }

    fn predict(&self, work: Work) -> Duration {
        let (known, pixels) = match work {
            Work::Video(pixels) => (self.video, pixels),
            Work::Exact(pixels) => (self.exact, pixels),
        };
        Duration::from_secs_f64(known.unwrap_or(0.0) * f64::from(pixels))
    }
}

#[derive(Default)]
pub struct Flow {
    in_flight: VecDeque<Sent>,
    /// The answer that came the fastest, and what the client did for it.
    fastest: Option<(Duration, Work)>,
    speed: Speed,
    /// When the last answer came.
    answered: Option<Instant>,
    /// How long it takes to make a frame.
    making: Duration,
    /// The client does not answer any more.
    blind: bool,
    /// The trip, from a client that says what it did.
    told: Option<Duration>,
}

impl Flow {
    /// `started` is when the work on the frame began.
    pub fn sent(&mut self, frame: u32, work: Work, started: Instant, now: Instant) {
        self.making = self.making.mul_f64(1.0 - LEARN) + (now - started).mul_f64(LEARN);
        if !self.blind {
            self.in_flight.push_back(Sent {
                frame,
                at: now,
                work,
            });
        }
    }

    /// The client does not want to answer for now.
    pub fn no_answers(&mut self) {
        self.in_flight.clear();
        self.blind = true;
    }

    /// The client has shown this frame, and so all before it.
    pub fn shown(&mut self, frame: u32, now: Instant) {
        self.blind = false;
        let Some(position) = self.in_flight.iter().position(|sent| sent.frame == frame) else {
            return;
        };
        let last = self.in_flight.drain(..=position).next_back();
        let Some(sent) = last else { return };
        let took = now.saturating_duration_since(sent.at);
        let trip = self.trip();
        let waited = self.answered.zip(trip);
        let waited = waited.filter(|(answered, trip)| sent.at + *trip <= *answered);
        if let Some((answered, _)) = waited {
            // The client went from one frame to the next, so this is all it did.
            let work = now.saturating_duration_since(answered);
            self.speed.learn(sent.work, work);
        } else {
            if took < self.speed.predict(sent.work) {
                self.speed.forget(sent.work);
                self.speed.learn(sent.work, took);
            }
            let new = took.saturating_sub(self.speed.predict(sent.work));
            match (&mut self.fastest, trip) {
                // Some take longer, but none can be faster than the way there and
                // back. It forgets slowly, because the way can change.
                (Some((fastest, _)), Some(trip)) if trip < new => *fastest += (new - trip) / 200,
                (fastest, _) => *fastest = Some((took, sent.work)),
            }
        }
        trace!(?took, ?trip, waited = waited.is_some(), work = ?self.speed.predict(sent.work), in_flight = self.in_flight.len(), making = ?self.making, "shown");
        self.answered = Some(now);
    }

    /// Like [`Self::shown`], for a client that says what it did, so nothing is a guess.
    pub fn told(&mut self, frame: u32, now: Instant, waited: Duration, took: Duration) {
        let Some(position) = self.in_flight.iter().position(|sent| sent.frame == frame) else {
            return;
        };
        let Some(sent) = self.in_flight.remove(position) else {
            return;
        };
        self.speed.learn(sent.work, took);
        let trip = now
            .saturating_duration_since(sent.at)
            .saturating_sub(waited + took);
        self.told = Some(match self.told {
            Some(old) if old < trip => old + (trip - old) / 200,
            _ => trip,
        });
        self.answered = Some(now);
        // The client has not said anything about these, and never will.
        self.in_flight.retain(|other| sent.at < other.at + LOST);
    }

    /// Until when the network has enough to do. An answer can end this earlier.
    pub fn is_behind(&self, now: Instant) -> Option<Instant> {
        let (first, last) = (self.in_flight.front()?, self.in_flight.back()?);
        let usual = self.trip()? + self.speed.predict(first.work);
        let is_overdue = first.at + usual + PATIENCE < now;
        let end = last.at + LOST;
        (is_overdue && now < end).then_some(end)
    }

    /// From sending a frame to the answer, without the work of the client.
    fn trip(&self) -> Option<Duration> {
        if self.told.is_some() {
            return self.told;
        }
        let (took, work) = self.fastest?;
        Some(took.saturating_sub(self.speed.predict(work)))
    }

    /// When to start with the next frame. Nothing if any time is good.
    pub fn next(&self) -> Option<Instant> {
        let trip = self.trip()?;
        let mut free = self.answered?;
        if self.in_flight.is_empty() {
            return None;
        }
        for sent in &self.in_flight {
            free = free.max(sent.at + trip) + self.speed.predict(sent.work);
        }
        free.checked_sub(trip + self.making + EARLY)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: Duration = Duration::from_micros(16_667);

    /// Sends frames to a client that needs `decode` for each and is `trip` away,
    /// there and back. Returns how long the last frames waited at the client and
    /// how much time was between them.
    fn simulate(trip: Duration, decode: Duration) -> (Duration, Duration) {
        let mut flow = Flow::default();
        let begin = Instant::now();
        let (mut now, mut free) = (begin, begin);
        let mut answers: VecDeque<(u32, Instant)> = VecDeque::new();
        let mut due = begin;
        let mut result = (Duration::ZERO, FRAME);
        let mut last = begin;
        for frame in 0..600 {
            now = now.max(due);
            // It begins with some frames too many.
            loop {
                while let Some((id, at)) = answers.front().copied().filter(|it| it.1 <= now) {
                    flow.shown(id, at);
                    answers.pop_front();
                }
                match flow.next().filter(|at| *at > now && frame > 4) {
                    Some(at) => now = answers.front().map_or(at, |it| at.min(it.1)),
                    None => break,
                }
            }
            let start = now;
            due = if frame < 4 {
                now
            } else {
                (due + FRAME).max(now)
            };
            flow.sent(frame, Work::Video(1_000_000), start, now);
            let arrives = now + trip / 2;
            let begins = arrives.max(free);
            free = begins + decode;
            answers.push_back((frame, free + trip / 2));
            result = (begins - arrives, now - last);
            last = now;
        }
        result
    }

    #[test]
    fn a_slow_network_gets_no_more_than_it_takes() {
        let ms = Duration::from_millis;
        let (begin, mut flow) = (Instant::now(), Flow::default());
        let work = Work::Video(1);
        flow.sent(0, work, begin, begin);
        flow.told(0, begin + ms(10), Duration::ZERO, ms(2));
        for number in 1..5 {
            let now = begin + ms(16 * u64::from(number));
            assert_eq!(flow.is_behind(now), None);
            flow.sent(number, work, now, now);
        }
        let late = begin + ms(16 + 150);
        let end = flow.is_behind(late).expect("the answer is overdue");
        assert_eq!(flow.is_behind(end), None, "it goes on without an answer");
        for number in 1..5 {
            flow.told(number, late, Duration::ZERO, ms(2));
        }
        assert_eq!(flow.is_behind(late), None);
    }

    #[test]
    fn a_queue_at_the_client_goes_away() {
        for trip in [1, 30, 100].map(Duration::from_millis) {
            let (waited, between) = simulate(trip, Duration::from_millis(12));
            assert!(waited <= 2 * EARLY, "{waited:?} with a trip of {trip:?}");
            assert!(between <= FRAME + EARLY, "{between:?} with {trip:?}");
        }
    }

    #[test]
    fn a_slow_client_has_always_something_to_do() {
        let decode = Duration::from_millis(40);
        let (waited, between) = simulate(Duration::from_millis(50), decode);
        assert!(waited <= 3 * EARLY, "{waited:?}");
        assert!(between <= decode + EARLY, "{between:?}");
    }
}
