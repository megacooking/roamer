//! Video with the FFmpeg of the system, which is loaded when it is needed.
//!
//! Nothing of FFmpeg is there when this is built, so one program works with every
//! version below. Without any, `roamer` shows apps in another way.

#![expect(unsafe_code, reason = "FFmpeg is a C library")]

use std::{
    ffi::{CStr, c_char, c_int, c_void},
    ptr::null_mut,
    slice,
    sync::OnceLock,
};

use libloading::Library;
use roamer_protocol::video::Codec;
use tracing::{debug, info};

use crate::{
    decoders::Place,
    video::{Broken, Colors, Decode, Picture},
};

/// The numbers of libavcodec and of its libavutil, in FFmpeg 9 to 5. What follows is the
/// same in all of them. Another version may differ, so it is not tried.
const VERSIONS: [(u32, u32); 5] = [(63, 61), (62, 60), (61, 59), (60, 58), (59, 57)];
/// It may read so far past the end.
const PADDING: usize = 64;
const QUIET: c_int = -8;
/// As many as the host makes slices of a large picture.
const THREADS: &CStr = c"4";
/// 4:2:0 with a limited and with the full range.
const FORMATS: [c_int; 2] = [0, 12];
/// The same with mixed colors, which graphics cards have.
const MIXED: c_int = 23;
/// No picture is ready yet, which is `EAGAIN`.
const WAITS: c_int = -11;

/// The drivers for graphics cards: the number of the device and of its pictures.
const DRIVERS: [(c_int, c_int, &str); 2] = [
    // Intel and AMD. First, because a laptop with two cards then uses the one that is awake.
    (3, 44, "VAAPI"),
    // NVIDIA.
    (2, 117, "NVDEC"),
];

/// Where a context has two of its fields, in 64 bits. FFmpeg has no option for them.
struct Fields {
    choose: usize,
    device: usize,
}

