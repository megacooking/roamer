//! Plays sound with PulseAudio, which PipeWire also speaks. The
//! library is loaded when it is needed, because a computer without it only stays silent.

#![expect(unsafe_code, reason = "PulseAudio has a C library")]

use std::{
    ffi::{CStr, c_char, c_int, c_void},
    ptr::null,
    sync::OnceLock,
};

use libloading::Library;
use roamer_protocol::stream::SOUND_RATE;
use tracing::info;

use crate::speakers::BUFFER;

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
    fn play(&'static self) -> Option<Playing> {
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
        // Not `then_some`, which would drop one without a stream, and that ends the program.
        (!stream.is_null()).then(|| Playing {
            pulse: self,
            stream,
        })
    }
}

pub struct Playing {
    pulse: &'static Pulse,
    stream: *mut c_void,
}

impl Playing {
    /// Nothing if there is no PulseAudio or no sound server.
    pub fn start() -> Option<Self> {
        static PULSE: OnceLock<Option<Pulse>> = OnceLock::new();
        let load = || Pulse::load().inspect_err(|error| info!(%error, "there is no sound"));
        PULSE.get_or_init(|| load().ok()).as_ref()?.play()
    }

    /// Waits until the sound server takes it. Returns whether it did.
    pub fn write(&mut self, sound: &[u8]) -> bool {
        let (start, length) = (sound.as_ptr().cast(), sound.len());
        // SAFETY: the stream is there until `drop`, and the sound is only read.
        let done = unsafe { (self.pulse.write)(self.stream, start, length, std::ptr::null_mut()) };
        done >= 0
    }
}

impl Drop for Playing {
    fn drop(&mut self) {
        // SAFETY: nothing uses it any more.
        unsafe { (self.pulse.free)(self.stream) }
    }
}
