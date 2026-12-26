//! Watches the windows, each from a thread of its own, so that input never waits for a
//! picture.
//!
//! An app can keep a thread waiting that asks for the picture of its window, and a thread
//! can fail. That should only stop the pictures of this one window.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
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
use tracing::{debug, info, warn};
use windows::Win32::Foundation::HWND;

use crate::{
    pictures::Sent,
    window::{Lens, Target, is_hung},
};

/// How many pictures of a window the client may have to show yet, with 60 in a second. With
/// more, they would only come late.
const MOST_ON_THE_WAY: usize = 3;
/// With 60 in a second. An app that has changed nothing for two of them may be done.
const USUAL: Duration = Duration::from_nanos(1_000_000_000 / 60);
/// Between two looks at a window that does not change.
const LONGEST_PAUSE: Duration = Duration::from_millis(120);
/// How long a picture may take before another thread tries it. It doubles each time.
const PATIENCE: Duration = Duration::from_secs(2);
/// How long to wait for the threads at the end.
const ENDING: Duration = Duration::from_secs(1);

/// What a thread has to know about its window.
struct Wanted {
    target: Target,
    /// The video has to begin again.
    renewed: bool,
    /// What the screen of the client shows, in thousandths of a Hz.
    refresh: u32,
    /// The pictures that the client has to show yet, how long it took for others, and how
    /// many it could not show.
    on_the_way: BTreeSet<u32>,
    shown: Vec<Duration>,
    left_out: usize,
    /// Something may change now.
    hurry: bool,
    /// When the picture was begun that is being made.
    working: Option<Instant>,
    stops: bool,
}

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

/// What is the same for all windows.
struct Common {
    out: Out,
    settings: Settings,
    codec: Codec,
    /// The client cannot decode it after all, so it is H.264.
    cannot: AtomicBool,
    /// The number of the next picture.
    frame: AtomicU32,
}

impl Common {
    fn codec(&self) -> Codec {
        if self.cannot.load(Ordering::Relaxed) {
            Codec::H264
        } else {
            self.codec
        }
    }
}

/// Watches one window.
struct Eye {
    shared: Arc<Shared>,
    thread: JoinHandle<()>,
    patience: Duration,
}

impl Eye {
    fn open(
        common: &Arc<Common>,
        id: u32,
        target: Target,
        refresh: u32,
        patience: Duration,
    ) -> std::io::Result<Self> {
        let shared = Arc::new(Shared {
            wanted: Mutex::new(Wanted {
                target,
                renewed: false,
                refresh,
                on_the_way: BTreeSet::new(),
                shown: Vec::new(),
                left_out: 0,
                hurry: false,
                working: None,
                stops: false,
            }),
            changed: Condvar::new(),
        });
        let (its, common) = (shared.clone(), common.clone());
        let thread = thread::Builder::new().name("camera".to_owned());
        let thread = thread.spawn(move || watch(&its, &common, id))?;
        Ok(Self {
            shared,
            thread,
            patience,
        })
    }

    /// The thread ends when it can.
    fn close(self) -> JoinHandle<()> {
        self.shared.change(|wanted| wanted.stops = true);
        self.thread
    }
}

pub struct Camera {
    common: Arc<Common>,
    eyes: BTreeMap<u32, Eye>,
    /// What the screens of the client show, in thousandths of a Hz, and what counts for a
    /// window that is not in there.
    refresh: BTreeMap<u32, u32>,
    usual: u32,
    /// Threads whose windows are gone.
    ending: Vec<JoinHandle<()>>,
}

