//! Makes pictures on a thread of its own.
//!
//! That takes up to a refresh of the screen. On the thread of the windows, the mouse would
//! have to wait for it, and a game that gets the mouse unevenly turns in jumps.

use std::{
    collections::HashMap,
    io,
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, Sender, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};

use roamer_protocol::{
    stream::{Area, Picture},
    video::Codec,
};
use tracing::warn;

use crate::contents::{Canvas, Contents};

enum Work {
    Picture(u32, Vec<u8>, Instant),
    Forget(u32),
}

/// A picture that can be drawn.
pub struct Made {
    pub window: u32,
    pub frame: u32,
    pub arrived: Instant,
    /// From when it arrived until the work on it began.
    pub waited: Duration,
    pub took: Duration,
    pub size: (usize, usize),
    pub canvas: Arc<Mutex<Canvas>>,
    /// The areas that are new.
    pub new: Vec<Area>,
    /// See [`Contents::renew`].
    pub renew: Option<Option<Codec>>,
}

pub struct Decoding {
    work: Sender<Work>,
    made: Receiver<Made>,
    /// Says that the last one is drawn. The canvas stays as it is until then.
    drawn: SyncSender<()>,
}

impl Decoding {
    /// `wake` is called when there is a picture.
    pub fn new(wake: impl Fn() + Send + 'static) -> io::Result<Self> {
        let (work, to_do) = mpsc::channel();
        let (to_us, made) = mpsc::channel();
        let (drawn, is_drawn) = mpsc::sync_channel(1);
        let run = move || {
            let mut windows = HashMap::new();
            // It ends with the program.
            while let Ok(work) = to_do.recv() {
                let made = match work {
                    Work::Forget(window) => {
                        windows.remove(&window);
                        continue;
                    }
                    Work::Picture(window, message, arrived) => {
                        make(&mut windows, window, &message, arrived)
                    }
                };
                let Some(made) = made else { continue };
                if to_us.send(made).is_err() {
                    return;
                }
                wake();
                if is_drawn.recv().is_err() {
                    return;
                }
            }
        };
        thread::Builder::new().name("decodes".into()).spawn(run)?;
        Ok(Self { work, made, drawn })
    }

    /// Takes a message with a picture for a window.
    pub fn take(&self, window: u32, message: Vec<u8>, arrived: Instant) {
        let _ = self.work.send(Work::Picture(window, message, arrived));
    }

    pub fn forget(&self, window: u32) {
        let _ = self.work.send(Work::Forget(window));
    }

    /// The next picture. It goes on with the one after that when [`Self::drawn`] is called.
    pub fn made(&self) -> Option<Made> {
        self.made.try_recv().ok()
    }

    pub fn drawn(&self) {
        let _ = self.drawn.try_send(());
    }
}

fn make(
    windows: &mut HashMap<u32, Contents>,
    window: u32,
    message: &[u8],
    arrived: Instant,
) -> Option<Made> {
    let Some((picture, videos)) = Picture::read(message) else {
        warn!(window, "a picture is broken");
        return None;
    };
    let began = Instant::now();
    let contents = windows.entry(window).or_default();
    let new = contents.take(&picture, &videos);
    Some(Made {
        window,
        frame: picture.frame,
        arrived,
        waited: began - arrived,
        took: began.elapsed(),
        size: contents.size,
        canvas: contents.canvas.clone(),
        renew: contents.renew.take(),
        new,
    })
}
