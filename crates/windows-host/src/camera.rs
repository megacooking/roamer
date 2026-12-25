//! Watches the windows from a thread of its own, so that input never waits for a picture.

use std::{
    collections::BTreeMap,
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU32, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use roamer_protocol::{
    pipe::Out,
    stream::Picture,
    video::{Codec, Settings},
};

use crate::{
    pictures::{RATE, Sent},
    window::{Lens, Target},
};

/// How many pictures the client may have to show yet. With more, they would only come
/// late.
const MOST_ON_THE_WAY: u32 = 3;
const PAUSE: Duration = Duration::from_micros(1_000_000 / RATE as u64);
/// Between two looks at a window that does not change.
const LONGEST_PAUSE: Duration = Duration::from_millis(120);

#[derive(Default)]
struct Wanted {
    targets: BTreeMap<u32, Target>,
    /// The windows whose videos have to begin again.
    renewed: Vec<u32>,
    /// What the client cannot decode after all.
    cannot: Option<Codec>,
    /// Something may change now.
    hurry: bool,
    stops: bool,
}

#[derive(Default)]
struct Shared {
    wanted: Mutex<Wanted>,
    changed: Condvar,
    on_the_way: AtomicU32,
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
    pub fn start(out: Out, settings: Settings, codec: Codec) -> std::io::Result<Self> {
        let shared = Arc::<Shared>::default();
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
    pub fn shown(&self) {
        let waiting = &self.shared.on_the_way;
        // Nothing else makes it less.
        if waiting.load(Ordering::Relaxed) > 0 {
            waiting.fetch_sub(1, Ordering::Relaxed);
        }
        // With the lock, this cannot come between the look at the number and the wait.
        self.shared.change(|_| {});
    }
}

struct Watched {
    sent: Sent,
    pause: Duration,
    next: Instant,
}

fn watch(shared: &Shared, settings: &Settings, mut codec: Codec, out: &Out) {
    let mut lens = Lens::default();
    let mut watched = BTreeMap::<u32, Watched>::new();
    let mut frame = 0;
    loop {
        let now = Instant::now();
        let next = watched.values().map(|it| it.next).min();
        let left = next.map_or(LONGEST_PAUSE, |next| next.saturating_duration_since(now));
        let was_full = shared.on_the_way.load(Ordering::Relaxed) >= MOST_ON_THE_WAY;
        let left = if was_full { LONGEST_PAUSE } else { left };
        let wanted = shared.wanted();
        let waited = shared.changed.wait_timeout_while(wanted, left, |wanted| {
            // `shown` also wakes this up.
            let is_full = shared.on_the_way.load(Ordering::Relaxed) >= MOST_ON_THE_WAY;
            !wanted.hurry && !wanted.stops && (is_full || !was_full)
        });
        let mut wanted = waited.unwrap_or_else(PoisonError::into_inner).0;
        if wanted.stops {
            return;
        }
        let targets = wanted.targets.clone();
        let hurry = std::mem::take(&mut wanted.hurry);
        for id in std::mem::take(&mut wanted.renewed) {
            watched.remove(&id);
        }
        if wanted.cannot == Some(codec) {
            codec = Codec::H264;
        }
        drop(wanted);
        watched.retain(|id, _| targets.contains_key(id));
        for (id, target) in targets {
            let now = Instant::now();
            let it = watched.entry(id).or_insert_with(|| Watched {
                sent: Sent::new(settings.clone(), codec),
                pause: PAUSE,
                next: now,
            });
            if hurry {
                it.pause = PAUSE;
                it.next = it.next.min(now + PAUSE);
            }
            if it.next > now || shared.on_the_way.load(Ordering::Relaxed) >= MOST_ON_THE_WAY {
                continue;
            }
            let new = lens.take(&target);
            let update = new.and_then(|new| it.sent.next(new, now));
            it.pause = match update {
                Some(_) => PAUSE,
                None => (it.pause * 3 / 2).min(LONGEST_PAUSE),
            };
            it.next = now + it.pause;
            if let Some(update) = update {
                let picture = Picture {
                    frame,
                    size: update.size,
                    areas: update.areas,
                };
                frame = frame.wrapping_add(1);
                shared.on_the_way.fetch_add(1, Ordering::Relaxed);
                out.send(id, picture.write(&update.videos));
            }
        }
    }
}