impl Drop for Camera {
    fn drop(&mut self) {
        let eyes = std::mem::take(&mut self.eyes).into_values();
        self.ending.extend(eyes.map(Eye::close));
        let end = Instant::now() + ENDING;
        // One that Windows keeps waiting ends with the program.
        while !self.ending.iter().all(JoinHandle::is_finished) && Instant::now() < end {
            thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Camera {
    /// `refresh` is what the fastest screen of the client shows, in thousandths of a Hz.
    pub fn new(out: Out, settings: Settings, codec: Codec, refresh: u32) -> Self {
        Self {
            common: Arc::new(Common {
                out,
                settings,
                codec,
                cannot: AtomicBool::new(false),
                frame: AtomicU32::new(0),
            }),
            eyes: BTreeMap::new(),
            refresh: BTreeMap::new(),
            usual: refresh,
            ending: Vec::new(),
        }
    }

    /// Watches these windows and no others.
    pub fn aim(&mut self, targets: &BTreeMap<u32, Target>) {
        self.ending.retain(|thread| !thread.is_finished());
        let gone = self.eyes.keys().filter(|id| !targets.contains_key(id));
        for id in gone.copied().collect::<Vec<_>>() {
            self.ending.extend(self.eyes.remove(&id).map(Eye::close));
            self.refresh.remove(&id);
        }
        for (id, target) in targets {
            let mut patience = PATIENCE;
            if let Some(eye) = self.eyes.get(id) {
                let mut wanted = eye.shared.wanted();
                if wanted.target != *target {
                    wanted.target = *target;
                    wanted.hurry = true;
                    eye.shared.changed.notify_one();
                }
                let is_stuck = |since: Instant| since.elapsed() > eye.patience;
                // An app that does not answer has no picture for another thread either.
                if !wanted.working.is_some_and(is_stuck) || is_hung(target.window) {
                    continue;
                }
                patience = 2 * eye.patience;
            }
            if let Some(stuck) = self.eyes.remove(id) {
                if stuck.thread.is_finished() {
                    warn!(id, "what watches a window has failed, so it begins again");
                } else {
                    warn!(id, "Windows does not give a picture of a window");
                }
                self.ending.push(stuck.close());
            }
            let refresh = self.refresh.get(id).copied().unwrap_or(self.usual);
            match Eye::open(&self.common, *id, *target, refresh, patience) {
                Ok(eye) => drop(self.eyes.insert(*id, eye)),
                Err(error) => warn!(%error, "could not watch a window"),
            }
        }
    }

    fn change(&self, window: u32, change: impl FnOnce(&mut Wanted)) {
        if let Some(eye) = self.eyes.get(&window) {
            eye.shared.change(change);
        }
    }

    /// The client cannot go on with the videos of this window.
    pub fn renew(&self, window: u32, cannot: Option<Codec>) {
        if cannot == Some(self.common.codec) {
            self.common.cannot.store(true, Ordering::Relaxed);
        }
        self.change(window, |wanted| {
            wanted.renewed = true;
            wanted.hurry = true;
        });
    }

    /// The user has done something, so the app will answer.
    pub fn hurry(&self) {
        for eye in self.eyes.values() {
            eye.shared.change(|wanted| wanted.hurry = true);
        }
    }

    /// The client has shown a picture.
    pub fn shown(&self, shown: Shown) {
        for eye in self.eyes.values() {
            let mut wanted = eye.shared.wanted();
            if wanted.on_the_way.remove(&shown.frame) {
                wanted.shown.push(Duration::from_micros(shown.took.into()));
                return eye.shared.changed.notify_one();
            }
        }
    }

    pub fn left_out(&self, window: u32) {
        self.change(window, |wanted| wanted.left_out += 1);
    }

    /// A window is on another screen of the client.
    pub fn set_refresh(&mut self, window: u32, refresh: u32) {
        self.refresh.insert(window, refresh);
        self.change(window, |wanted| wanted.refresh = refresh);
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
}

impl Watched {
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

fn watch(shared: &Shared, common: &Common, id: u32) {
    let mut lens = Lens::default();
    let mut watched: Option<Watched> = None;
    let mut screens = Refresh::default();
    loop {
        let now = Instant::now();
        let left = watched.as_ref().map(|it| it.next);
        let left = left.map_or(Duration::ZERO, |next| next.saturating_duration_since(now));
        let most = most_on_the_way(watched.as_ref().map_or(0, |it| it.rate.pictures()));
        let mut wanted = shared.wanted();
        wanted.working = None;
        let was_full = wanted.on_the_way.len() >= most;
        if !was_full && left <= USUAL {
            // The wait below can take 15 ms longer than it should. This one is exact.
            drop(wanted);
            thread::sleep(left);
            wanted = shared.wanted();
        } else {
            let left = if was_full { LONGEST_PAUSE } else { left };
            let waited = shared.changed.wait_timeout_while(wanted, left, |wanted| {
                // `shown` also wakes this up.
                let is_full = wanted.on_the_way.len() >= most;
                !wanted.hurry && !wanted.stops && (is_full || !was_full)
            });
            wanted = waited.unwrap_or_else(PoisonError::into_inner).0;
        }
        if wanted.stops {
            return;
        }
        let target = wanted.target;
        let refresh = wanted.refresh;
        let hurry = std::mem::take(&mut wanted.hurry);
        let shown = std::mem::take(&mut wanted.shown);
        let left_out = std::mem::take(&mut wanted.left_out);
        if std::mem::take(&mut wanted.renewed) {
            watched = None;
        }
        let is_full = wanted.on_the_way.len() >= most;
        let now = Instant::now();
        wanted.working = Some(now);
        drop(wanted);
        // More than the screen here shows would be the same pictures again.
        let here = screens.of(HWND(target.window as _)).max(rate::USUAL);
        let rate = Rate::new(refresh, here);
        let it = watched.get_or_insert_with(|| Watched {
            sent: Sent::new(common.settings.clone(), common.codec(), rate.pictures()),
            pause: rate.interval(),
            rate: rate.clone(),
            next: now,
            changed: now,
        });
        for took in shown {
            it.rate.spent(Stage::Client, took);
        }
        for _ in 0..left_out {
            it.rate.left_out();
        }
        if it.rate.screen() != rate.screen() {
            debug!(id, refresh = rate.screen(), "a window is on another screen");
            it.rate = rate;
        }
        if hurry {
            it.pause = it.rate.interval();
            it.next = it.next.min(now + it.pause);
            it.changed = now;
        }
        if it.next > now || is_full {
            continue;
        }
        it.sent.set_rate(it.rate.pictures());
        let new = lens.take(&target);
        let update = new.and_then(|new| it.sent.next(new, now));
        let is_new = update.is_some();
        it.plan(now, is_new);
        let Some(update) = update else { continue };
        let frame = common.frame.fetch_add(1, Ordering::Relaxed);
        let picture = Picture {
            frame,
            size: update.size,
            areas: update.areas,
        };
        let mut wanted = shared.wanted();
        if wanted.stops {
            // The client may know no such window any more, or another thread watches it.
            return;
        }
        wanted.on_the_way.insert(frame);
        drop(wanted);
        common.out.send(id, picture.write(&update.videos));
        it.rate.spent(Stage::Host, now.elapsed());
        if it.rate.sent(now) {
            info!(id, pictures = it.rate.pictures(), "another rate");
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
    fn a_window_that_takes_too_long_gets_fewer_pictures() {
        let now = Instant::now();
        for (work, expected) in [(7, 120), (14, 60)] {
            let mut it = watched(120_000, now);
            for _ in 0..60 {
                it.rate.spent(Stage::Host, Duration::from_millis(work));
                it.rate.sent(now);
            }
            assert_eq!(it.rate.pictures(), expected, "{work}");
        }
    }

    #[test]
    fn a_faster_screen_does_not_wait_longer_for_its_pictures() {
        assert_eq!([0, 60, 72, 120, 144].map(most_on_the_way), [3, 3, 3, 6, 7]);
    }
}
