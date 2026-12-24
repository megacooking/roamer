//! H.264 with the FFmpeg of the system, which is loaded when it is needed.
//!
//! Nothing of FFmpeg is there when this is built, so one program works with every
//! version below, and also without any. The host then sends no video.

#![expect(unsafe_code, reason = "FFmpeg is a C library")]

use std::{
    ffi::{CStr, c_char, c_int, c_void},
    ptr::null_mut,
    slice,
    sync::OnceLock,
};

use libloading::Library;
use tracing::{debug, info};

/// The numbers of libavcodec and of its libavutil, in FFmpeg 9 to 5. What follows is the
/// same in all of them. Another version may differ, so it is not tried.
const VERSIONS: [(u32, u32); 5] = [(63, 61), (62, 60), (61, 59), (60, 58), (59, 57)];
const H264: c_int = 27;
/// It may read so far past the end.
const PADDING: usize = 64;
const QUIET: c_int = -8;
/// 4:2:0 with a limited and with the full range.
const FORMATS: [c_int; 2] = [0, 12];

/// Only the beginning. FFmpeg makes them itself, so the rest does not matter.
#[repr(C)]
struct Packet {
    buffer: *mut c_void,
    presented: i64,
    decoded: i64,
    data: *mut u8,
    size: c_int,
}

/// Only the beginning.
#[repr(C)]
struct Frame {
    data: [*mut u8; 8],
    linesize: [c_int; 8],
    extended_data: *mut *mut u8,
    width: c_int,
    height: c_int,
    samples: c_int,
    format: c_int,
}

/// Declares the functions and how to find them.
macro_rules! functions {
    ($($library:ident $name:ident($($argument:ty),*) $(-> $result:ty)?;)*) => {
        struct Ffmpeg {
            $($name: unsafe extern "C" fn($($argument),*) $(-> $result)?,)*
        }

        impl Ffmpeg {
            /// # Safety
            ///
            /// The libraries must be of one of [`VERSIONS`].
            unsafe fn find(codec: &Library, util: &Library) -> Result<Self, libloading::Error> {
                // SAFETY: the types are those in the headers of these versions.
                unsafe {
                    Ok(Self {
                        $($name: *$library(codec, util).get(stringify!($name))?,)*
                    })
                }
            }
        }
    };
}

fn codec<'a>(codec: &'a Library, _: &'a Library) -> &'a Library {
    codec
}

fn util<'a>(_: &'a Library, util: &'a Library) -> &'a Library {
    util
}

type Context = *mut c_void;

functions! {
    codec avcodec_find_decoder(c_int) -> *const c_void;
    codec avcodec_alloc_context3(*const c_void) -> Context;
    codec avcodec_open2(Context, *const c_void, *mut *mut c_void) -> c_int;
    codec avcodec_send_packet(Context, *const Packet) -> c_int;
    codec avcodec_receive_frame(Context, *mut Frame) -> c_int;
    codec avcodec_free_context(*mut Context);
    codec av_packet_alloc() -> *mut Packet;
    codec av_packet_free(*mut *mut Packet);
    util av_frame_alloc() -> *mut Frame;
    util av_frame_free(*mut *mut Frame);
    util av_opt_set(*mut c_void, *const c_char, *const c_char, c_int) -> c_int;
    util av_log_set_level(c_int);
}

/// Nothing if there is no FFmpeg that can be used.
fn ffmpeg() -> Option<&'static Ffmpeg> {
    static FFMPEG: OnceLock<Option<Ffmpeg>> = OnceLock::new();
    FFMPEG.get_or_init(load).as_ref()
}

fn load() -> Option<Ffmpeg> {
    VERSIONS.iter().find_map(|(codec, util)| {
        // SAFETY: loading them runs only what FFmpeg does by itself.
        let open = |name: String| unsafe { Library::new(&name) };
        // It never goes away, because it may have started threads.
        let open = |name: String| Some(&*Box::leak(Box::new(open(name).ok()?)));
        let codecs = open(format!("libavcodec.so.{codec}"))?;
        let utils = open(format!("libavutil.so.{util}"))?;
        // SAFETY: these are the versions that belong together.
        let found = unsafe { Ffmpeg::find(codecs, utils) };
        let ffmpeg = found.inspect_err(|error| debug!(%error, "cannot use FFmpeg"));
        let ffmpeg = ffmpeg.ok()?;
        info!(version = codec, "found libavcodec");
        // SAFETY: it takes any number.
        unsafe { (ffmpeg.av_log_set_level)(QUIET) };
        Some(ffmpeg)
    })
}

