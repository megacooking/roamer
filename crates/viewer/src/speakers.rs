//! Plays the sound of the session with PulseAudio, which PipeWire also speaks. The
//! library is loaded when it is needed, because a computer without it only stays silent.

#![expect(unsafe_code, reason = "PulseAudio has a C library")]

use std::{
    ffi::{CStr, c_char, c_int, c_void},
    ptr::null,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc::{Receiver, Sender, channel},
    },
    thread,
    time::Duration,
};

use libloading::Library;
use roamer_protocol::stream::SOUND_RATE;
use tracing::{debug, info};

/// Of a second, in bytes.
const fn bytes(milliseconds: u32) -> u32 {
    SOUND_RATE * 4 / 1000 * milliseconds
}

/// What the sound server keeps, so that it never runs dry.
const BUFFER: u32 = bytes(40);
/// More than this waiting for the sound server would only come late.
const MAX_WAITING: usize = bytes(150) as usize;
/// How long to leave a sound server alone that does not answer.
const REST: Duration = Duration::from_secs(5);
const PLAYBACK: c_int = 1;
const S16LE: c_int = 3;

#[repr(C)]
struct SampleSpec {
    format: c_int,
    rate: u32,
    channels: u8,
}

#[repr(C)]
struct BufferAttributes {
    maxlength: u32,
    tlength: u32,
    prebuf: u32,
    minreq: u32,
    fragsize: u32,
}

type New = unsafe extern "C" fn(
    *const c_char,
    *const c_char,
    c_int,
    *const c_char,
    *const c_char,
    *const SampleSpec,
    *const c_void,
    *const BufferAttributes,
    *mut c_int,
) -> *mut c_void;
type Write = unsafe extern "C" fn(*mut c_void, *const c_void, usize, *mut c_int) -> c_int;
type Free = unsafe extern "C" fn(*mut c_void);

struct Pulse {
    new: New,
    write: Write,
    free: Free,
}

impl Pulse {
    fn load() -> Result<Self, libloading::Error> {
        // SAFETY: the types are those in `pulse/simple.h`, which never change.
        unsafe {
            let library: &Library = Box::leak(Box::new(Library::new("libpulse-simple.so.0")?));
            Ok(Self {
                new: *library.get("pa_simple_new")?,
                write: *library.get("pa_simple_write")?,
                free: *library.get("pa_simple_free")?,
            })
        }
    }

    /// Nothing if there is no sound server.
    fn play(&self) -> Option<Playing<'_>> {
        let format = SampleSpec {
            format: S16LE,
            rate: SOUND_RATE,
            channels: 2,
        };
        let buffer = BufferAttributes {
            maxlength: u32::MAX,
            tlength: BUFFER,
            prebuf: u32::MAX,
            minreq: u32::MAX,
            fragsize: u32::MAX,
        };
        let name = |name: &CStr| name.as_ptr();
        // SAFETY: it copies what the pointers lead to, and takes null for the rest.
        let stream = unsafe {
            (self.new)(
                null(),
                name(c"Roamer"),
                PLAYBACK,
                null(),
                name(c"Apps of another computer"),
                &raw const format,
                null(),
                &raw const buffer,
                std::ptr::null_mut(),
            )
        };
        (!stream.is_null()).then_some(Playing {
            pulse: self,
            stream,
        })
    }
}

struct Playing<'a> {
    pulse: &'a Pulse,
    stream: *mut c_void,
}

impl Playing<'_> {
    /// Waits until the sound server takes it. Returns whether it did.
    fn write(&self, sound: &[u8]) -> bool {
        let (start, length) = (sound.as_ptr().cast(), sound.len());
        // SAFETY: the stream is there until `drop`, and the sound is only read.
        let done = unsafe { (self.pulse.write)(self.stream, start, length, std::ptr::null_mut()) };
        done >= 0
    }
}

impl Drop for Playing<'_> {
    fn drop(&mut self) {
        // SAFETY: nothing uses it any more.
        unsafe { (self.pulse.free)(self.stream) }
    }
}

pub struct Speakers {
    sound: Sender<Vec<u8>>,
    waiting: Arc<AtomicUsize>,
}

impl Speakers {
    pub fn new() -> Self {
        let (sound, incoming) = channel();
        let waiting = Arc::new(AtomicUsize::new(0));
        let left = waiting.clone();
        let spawned = thread::Builder::new()
            .name("sound".to_owned())
            .spawn(move || match Pulse::load() {
                Ok(pulse) => play(&pulse, &incoming, &left),
                Err(error) => info!(%error, "there is no sound"),
            });
        if let Err(error) = spawned {
            info!(%error, "there is no sound");
        }
        Self { sound, waiting }
    }

    pub fn play(&self, sound: Vec<u8>) {
        let waiting = self.waiting.load(Ordering::Relaxed);
        if waiting > 0 && waiting + sound.len() > MAX_WAITING {
            return debug!("the sound server is too slow");
        }
        self.waiting.fetch_add(sound.len(), Ordering::Relaxed);
        let _ = self.sound.send(sound);
    }
}

fn play(pulse: &Pulse, incoming: &Receiver<Vec<u8>>, waiting: &AtomicUsize) {
    let mut playing = None;
    for sound in incoming {
        if playing.is_none() {
            playing = pulse.play();
        }
        if !playing.as_ref().is_some_and(|it| it.write(&sound)) {
            debug!("the sound server does not answer");
            playing = None;
            thread::sleep(REST);
        }
        waiting.fetch_sub(sound.len(), Ordering::Relaxed);
    }
}
