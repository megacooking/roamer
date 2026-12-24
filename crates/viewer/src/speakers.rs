//! Plays the sound of the session.

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc::{Receiver, Sender, channel},
    },
    thread,
    time::Duration,
};

use roamer_protocol::stream::SOUND_RATE;
use tracing::{debug, info};

use crate::desktop::Playing;

/// Of a second, in bytes.
const fn bytes(milliseconds: u32) -> u32 {
    SOUND_RATE * 4 / 1000 * milliseconds
}

/// What the system keeps, so that it never runs dry.
pub const BUFFER: u32 = bytes(40);
/// More than this waiting for the system would only come late.
const MAX_WAITING: usize = bytes(150) as usize;
/// How long to leave a system alone that does not play.
const REST: Duration = Duration::from_secs(5);

/// The thread starts with the first sound.
#[derive(Default)]
pub struct Speakers(Option<(Sender<Vec<u8>>, Arc<AtomicUsize>)>);

impl Speakers {
    pub fn play(&mut self, sound: Vec<u8>) {
        let (to_play, waiting) = self.0.get_or_insert_with(start);
        let late = waiting.load(Ordering::Relaxed);
        if late > 0 && late + sound.len() > MAX_WAITING {
            return debug!("the sound of this system is too slow");
        }
        waiting.fetch_add(sound.len(), Ordering::Relaxed);
        let _ = to_play.send(sound);
    }
}

fn start() -> (Sender<Vec<u8>>, Arc<AtomicUsize>) {
    let (to_play, incoming) = channel();
    let waiting = Arc::new(AtomicUsize::new(0));
    let left = waiting.clone();
    let spawned = thread::Builder::new()
        .name("sound".to_owned())
        .spawn(move || play(&incoming, &left));
    if let Err(error) = spawned {
        info!(%error, "there is no sound");
    }
    (to_play, waiting)
}

fn play(incoming: &Receiver<Vec<u8>>, waiting: &AtomicUsize) {
    let mut playing: Option<Playing> = None;
    for sound in incoming {
        if playing.is_none() {
            playing = Playing::start();
        }
        if !playing.as_mut().is_some_and(|it| it.write(&sound)) {
            debug!("this system does not play");
            playing = None;
            thread::sleep(REST);
        }
        waiting.fetch_sub(sound.len(), Ordering::Relaxed);
    }
}