const fn fields(version: u32) -> Fields {
    let (choose, device) = match version {
        59 => (152, 872),
        60 => (152, 864),
        _ => (192, 560),
    };
    Fields { choose, device }
}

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
            version: u32,
            $($name: unsafe extern "C" fn($($argument),*) $(-> $result)?,)*
        }

        impl Ffmpeg {
            /// # Safety
            ///
            /// The libraries must be of one of [`VERSIONS`].
            unsafe fn find(
                version: u32,
                codec: &Library,
                util: &Library,
            ) -> Result<Self, libloading::Error> {
                // SAFETY: the types are those in the headers of these versions.
                unsafe {
                    Ok(Self {
                        version,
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
type Device = *mut c_void;

functions! {
    codec avcodec_descriptor_get_by_name(*const c_char) -> *const c_int;
    codec avcodec_find_decoder(c_int) -> *const c_void;
    codec avcodec_find_decoder_by_name(*const c_char) -> *const c_void;
    codec avcodec_default_get_format(Context, *const c_int) -> c_int;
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
    util av_hwdevice_ctx_create(*mut Device, c_int, *const c_char, *mut c_void, c_int) -> c_int;
    util av_hwframe_transfer_data(*mut Frame, *const Frame, c_int) -> c_int;
    util av_buffer_ref(Device) -> Device;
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
        let found = unsafe { Ffmpeg::find(*codec, codecs, utils) };
        let ffmpeg = found.inspect_err(|error| debug!(%error, "cannot use FFmpeg"));
        let ffmpeg = ffmpeg.ok()?;
        info!(version = codec, "found libavcodec");
        // SAFETY: it takes any number.
        unsafe { (ffmpeg.av_log_set_level)(QUIET) };
        Some(ffmpeg)
    })
}

/// A graphics card that FFmpeg can use.
struct Card {
    device: Device,
    pictures: c_int,
    name: &'static str,
}

// SAFETY: FFmpeg lets any thread use a device.
unsafe impl Send for Card {}
// SAFETY: as above.
unsafe impl Sync for Card {}

/// The first one that there is. It stays open, because that takes a moment.
fn card(ffmpeg: &Ffmpeg) -> Option<&'static Card> {
    static CARD: OnceLock<Option<Card>> = OnceLock::new();
    let open = |(kind, pictures, name): &(c_int, c_int, &'static str)| {
        let mut device = null_mut();
        // SAFETY: only the device is written to.
        let done = unsafe {
            let first = std::ptr::null();
            (ffmpeg.av_hwdevice_ctx_create)(&raw mut device, *kind, first, null_mut(), 0)
        };
        debug!(name, done, "looked for a graphics card");
        (done >= 0 && !device.is_null()).then_some(Card {
            device,
            pictures: *pictures,
            name,
        })
    };
    let found = CARD.get_or_init(|| DRIVERS.iter().find_map(open));
    found.as_ref()
}

pub struct Decoder {
    ffmpeg: &'static Ffmpeg,
    codec: Codec,
    context: Context,
    packet: *mut Packet,
    frame: *mut Frame,
    /// A picture of the graphics card in the memory of the CPU.
    copy: *mut Frame,
    card: Option<&'static Card>,
}

impl Decoder {
    /// FFmpeg finds out the size on its own.
    pub fn new(codec: Codec, place: Place, _size: (u16, u16)) -> Option<Self> {
        let ffmpeg = ffmpeg()?;
        let card = match place {
            Place::Gpu => Some(card(ffmpeg)?),
            Place::Cpu => None,
        };
        let name = match codec {
            Codec::H264 => c"h264",
            Codec::Hevc => c"hevc",
            Codec::Av1 => c"av1",
        };
        // SAFETY: every pointer is checked before it is used, and `drop` frees them.
        unsafe {
            let decoder = if card.is_some() {
                (ffmpeg.avcodec_find_decoder_by_name)(name.as_ptr())
            } else {
                // For AV1, that is one of another library. The numbers of the codecs differ
                // between the versions, and are the first in their descriptions.
                let described = (ffmpeg.avcodec_descriptor_get_by_name)(name.as_ptr());
                (ffmpeg.avcodec_find_decoder)(*described.as_ref()?)
            };
            if decoder.is_null() {
                debug!(%codec, "this FFmpeg cannot decode it");
                return None;
            }
            let it = Self {
                ffmpeg,
                codec,
                context: (ffmpeg.avcodec_alloc_context3)(decoder),
                packet: (ffmpeg.av_packet_alloc)(),
                frame: (ffmpeg.av_frame_alloc)(),
                copy: (ffmpeg.av_frame_alloc)(),
                card,
            };
            let all = [
                it.context,
                it.packet.cast(),
                it.frame.cast(),
                it.copy.cast(),
            ];
            if all.iter().any(|it| it.is_null()) {
                return None;
            }
            // Threads for whole pictures would each hold one back. These share a picture, if
            // the host has made slices or tiles of it.
            it.set(c"thread_type", c"slice")?;
            it.set(c"threads", if card.is_some() { c"1" } else { THREADS })?;
            it.set(c"flags", c"low_delay")?;
            if let Some(card) = card {
                it.give(card)?;
            }
            let opened = (ffmpeg.avcodec_open2)(it.context, decoder, null_mut());
            (opened >= 0).then_some(it)
        }
    }

    fn set(&self, name: &CStr, value: &CStr) -> Option<()> {
        let (name, value) = (name.as_ptr(), value.as_ptr());
        // SAFETY: a context has options, and this only reads the texts.
        let done = unsafe { (self.ffmpeg.av_opt_set)(self.context, name, value, 0) };
        (done >= 0).then_some(())
    }

    /// Lets the context use a graphics card.
    fn give(&self, card: &Card) -> Option<()> {
        let fields = fields(self.ffmpeg.version);
        // SAFETY: the context is larger than that in all versions, and both fields are
        // pointers. If one does not have what a new context has there, the fields are
        // elsewhere, and nothing is written.
        unsafe {
            let choose = self.context.byte_add(fields.choose).cast::<*const c_void>();
            let device = self.context.byte_add(fields.device).cast::<Device>();
            let usual = self.ffmpeg.avcodec_default_get_format as *const c_void;
            if *choose != usual || !(*device).is_null() {
                debug!("this FFmpeg is not like the others of its version");
                return None;
            }
            *device = (self.ffmpeg.av_buffer_ref)(card.device);
            (!(*device).is_null()).then_some(())
        }
    }
}

impl Decode for Decoder {
    fn name(&self) -> String {
        match self.card {
            Some(card) => format!("{} on the graphics card, with {}", self.codec, card.name),
            None => format!("{} on the CPU", self.codec),
        }
    }

    fn decode(&mut self, data: &[u8]) -> Result<Option<Picture<'_>>, Broken> {
        let mut padded = Vec::with_capacity(data.len() + PADDING);
        padded.extend_from_slice(data);
        padded.resize(data.len() + PADDING, 0);
        let size = c_int::try_from(data.len()).map_err(|_| Broken)?;
        // SAFETY: the packet borrows the data only for the call, because FFmpeg copies
        // what has no owner. The picture lives until the next call, and `self` with it.
        unsafe {
            (*self.packet).data = padded.as_mut_ptr();
            (*self.packet).size = size;
            let sent = (self.ffmpeg.avcodec_send_packet)(self.context, self.packet);
            (*self.packet).data = null_mut();
            (*self.packet).size = 0;
            if sent < 0 {
                return Err(Broken);
            }
            match (self.ffmpeg.avcodec_receive_frame)(self.context, self.frame) {
                WAITS => return Ok(None),
                failed if failed < 0 => return Err(Broken),
                _ => {}
            }
            if let Some(card) = self.card {
                // If the driver does not take the video, FFmpeg goes on with the CPU, but
                // with only one thread.
                if (*self.frame).format != card.pictures {
                    return Err(Broken);
                }
                // The next one has the same size, so it goes to the same place.
                let copied = (self.ffmpeg.av_hwframe_transfer_data)(self.copy, self.frame, 0);
                if copied < 0 {
                    return Err(Broken);
                }
            }
            let frame = if self.card.is_some() {
                self.copy
            } else {
                self.frame
            };
            picture(&*frame).ok_or(Broken).map(Some)
        }
    }
}

/// # Safety
///
/// FFmpeg must have made the frame.
unsafe fn picture(frame: &Frame) -> Option<Picture<'_>> {
    let positive = |value: c_int| usize::try_from(value).ok();
    let (width, height) = (positive(frame.width)?, positive(frame.height)?);
    let plane = |at: usize, width: usize, height: usize| {
        let stride = positive(frame.linesize[at]).filter(|stride| *stride >= width)?;
        let start = Some(frame.data[at]).filter(|start| !start.is_null())?;
        // SAFETY: FFmpeg has made it with this many rows.
        Some((
            unsafe { slice::from_raw_parts(start, stride * height) },
            stride,
        ))
    };
    let half = (width.div_ceil(2), height.div_ceil(2));
    let colors = match frame.format {
        MIXED => Colors::Mixed(plane(1, 2 * half.0, half.1)?),
        format if FORMATS.contains(&format) => {
            Colors::Apart(plane(1, half.0, half.1)?, plane(2, half.0, half.1)?)
        }
        _ => return None,
    };
    Some(Picture {
        size: (width, height),
        brightness: plane(0, width, height)?,
        colors,
    })
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: they are ours, and it takes null.
        unsafe {
            (self.ffmpeg.av_frame_free)(&raw mut self.copy);
            (self.ffmpeg.av_frame_free)(&raw mut self.frame);
            (self.ffmpeg.av_packet_free)(&raw mut self.packet);
            (self.ffmpeg.avcodec_free_context)(&raw mut self.context);
        }
    }
}