/// Whether there can be a decoder.
pub fn is_there() -> bool {
    Decoder::new().is_some()
}

pub struct Decoder {
    ffmpeg: &'static Ffmpeg,
    context: Context,
    packet: *mut Packet,
    frame: *mut Frame,
}

pub struct Picture<'a> {
    pub size: (usize, usize),
    /// Brightness, blue and red, each with the length of a row.
    pub planes: [(&'a [u8], usize); 3],
}

impl Decoder {
    pub fn new() -> Option<Self> {
        let ffmpeg = ffmpeg()?;
        // SAFETY: every pointer is checked before it is used, and `drop` frees them.
        unsafe {
            let codec = (ffmpeg.avcodec_find_decoder)(H264);
            if codec.is_null() {
                debug!("this FFmpeg has no H.264");
                return None;
            }
            let it = Self {
                ffmpeg,
                context: (ffmpeg.avcodec_alloc_context3)(codec),
                packet: (ffmpeg.av_packet_alloc)(),
                frame: (ffmpeg.av_frame_alloc)(),
            };
            if it.context.is_null() || it.packet.is_null() || it.frame.is_null() {
                return None;
            }
            // More threads would each hold back a picture.
            it.set(c"threads", c"1")?;
            it.set(c"flags", c"low_delay")?;
            let opened = (ffmpeg.avcodec_open2)(it.context, codec, null_mut());
            (opened >= 0).then_some(it)
        }
    }

    fn set(&self, name: &CStr, value: &CStr) -> Option<()> {
        let (name, value) = (name.as_ptr(), value.as_ptr());
        // SAFETY: a context has options, and this only reads the texts.
        let done = unsafe { (self.ffmpeg.av_opt_set)(self.context, name, value, 0) };
        (done >= 0).then_some(())
    }

    /// Gives nothing if the data is broken.
    pub fn decode(&mut self, data: &[u8]) -> Option<Picture<'_>> {
        let mut padded = Vec::with_capacity(data.len() + PADDING);
        padded.extend_from_slice(data);
        padded.resize(data.len() + PADDING, 0);
        let size = c_int::try_from(data.len()).ok()?;
        // SAFETY: the packet borrows the data only for the call, because FFmpeg copies
        // what has no owner. The picture lives until the next call, and `self` with it.
        unsafe {
            (*self.packet).data = padded.as_mut_ptr();
            (*self.packet).size = size;
            let sent = (self.ffmpeg.avcodec_send_packet)(self.context, self.packet);
            (*self.packet).data = null_mut();
            (*self.packet).size = 0;
            if sent < 0 || (self.ffmpeg.avcodec_receive_frame)(self.context, self.frame) < 0 {
                return None;
            }
            let frame = &*self.frame;
            if !FORMATS.contains(&frame.format) {
                return None;
            }
            let positive = |value: c_int| usize::try_from(value).ok();
            let (width, height) = (positive(frame.width)?, positive(frame.height)?);
            let plane = |at: usize, width: usize, height: usize| {
                let stride = positive(frame.linesize[at]).filter(|stride| *stride >= width)?;
                let start = Some(frame.data[at]).filter(|start| !start.is_null())?;
                Some((slice::from_raw_parts(start, stride * height), stride))
            };
            let half = (width.div_ceil(2), height.div_ceil(2));
            Some(Picture {
                size: (width, height),
                planes: [
                    plane(0, width, height)?,
                    plane(1, half.0, half.1)?,
                    plane(2, half.0, half.1)?,
                ],
            })
        }
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: they are ours, and it takes null.
        unsafe {
            (self.ffmpeg.av_frame_free)(&raw mut self.frame);
            (self.ffmpeg.av_packet_free)(&raw mut self.packet);
            (self.ffmpeg.avcodec_free_context)(&raw mut self.context);
        }
    }
}
