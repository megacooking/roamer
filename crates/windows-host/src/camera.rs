//! Watches the windows from a thread of its own, so that input never waits for a picture.

use std::{
    collections::BTreeMap,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use roamer_protocol::{
    pipe::Out,
    rate::{self, Rate, Stage},
    stream::{Picture, Shown},
    video::{Codec, Settings},
};
use roamer_windows_desktop::screen::Refresh;
use tracing::{debug, info};
use windows::Win32::Foundation::HWND;

use crate::{
    pictures::Sent,
    window::{Lens, Target},
};

/// How many pictures the client may have to show yet, with 60 in a second. With more, they
/// would only come late.
const MOST_ON_THE_WAY: usize = 3;
/// With 60 in a second. An app that has changed nothing for two of them may be done.
const USUAL: Duration = Duration::from_nanos(1_000_000_000 / 60);
/// Between two looks at a window that does not change.
const LONGEST_PAUSE: Duration = Duration::from_millis(120);

#[derive(Default)]
struct Wanted {
    targets: BTreeMap<u32, Target>,
    /// The windows whose videos have to begin again.
    renewed: Vec<u32>,
    /// What the client cannot decode after all.
    cannot: Option<Codec>,
    /// What the screens of the client show, in thousandths of a Hz, and what counts for a
    /// window that is not in there.
    refresh: BTreeMap<u32, u32>,
    usual: u32,
    /// The pictures that the client has shown, and the windows of those that it could not.
    shown: Vec<Shown>,
    left_out: Vec<u32>,
    /// Something may change now.
    hurry: bool,
    stops: bool,
}

#[derive(Default)]
struct Shared {
    wanted: Mutex<Wanted>,
    changed: Condvar,
}

impl Shared {
    fn wanted(&self) -> MutexGuard<'_, Wanted> {
        self.wanted.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn change(&self, change: impl FnOnce(&mut Wanted)) {
        change(&mut self.wanted());
        self.changed.notify_one();
    }
}

pub struct Camera {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Camera {
    fn drop(&mut self) {
        self.shared.change(|wanted| wanted.stops = true);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Camera {
    /// `refresh` is what the fastest screen of the client shows, in thousandths of a Hz.
    pub fn start(
        out: Out,
        settings: Settings,
        codec: Codec,
        refresh: u32,
    ) -> std::io::Result<Self> {
        let shared = Arc::<Shared>::default();
        shared.wanted().usual = refresh;
        let its = shared.clone();
        let thread = thread::Builder::new().name("camera".to_owned());
        let thread = thread.spawn(move || watch(&its, &settings, codec, &out))?;
        Ok(Self {
            shared,
            thread: Some(thread),
        })
    }

    pub fn aim(&self, targets: BTreeMap<u32, Target>) {
        if self.shared.wanted().targets != targets {
            self.shared.change(|wanted| {
                wanted.targets = targets;
                wanted.hurry = true;
            });
        }
    }

    /// The client cannot go on with the videos of this window.
    pub fn renew(&self, window: u32, cannot: Option<Codec>) {
        self.shared.change(|wanted| {
            wanted.cannot = cannot.or(wanted.cannot);
            wanted.renewed.push(window);
            wanted.hurry = true;
        });
    }

    /// The user has done something, so the app will answer.
    pub fn hurry(&self) {
        self.shared.change(|wanted| wanted.hurry = true);
    }

    /// The client has shown a picture.
    pub fn shown(&self, shown: Shown) {
        self.shared.change(|wanted| wanted.shown.push(shown));
    }

    pub fn left_out(&self, window: u32) {
        self.shared.change(|wanted| wanted.left_out.push(window));
    }

    /// A window is on another screen of the client.
    pub fn set_refresh(&self, window: u32, refresh: u32) {
        self.shared.change(|wanted| {
            wanted.refresh.insert(window, refresh);
        });
    }
}

fn most_on_the_way(rate: u32) -> usize {
    MOST_ON_THE_WAY * (rate as usize).max(60) / 60
}

struct Watched {
    sent: Sent,
    /// How many pictures there are.
    rate: Rate,
    pause: Duration,
    next: Instant,
    /// When there was something new.
    changed: Instant,
    /// How long all windows together had taken at the last look at this one.
    worked: Duration,
}

impl Watched {
    /// One thread takes and encodes the pictures of all windows. So what counts is how long
    /// all of them have taken since the last look at this one. `worked` is that since the start.
    fn spent(&mut self, worked: Duration, is_new: bool) {
        let time = worked.saturating_sub(std::mem::replace(&mut self.worked, worked));
        if is_new {
            self.rate.spent(Stage::Host, time);
        }
    }

    /// When to look again.
    fn plan(&mut self, now: Instant, is_new: bool) {
        let interval = self.rate.interval();
        if is_new {
            self.changed = now;
            self.pause = interval;
        } else if now + interval / 2 >= self.changed + 2 * USUAL {
            self.pause = (self.pause.max(USUAL) * 3 / 2).min(LONGEST_PAUSE);
        } else {
            // An app that draws less often than the screen shows still moves evenly.
            self.pause = interval;
        }
        // A late look does not move those after it, but nothing is made up for.
        self.next = (self.next + self.pause).max(now);
    }
}

fn watch(shared: &Shared, settings: &Settings, mut codec: Codec, out: &Out) {
    let mut lens = Lens::default();
    let mut watched = BTreeMap::<u32, Watched>::new();
    let mut screens = Refresh::default();
    // The window of each picture that the client has to show yet.
    let mut on_the_way = BTreeMap::<u32, u32>::new();
    let mut frame = 0;
    let mut worked = Duration::ZERO;
    loop {
        let now = Instant::now();
        let next = watched.values().map(|it| it.next).min();
        let left = next.map_or(LONGEST_PAUSE, |next| next.saturating_duration_since(now));
        let fastest = watched.values().map(|it| it.rate.pictures()).max();
        let most = most_on_the_way(fastest.unwrap_or_default());
        let mut wanted = shared.wanted();
        let was_full = on_the_way.len() >= most + wanted.shown.len();
        if !was_full && left <= USUAL {
            // The wait below can take 15 ms longer than it should. This one is exact.
            drop(wanted);
            thread::sleep(left);
            wanted = shared.wanted();
        } else {
            let left = if was_full { LONGEST_PAUSE } else { left };
            let waited = shared.changed.wait_timeout_while(wanted, left, |wanted| {
                // `shown` also wakes this up.
                let is_full = on_the_way.len() >= most + wanted.shown.len();
                !wanted.hurry && !wanted.stops && (is_full || !was_full)
            });
            wanted = waited.unwrap_or_else(PoisonError::into_inner).0;
        }
        if wanted.stops {
            return;
        }
        let targets = wanted.targets.clone();
        let refresh = wanted.refresh.clone();
        let hurry = std::mem::take(&mut wanted.hurry);
        let shown = std::mem::take(&mut wanted.shown);
        let left_out = std::mem::take(&mut wanted.left_out);
        for id in std::mem::take(&mut wanted.renewed) {
            watched.remove(&id);
        }
        if wanted.cannot == Some(codec) {
            codec = Codec::H264;
        }
        let usual = wanted.usual;
        drop(wanted);
        watched.retain(|id, _| targets.contains_key(id));
        for shown in shown {
            let window = on_the_way.remove(&shown.frame);
            if let Some(it) = window.and_then(|id| watched.get_mut(&id)) {
                let took = Duration::from_micros(shown.took.into());
                it.rate.spent(Stage::Client, took);
            }
        }
        for id in left_out {
            if let Some(it) = watched.get_mut(&id) {
                it.rate.left_out();
            }
        }
        for (id, target) in targets {
            let now = Instant::now();
            // More than the screen here shows would be the same pictures again.
            let here = screens.of(HWND(target.window as _)).max(rate::USUAL);
            let rate = Rate::new(refresh.get(&id).copied().unwrap_or(usual), here);
            let it = watched.entry(id).or_insert_with(|| Watched {
                sent: Sent::new(settings.clone(), codec, rate.pictures()),
                pause: rate.interval(),
                rate: rate.clone(),
                next: now,
                changed: now,
                worked,
            });
            if it.rate.screen() != rate.screen() {
                debug!(id, refresh = rate.screen(), "a window is on another screen");
                it.rate = rate;
            }
            if hurry {
                it.pause = it.rate.interval();
                it.next = it.next.min(now + it.pause);
                it.changed = now;
            }
            if it.next > now || on_the_way.len() >= most {
                continue;
            }
            it.sent.set_rate(it.rate.pictures());
            let new = lens.take(&target);
            let update = new.and_then(|new| it.sent.next(new, now));
            let is_new = update.is_some();
            it.plan(now, is_new);
            if let Some(update) = update {
                let picture = Picture {
                    frame,
                    size: update.size,
                    areas: update.areas,
                };
                on_the_way.insert(frame, id);
                frame = frame.wrapping_add(1);
                out.send(id, picture.write(&update.videos));
            }
            worked += now.elapsed();
            it.spent(worked, is_new);
            if is_new && it.rate.sent(now) {
                info!(id, pictures = it.rate.pictures(), "another rate");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn watched(refresh: u32, now: Instant) -> Watched {
        let rate = Rate::new(refresh, u32::MAX);
        Watched {
            sent: Sent::new(Settings::default(), Codec::H264, rate.pictures()),
            pause: rate.interval(),
            rate,
            next: now,
            changed: now,
            worked: Duration::ZERO,
        }
    }

    /// When a window is looked at that changes so often, in milliseconds. Each look comes
    /// this much too late.
    fn looks(refresh: u32, changes: Duration, late: Duration) -> Vec<u128> {
        let begin = Instant::now();
        let mut it = watched(refresh, begin);
        let (mut looks, mut seen) = (Vec::new(), None);
        while looks.len() < 40 {
            let now = it.next + late;
            let picture = (now - begin).as_nanos() / changes.as_nanos();
            it.plan(now, seen.replace(picture) != Some(picture));
            looks.push((now - begin).as_millis());
        }
        looks
    }

    #[test]
    fn looks_come_as_often_as_the_screen_shows_something() {
        let late = Duration::from_millis(2);
        for (refresh, last) in [(60_000, 651), (120_000, 326), (144_000, 272)] {
            let looks = looks(refresh, Duration::from_millis(1), late);
            assert_eq!(looks[39], last, "{refresh}");
        }
    }

    #[test]
    fn an_app_that_draws_less_than_the_screen_shows_is_not_missed() {
        for (refresh, most) in [(60_000, 17), (120_000, 9)] {
            let looks = looks(refresh, Duration::from_millis(17), Duration::ZERO);
            let longest = looks.windows(2).map(|two| two[1] - two[0]).max();
            assert!(longest <= Some(most), "{looks:?}");
        }
    }

    #[test]
    fn a_window_that_stands_still_is_seldom_looked_at() {
        for refresh in [60_000, 144_000] {
            let looks = looks(refresh, Duration::from_secs(3600), Duration::ZERO);
            assert!(looks[39] - looks[38] >= 119, "{looks:?}");
        }
    }

    #[test]
    fn windows_that_together_take_too_long_all_get_fewer_pictures() {
        let now = Instant::now();
        for (count, expected) in [(1, 120), (2, 60)] {
            let mut all: Vec<_> = (0..count).map(|_| watched(120_000, now)).collect();
            let mut worked = Duration::ZERO;
            for _ in 0..60 {
                for it in &mut all {
                    worked += Duration::from_millis(7);
                    it.spent(worked, true);
                    it.rate.sent(now);
                }
            }
            assert!(
                all.iter().all(|it| it.rate.pictures() == expected),
                "{count}"
            );
        }
    }

    #[test]
    fn a_faster_screen_does_not_wait_longer_for_its_pictures() {
        assert_eq!([0, 60, 72, 120, 144].map(most_on_the_way), [3, 3, 3, 6, 7]);
    }
}
