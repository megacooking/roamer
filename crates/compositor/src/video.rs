//! Video: everything for Roamer's own viewer, and what moves a lot for FreeRDP, which
//! takes only H.264.
//!
//! FFmpeg does the work, with the encoder of the GPU if there is one. This is
//! the only place that talks to it.
#![expect(unsafe_code, reason = "FFmpeg is a C library")]

use std::{
    ffi::{CStr, CString},
    fmt,
    os::fd::BorrowedFd,
    path::{Path, PathBuf},
    ptr::{self, NonNull},
    slice,
};

use anyhow::{Context, bail};
use clap::{ValueEnum, builder::PossibleValue};
use ffmpeg_sys_next as ff;
use rayon::{
    iter::{IndexedParallelIterator, ParallelIterator},
    slice::ParallelSliceMut,
};
use roamer_protocol::{
    stream::{Decodes, Video},
    video::{Codec, Coder, Outbox, Preset, Profile, RateControl, Settings, Switch},
};
use smithay::utils::{Logical, Rectangle, Size};
use tracing::{debug, info, warn};
use yuv::{
    BufferStoreMut, YuvBiPlanarImageMut, YuvConversionMode, YuvRange, YuvStandardMatrix,
    bgra_to_yuv_nv12,
};

use crate::{
    gpu::{Plane, Planes},
    pixels::{BYTES, Canvas},
};

/// Rows that one thread converts at a time.
const BAND: usize = 64;
/// Neither blue nor red.
const GRAY: u8 = 128;
/// Encoders of GPUs take no smaller pictures.
const MIN_SIZE: i32 = 160;
const MAX_SIZE: i32 = 4096;
/// A GPU encodes only a few videos at a time, so the CPU does those with fewer pixels.
const SMALL: i32 = 640 * 480;

/// A picture with as many rows is encoded in slices, or tiles, which the client can decode
/// at the same time. One core alone is hardly fast enough for a game in 1080p at 60 Hz.
/// FFmpeg cannot do that with HEVC.
const TALL: i32 = 720;
const SLICES: i32 = 4;
/// Intel has a rough first picture of HEVC with more kbit/s than about this.
const MOST_HEVC_VAAPI: u32 = 240_000;
/// How long a picture of a constant quality may go over the highest bitrate. It is just
/// enough for a whole window with text, which must look good from the first picture on.
const QUALITY_BUFFER: i64 = 200;

/// Calls a function of FFmpeg that returns a negative number if it fails.
macro_rules! check {
    ($what:literal, $call:expr) => {{
        // SAFETY: every caller passes pointers that are valid, or null where
        // FFmpeg allows that.
        let code = unsafe { $call };
        if code < 0 {
            bail!("{}: {}", $what, message(code));
        }
        code
    }};
}

fn message(code: i32) -> String {
    let mut text = [0; 128];
    // SAFETY: the length belongs to the array, and FFmpeg always ends the text.
    unsafe {
        ff::av_strerror(code, text.as_mut_ptr(), text.len());
        CStr::from_ptr(text.as_ptr()).to_string_lossy().into_owned()
    }
}

/// Something that FFmpeg made and has to free.
struct Owned<T: Free>(NonNull<T>);

trait Free {
    /// # Safety
    /// `it` must come from FFmpeg, and nobody may use it afterwards.
    unsafe fn free(it: *mut Self);
}

macro_rules! free {
    ($($type:ident with $function:ident),+) => {$(
        impl Free for ff::$type {
            unsafe fn free(mut it: *mut Self) {
                // SAFETY: the caller promises it.
                unsafe { ff::$function(&raw mut it) }
            }
        }
    )+};
}

free!(
    AVFrame with av_frame_free,
    AVPacket with av_packet_free,
    AVBufferRef with av_buffer_unref,
    AVCodecContext with avcodec_free_context
);

impl<T: Free> Owned<T> {
    /// `it` is new, or null if there was no memory for it.
    fn new(it: *mut T) -> anyhow::Result<Self> {
        NonNull::new(it).map(Self).context("FFmpeg has no memory")
    }

    fn ptr(&self) -> *mut T {
        self.0.as_ptr()
    }
}

impl<T: Free> Drop for Owned<T> {
    fn drop(&mut self) {
        // SAFETY: this is the only owner.
        unsafe { T::free(self.ptr()) }
    }
}

// SAFETY: FFmpeg lets any thread use these, one at a time.
unsafe impl<T: Free> Send for Owned<T> {}

/// What the host's owner can choose, in the order in which they are tried.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Choice {
    /// Intel and AMD GPUs
    Vaapi,
    /// NVIDIA GPUs
    Nvenc,
    /// The CPU
    X264,
}

/// An encoder that can be chosen.
pub struct Listed {
    pub name: PossibleValue,
    /// Whether it works here with the settings of the owner.
    pub works: anyhow::Result<()>,
    /// It does not, but it would without them.
    pub only_settings: bool,
    /// What it encodes here, if it works.
    pub codecs: Vec<Codec>,
}

pub fn list(gpu: Option<&Path>, settings: &Settings) -> Vec<Listed> {
    let usual = Settings::default();
    let look = |choice: &Choice| {
        let opened = Backend::open(*choice, gpu, settings);
        let only_settings =
            opened.is_err() && *settings != usual && Backend::open(*choice, gpu, &usual).is_ok();
        let codecs = opened.as_ref().map(|it| it.codecs(settings));
        Some(Listed {
            name: choice.to_possible_value()?,
            codecs: codecs.unwrap_or_default(),
            works: opened.map(drop),
            only_settings,
        })
    };
    Choice::value_variants().iter().filter_map(look).collect()
}

/// What encodes on this machine.
pub enum Backend {
    /// Intel and AMD.
    Vaapi {
        device: Device,
        /// Intel has a fast encoder with fewer features, and newer GPUs have only that.
        low_power: bool,
        /// Not every driver knows a constant quality with a highest bitrate.
        is_capped: bool,
    },
    Nvenc,
    Software,
}

pub struct Device(Owned<ff::AVBufferRef>);

impl fmt::Display for Backend {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Vaapi { .. } => "the GPU, with VAAPI",
            Self::Nvenc => "the GPU, with NVENC",
            Self::Software => "the CPU",
        })
    }
}

impl Backend {
    /// Fails if it cannot encode as the owner wants it.
    fn open(choice: Choice, gpu: Option<&Path>, settings: &Settings) -> anyhow::Result<Self> {
        // SAFETY: this only sets a number.
        unsafe { ff::av_log_set_level(ff::AV_LOG_QUIET) };
        let gpu = gpu.context("there is no GPU to use");
        match choice {
            Choice::Vaapi => {
                let path = gpu?;
                let open = |low_power, is_capped| {
                    let device = Device::open(path)?;
                    let it = Self::Vaapi {
                        device,
                        low_power,
                        is_capped,
                    };
                    it.tried(settings)
                };
                open(true, true)
                    .or_else(|_| open(false, true))
                    .or_else(|_| open(true, false))
                    .or_else(|_| open(false, false))
            }
            Choice::Nvenc => gpu.and_then(|_| Self::Nvenc.tried(settings)),
            Choice::X264 => Self::Software.tried(settings),
        }
    }

    fn tried(self, settings: &Settings) -> anyhow::Result<Self> {
        self.test(settings.codec.codec().unwrap_or(Codec::H264), settings)?;
        Ok(self)
    }

    /// Everything that it encodes with these settings, best first.
    fn codecs(&self, settings: &Settings) -> Vec<Codec> {
        let works = |codec: &Codec| {
            let tested = self.test(*codec, settings);
            tested
                .inspect_err(|error| debug!(%codec, "{self} does not encode this: {error:#}"))
                .is_ok()
        };
        self.order().iter().copied().filter(works).collect()
    }

    /// The codecs that an encoder may have, best first. That is measured with a game: HEVC
    /// takes a third fewer bits than H.264 with a GPU of Intel, and AV1 a quarter fewer with
    /// one of NVIDIA, where HEVC is a little behind AV1.
    fn order(&self) -> &'static [Codec] {
        match self {
            Self::Vaapi { .. } => &[Codec::Hevc, Codec::Av1, Codec::H264],
            Self::Nvenc => &[Codec::Av1, Codec::Hevc, Codec::H264],
            // Others are not fast enough for a game.
            Self::Software => &[Codec::H264],
        }
    }

    /// Fails if it cannot encode a picture.
    fn test(&self, codec: Codec, settings: &Settings) -> anyhow::Result<()> {
        let mut canvas = Canvas::default();
        let size = Size::from((320, 240));
        canvas.resize(size);
        let whole = Rectangle::from_size(size);
        let mut encoder = Encoder::new((self, codec), settings, 60, whole, size, Shows::Colors)?;
        encoder.encode(&canvas, &[whole])?;
        Ok(())
    }

    fn encoder(&self, codec: Codec) -> anyhow::Result<&'static CStr> {
        Ok(match (self, codec) {
            (Self::Vaapi { .. }, Codec::H264) => c"h264_vaapi",
            (Self::Vaapi { .. }, Codec::Hevc) => c"hevc_vaapi",
            (Self::Vaapi { .. }, Codec::Av1) => c"av1_vaapi",
            (Self::Nvenc, Codec::H264) => c"h264_nvenc",
            (Self::Nvenc, Codec::Hevc) => c"hevc_nvenc",
            (Self::Nvenc, Codec::Av1) => c"av1_nvenc",
            (Self::Software, Codec::H264) => c"libx264",
            (Self::Software, _) => bail!("only a GPU encodes {codec}"),
        })
    }

    /// The highest bitrate for a constant quality, if the encoder can keep to one.
    fn cap(&self, codec: Codec, settings: &Settings) -> Option<i64> {
        let can = match self {
            // Drivers do not agree on what the quality of AV1 means then.
            Self::Vaapi { is_capped, .. } => *is_capped && codec != Codec::Av1,
            Self::Nvenc => true,
            // Its first picture would look worse.
            Self::Software => false,
        };
        let is_wanted = settings.rate_control == RateControl::Quality;
        (can && is_wanted).then(|| i64::from(settings.max_bitrate) * 1000)
    }

    /// What this encoder calls the settings, and what makes one picture come out for each
    /// that goes in.
    fn options(
        &self,
        codec: Codec,
        settings: &Settings,
        height: i32,
    ) -> Vec<(&'static str, String)> {
        let mut options = Vec::new();
        let mut set = |name, value: &str| options.push((name, value.to_owned()));
        let speed = settings.preset.speed();
        let qp = settings.qp.to_string();
        let is_adaptive = match settings.adaptive_quantization {
            Switch::Automatic => None,
            Switch::Off => Some("0"),
            Switch::On => Some("1"),
        };
        match self {
            Self::Vaapi {
                low_power,
                is_capped,
                ..
            } => {
                set("low_power", if *low_power { "1" } else { "0" });
                set("async_depth", "1");
                match settings.rate_control {
                    RateControl::Quality => {
                        let is_capped = *is_capped && codec != Codec::Av1;
                        set("rc_mode", if is_capped { "QVBR" } else { "CQP" });
                        // `Encoder::new` sets it for AV1, which has no such option.
                        if codec != Codec::Av1 {
                            set("qp", &qp);
                        }
                    }
                    RateControl::Constant => set("rc_mode", "CBR"),
                    RateControl::Variable => set("rc_mode", "VBR"),
                }
                // For the others `Encoder::new` sets what this stands for.
                if let Some(speed) = speed.filter(|_| codec == Codec::H264) {
                    set("quality", &speed.to_string());
                }
            }
            Self::Nvenc => {
                set(
                    "preset",
                    &format!("p{}", speed.map_or(2, |speed| 8 - speed)),
                );
                set("tune", "ull");
                // B-frames then build only on older pictures, and hold nothing back. HEVC
                // fails with that.
                let holds = codec == Codec::Hevc && settings.b_frames > 0;
                set("zerolatency", if holds { "0" } else { "1" });
                // It looks ahead only if it may hold back that many pictures and 5 more.
                let delay = match settings.lookahead {
                    0 => 0,
                    lookahead => lookahead + settings.b_frames + 5,
                };
                set("delay", &delay.to_string());
                match settings.rate_control {
                    RateControl::Quality => {
                        set("rc", "vbr");
                        set("cq", &codec.quantizer(settings.qp, 63).to_string());
                    }
                    RateControl::Constant => set("rc", "cbr"),
                    RateControl::Variable => set("rc", "vbr"),
                }
                if let Some(is_adaptive) = is_adaptive {
                    set("spatial-aq", is_adaptive);
                }
                if codec == Codec::Av1 && height >= TALL {
                    set("tile-columns", &SLICES.to_string());
                }
                set("rc-lookahead", &settings.lookahead.to_string());
            }
            Self::Software => {
                set("preset", x264_preset(settings.preset));
                set("tune", "zerolatency");
                if settings.rate_control == RateControl::Quality {
                    set("qp", &qp);
                }
                if let Some(is_adaptive) = is_adaptive {
                    set("aq-mode", is_adaptive);
                }
                set("rc-lookahead", &settings.lookahead.to_string());
                // It would only add to the delay.
                set("b-pyramid", "none");
            }
        }
        match (settings.profile, self) {
            (Profile::Automatic, _) => {}
            (Profile::Baseline, Self::Vaapi { .. }) => set("profile", "constrained_baseline"),
            (Profile::Baseline, _) => set("profile", "baseline"),
            (Profile::Main, _) => set("profile", "main"),
            (Profile::High, _) => set("profile", "high"),
        }
        match settings.coder {
            Coder::Automatic => {}
            Coder::Cabac => set("coder", "cabac"),
            Coder::Cavlc => set("coder", "cavlc"),
        }
        options
    }
}

fn x264_preset(preset: Preset) -> &'static str {
    match preset {
        Preset::Slowest => "veryslow",
        Preset::Slower => "slower",
        Preset::Slow => "slow",
        Preset::Medium => "medium",
        Preset::Fast => "fast",
        Preset::Faster => "veryfast",
        Preset::Fastest | Preset::Automatic => "ultrafast",
    }
}

/// What encodes, and how the owner wants it.
pub struct Encoding {
    pub backend: Backend,
    pub settings: Settings,
    /// What the backend encodes with these settings, best first.
    codecs: Vec<Codec>,
    /// The one that the viewer gets. See [`Self::meet`].
    codec: Codec,
    /// The most pictures in a second. A bitrate counts for so many.
    pub rate: u32,
}

impl Encoding {
    /// Takes the chosen encoder, or else the best one that really works. One that works
    /// only without the codec or the settings of the owner is better than none.
    pub fn find(
        gpu: Option<&Path>,
        chosen: Option<Choice>,
        settings: &Settings,
        rate: u32,
    ) -> Option<Self> {
        let mut ways = vec![
            settings.clone(),
            settings.without_codec(),
            Settings::default(),
        ];
        ways.dedup();
        let ways = || ways.iter();
        let others = Choice::value_variants().iter();
        let others = ways().flat_map(|settings| others.clone().map(move |it| (*it, settings)));
        let chosen = chosen
            .into_iter()
            .flat_map(|it| ways().map(move |settings| (it, settings)));
        let is_wanted = chosen.clone().next();
        for (choice, with) in chosen.chain(others) {
            match Backend::open(choice, gpu, with) {
                Ok(backend) => {
                    let codecs = backend.codecs(with);
                    let names: Vec<_> = codecs.iter().map(|it| it.title()).collect();
                    info!("video is encoded by {backend}: {}", names.join(", "));
                    if with == settings {
                        info!(
                            settings = settings.to_argument(),
                            "the encoder takes them all"
                        );
                    } else if let Some(codec) = settings.codec.codec()
                        && with.codec != settings.codec
                    {
                        warn!("{codec} was chosen for video, but {backend} cannot do that here");
                    }
                    if with.without_codec() != settings.without_codec() {
                        warn!("the settings of the encoder do not work here, so they do not count");
                    }
                    return Some(Self {
                        backend,
                        settings: with.clone(),
                        codecs,
                        codec: Codec::H264,
                        rate,
                    });
                }
                Err(error) if Some((choice, with)) == is_wanted => {
                    warn!("{choice:?} was chosen for video, but does not work here: {error:#}");
                }
                Err(error) => debug!(?choice, "this encoder does not work here: {error:#}"),
            }
        }
        None
    }

    /// Always there, because this program is linked with it.
    pub fn on_cpu() -> Self {
        Self {
            backend: Backend::Software,
            settings: Settings::default(),
            codecs: vec![Codec::H264],
            codec: Codec::H264,
            // Only for a bitrate, and it has none.
            rate: 60,
        }
    }

    /// Decides which codec a new client gets. FreeRDP has no decoders to choose from.
    pub fn meet(&mut self, decoders: &[Decodes]) {
        let (codec, why) = self.codec_for(decoders);
        info!("the client gets {codec}, because {why}");
        self.codec = codec;
    }

    fn codec_for(&self, decoders: &[Decodes]) -> (Codec, &'static str) {
        let of_client = |codec: Codec| decoders.iter().find(|it| it.codec == codec);
        if let Some(wanted) = self.settings.codec.codec() {
            return if !self.codecs.contains(&wanted) {
                (Codec::H264, "what was chosen does not work here")
            } else if wanted == Codec::H264 || of_client(wanted).is_some() {
                (wanted, "it was chosen")
            } else {
                (Codec::H264, "the client cannot decode what was chosen")
            };
        }
        // Those that were as smooth as H.264 in dev/smooth. HEVC with NVENC takes a little
        // longer for each picture, and nobody has measured AV1 with VAAPI.
        let tried = match self.backend {
            Backend::Vaapi { .. } => &[Codec::Hevc][..],
            Backend::Nvenc => &[Codec::Av1],
            Backend::Software => &[],
        };
        let mut best = self.codecs.iter().filter(|it| tried.contains(it));
        let best = best.find(|it| of_client(**it).is_some_and(|it| it.is_smooth));
        match best {
            Some(codec) => (
                *codec,
                "it is the best one that both computers do fast enough",
            ),
            None => (
                Codec::H264,
                "nothing better is fast enough on both computers",
            ),
        }
    }

    /// The client has told that it does not work there.
    pub fn give_up(&mut self, codec: Codec) {
        if self.codec == codec && codec != Codec::H264 {
            warn!("the client cannot show {codec}, so it gets H.264");
            self.codec = Codec::H264;
        }
    }

    /// Gives up what may be the reason that something did not work. Returns false if
    /// nothing is left.
    pub fn simplify(&mut self) -> bool {
        if self.codec != Codec::H264 {
            warn!("{} does not work, so it is H.264 now", self.codec);
            self.codecs.retain(|it| *it != self.codec);
            self.codec = Codec::H264;
        } else if self.settings != Settings::default() {
            warn!("the settings of the encoder do not work, so they do not count any more");
            self.settings = Settings::default();
        } else if matches!(self.backend, Backend::Software) {
            return false;
        } else {
            warn!("{} does not encode any more, so the CPU does", self.backend);
            self.backend = Backend::Software;
        }
        true
    }
}

impl Device {
    fn open(path: &Path) -> anyhow::Result<Self> {
        let path = CString::new(path.to_str().context("a strange path")?)?;
        let mut device = ptr::null_mut();
        check!(
            "open the GPU",
            ff::av_hwdevice_ctx_create(
                &raw mut device,
                ff::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI,
                path.as_ptr(),
                ptr::null_mut(),
                0,
            )
        );
        Ok(Self(Owned::new(device)?))
    }

    /// Describes pictures in the memory of the GPU.
    fn pictures(&self, width: i32, height: i32) -> anyhow::Result<Owned<ff::AVBufferRef>> {
        // SAFETY: the device is valid as long as `self`.
        let frames = Owned::new(unsafe { ff::av_hwframe_ctx_alloc(self.0.ptr()) })?;
        // SAFETY: the data of this kind of buffer is an `AVHWFramesContext`.
        unsafe {
            let context = (*frames.ptr()).data.cast::<ff::AVHWFramesContext>();
            (*context).format = ff::AVPixelFormat::AV_PIX_FMT_VAAPI;
            (*context).sw_format = ff::AVPixelFormat::AV_PIX_FMT_NV12;
            (*context).width = width;
            (*context).height = height;
        }
        check!("make pictures", ff::av_hwframe_ctx_init(frames.ptr()));
        Ok(frames)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Shows {
    Colors,
    /// As the brightness.
    Opacity,
}

/// Encodes the pictures of one window, or of a part of it, which all have the same size.
pub struct Encoder {
    part: Rectangle<i32, Logical>,
    shows: Shows,
    codec: Owned<ff::AVCodecContext>,
    packet: Owned<ff::AVPacket>,
    /// In the memory of the CPU, as NV12.
    picture: Owned<ff::AVFrame>,
    /// Where to copy the picture to, if the encoder cannot read it.
    uploads: Option<Owned<ff::AVBufferRef>>,
    /// A picture of the encoder that the GPU can draw to.
    shared: Option<(Owned<ff::AVFrame>, Planes)>,
    compression: Codec,
    /// The first picture has come out.
    has_begun: bool,
    width: usize,
    height: usize,
    /// How many pictures went in.
    count: i64,
    outbox: Outbox,
}

/// Whether pictures of this size can be encoded.
pub fn fits(size: Size<i32, Logical>) -> bool {
    let range = MIN_SIZE..=MAX_SIZE;
    range.contains(&size.w) && range.contains(&size.h)
}

impl Encoder {
    /// Takes the one that suits such a video, or else another one.
    pub fn suitable(
        encoding: &Encoding,
        part: Rectangle<i32, Logical>,
        size: Size<i32, Logical>,
        shows: Shows,
    ) -> anyhow::Result<Self> {
        let Encoding {
            backend,
            settings,
            rate,
            codec,
            ..
        } = encoding;
        let settings = match shows {
            Shows::Colors => settings.clone(),
            // Loss is easy to see here, and most of the time nothing changes. But it has
            // to come as late as the colors.
            Shows::Opacity => Settings {
                b_frames: settings.b_frames,
                ..Settings::default()
            },
        };
        let is_for_cpu = shows == Shows::Opacity || size.w * size.h < SMALL;
        let with = |backend, codec, is_other: bool| {
            let mut settings = settings.clone();
            if is_other {
                // They have the names of the chosen encoder.
                settings.options.clear();
            }
            Self::new((backend, codec), &settings, *rate, part, size, shows)
        };
        let is_software = matches!(backend, Backend::Software);
        let on_cpu = || with(&Backend::Software, Codec::H264, !is_software);
        let on_gpu = || {
            with(backend, *codec, false).or_else(|error| {
                if *codec == Codec::H264 {
                    return Err(error);
                }
                debug!(
                    ?size,
                    "{backend} does not encode this as {codec}: {error:#}"
                );
                with(backend, Codec::H264, false)
            })
        };
        if is_for_cpu {
            on_cpu().or_else(|error| {
                debug!(?size, "the CPU does not encode this: {error:#}");
                on_gpu()
            })
        } else {
            on_gpu().or_else(|error| {
                debug!(?size, "{backend} does not encode this: {error:#}");
                on_cpu()
            })
        }
    }

    /// `size` is that of the video. It must be even, and no smaller than the part.
    pub fn new(
        (backend, compression): (&Backend, Codec),
        settings: &Settings,
        rate: u32,
        part: Rectangle<i32, Logical>,
        size: Size<i32, Logical>,
        shows: Shows,
    ) -> anyhow::Result<Self> {
        let (width, height) = (size.w, size.h);
        let mut settings = settings.for_codec(compression);
        let is_vaapi = matches!(backend, Backend::Vaapi { .. });
        if is_vaapi && compression == Codec::Hevc {
            settings.bitrate = settings.bitrate.min(MOST_HEVC_VAAPI);
            settings.max_bitrate = settings.max_bitrate.min(MOST_HEVC_VAAPI);
        }
        let options = backend.options(compression, &settings, height);
        // As FFmpeg has it for the limits of AV1.
        let quantizer = |qp| number(compression.quantizer(qp, 255));
        let name = backend.encoder(compression)?;
        // SAFETY: the name ends with a zero.
        let codec = unsafe { ff::avcodec_find_encoder_by_name(name.as_ptr()) };
        if codec.is_null() {
            bail!("FFmpeg has no {}", name.to_string_lossy());
        }
        // SAFETY: the codec exists.
        let context = Owned::new(unsafe { ff::avcodec_alloc_context3(codec) })?;
        let uploads = match backend {
            Backend::Vaapi { device, .. } => Some(device.pictures(width, height)?),
            Backend::Nvenc | Backend::Software => None,
        };
        // SAFETY: the context is new and only used here.
        unsafe {
            let context = &mut *context.ptr();
            context.width = width;
            context.height = height;
            let rate = number(rate);
            context.time_base = ff::AVRational { num: 1, den: rate };
            context.framerate = ff::AVRational { num: rate, den: 1 };
            context.pix_fmt = if uploads.is_some() {
                ff::AVPixelFormat::AV_PIX_FMT_VAAPI
            } else {
                ff::AVPixelFormat::AV_PIX_FMT_NV12
            };
            context.gop_size = match settings.keyframe_interval {
                0 => i32::from(i16::MAX),
                interval => number(interval),
            };
            if height >= TALL && compression == Codec::H264 {
                context.slices = SLICES;
            }
            context.max_b_frames = number(settings.b_frames);
            if settings.b_frames == 0 {
                context.flags |= ff::AV_CODEC_FLAG_LOW_DELAY.cast_signed();
            }
            if let Some((usual, most)) = settings.bitrates() {
                context.bit_rate = i64::from(usual) * 1000;
                context.rc_max_rate = i64::from(most) * 1000;
                context.rc_buffer_size = number(settings.buffer_for(most).saturating_mul(1000));
                let (best, worst) = settings.limits();
                if let Some(best) = best {
                    context.qmin = quantizer(best);
                }
                if let Some(worst) = worst {
                    context.qmax = quantizer(worst);
                }
            }
            if let Some(speed) = settings.preset.speed()
                && is_vaapi
            {
                context.compression_level = speed.into();
            }
            let is_quality = settings.rate_control == RateControl::Quality;
            if is_vaapi && is_quality && compression == Codec::Av1 {
                context.global_quality = quantizer(settings.qp);
            }
            if let Some(cap) = backend.cap(compression, &settings) {
                // NVENC would take this as the usual one.
                context.bit_rate = if uploads.is_some() { cap } else { 0 };
                context.rc_max_rate = cap;
                let buffer = i32::try_from(cap * QUALITY_BUFFER / 1000).unwrap_or(i32::MAX);
                context.rc_buffer_size = buffer;
                context.rc_initial_buffer_occupancy = buffer;
                if uploads.is_some() {
                    // Intel would look better than was asked for, with all bits that it gets.
                    context.qmin = number(settings.qp);
                }
            }
            if settings.references > 0 {
                context.refs = number(settings.references);
            }
            if settings.threads > 0 && matches!(backend, Backend::Software) {
                context.thread_count = number(settings.threads);
            }
            // What RDP says.
            context.color_range = ff::AVColorRange::AVCOL_RANGE_JPEG;
            context.colorspace = ff::AVColorSpace::AVCOL_SPC_BT709;
            context.color_primaries = ff::AVColorPrimaries::AVCOL_PRI_BT709;
            context.color_trc = ff::AVColorTransferCharacteristic::AVCOL_TRC_BT709;
            if let Some(uploads) = &uploads {
                context.hw_frames_ctx = ff::av_buffer_ref(uploads.ptr());
            }
        }
        for (name, value) in options {
            let (name, value) = (CString::new(name)?, CString::new(value)?);
            check!(
                "set an option",
                ff::av_opt_set((*context.ptr()).priv_data, name.as_ptr(), value.as_ptr(), 0)
            );
        }
        // Those of the owner come last, so they win.
        let own = settings.options.split_whitespace();
        for (name, value) in own.filter_map(|option| option.split_once('=')) {
            let set = || -> anyhow::Result<()> {
                let (name, value) = (CString::new(name)?, CString::new(value)?);
                check!(
                    "set it",
                    ff::av_opt_set(
                        context.ptr().cast(),
                        name.as_ptr(),
                        value.as_ptr(),
                        ff::AV_OPT_SEARCH_CHILDREN,
                    )
                );
                Ok(())
            };
            set().with_context(|| format!("the option {name}={value}"))?;
        }
        check!(
            "open the encoder",
            ff::avcodec_open2(context.ptr(), codec, ptr::null_mut())
        );
        // SAFETY: these take nothing.
        let (packet, picture) = unsafe {
            (
                Owned::new(ff::av_packet_alloc())?,
                Owned::new(ff::av_frame_alloc())?,
            )
        };
        // SAFETY: the frame is new and only used here.
        unsafe {
            let picture = &mut *picture.ptr();
            picture.format = ff::AVPixelFormat::AV_PIX_FMT_NV12 as i32;
            picture.width = width;
            picture.height = height;
        }
        check!("make a picture", ff::av_frame_get_buffer(picture.ptr(), 0));
        let mut it = Self {
            part,
            shows,
            codec: context,
            packet,
            picture,
            uploads,
            shared: None,
            compression,
            has_begun: false,
            width: usize::try_from(width)?,
            height: usize::try_from(height)?,
            count: 0,
            outbox: Outbox::default(),
        };
        // Otherwise anything could be beyond the part.
        let (lumas, colors, _) = it.planes()?;
        lumas.fill(0);
        colors.fill(GRAY);
        Ok(it)
    }

    /// How many pictures it has got and not given yet.
    pub fn held(&self) -> usize {
        self.outbox.held()
    }

    pub fn part(&self) -> Rectangle<i32, Logical> {
        self.part
    }

    /// Goes on with another part, if the video can stay as it is.
    pub fn takes(&mut self, part: Rectangle<i32, Logical>, size: Size<i32, Logical>) -> bool {
        let is_same = |ours: usize, new: i32| usize::try_from(new).is_ok_and(|new| new == ours);
        self.part = part;
        is_same(self.width, size.w) && is_same(self.height, size.h)
    }

    /// It has not got any picture.
    pub fn is_new(&self) -> bool {
        self.count == 0
    }

    /// Encodes the canvas. Only `damage` is new since the last time. Gives nothing if the
    /// encoder waits for more pictures.
    pub fn encode(
        &mut self,
        canvas: &Canvas,
        damage: &[Rectangle<i32, Logical>],
    ) -> anyhow::Result<Video<Vec<u8>>> {
        self.convert(canvas, damage)?;
        self.encode_picture()
    }

    /// Encodes the picture in the memory of the CPU after `write` has changed it. It gets
    /// the brightness and the colors as NV12, and how long their rows are.
    pub fn encode_with(
        &mut self,
        write: impl FnOnce(&mut [u8], &mut [u8], [usize; 2]) -> anyhow::Result<()>,
    ) -> anyhow::Result<Video<Vec<u8>>> {
        let (luma, colors, strides) = self.planes()?;
        write(luma, colors, strides)?;
        self.encode_picture()
    }

    fn encode_picture(&mut self) -> anyhow::Result<Video<Vec<u8>>> {
        let Some(uploads) = &self.uploads else {
            let picture = self.picture.ptr();
            return self.submit(picture);
        };
        // SAFETY: this takes nothing.
        let upload = Owned::new(unsafe { ff::av_frame_alloc() })?;
        check!(
            "get a picture of the GPU",
            ff::av_hwframe_get_buffer(uploads.ptr(), upload.ptr(), 0)
        );
        check!(
            "copy to the GPU",
            ff::av_hwframe_transfer_data(upload.ptr(), self.picture.ptr(), 0)
        );
        self.submit(upload.ptr())
    }

    /// Where the GPU can put a picture for [`Self::encode_shared`]. Fails if the
    /// encoder cannot read what the GPU draws.
    pub fn shared(&mut self) -> anyhow::Result<&mut Planes> {
        if self.keeps_pictures() {
            bail!("the encoder may still read the last picture");
        }
        let shared = match self.shared.take() {
            Some(shared) => shared,
            None => self.share()?,
        };
        Ok(&mut self.shared.insert(shared).1)
    }

    /// It cannot encode a picture before the next ones are there.
    fn keeps_pictures(&self) -> bool {
        // SAFETY: the context belongs to `self`.
        let most = unsafe { (*self.codec.ptr()).max_b_frames };
        // One that has given everything until now ignores that it could have B-frames,
        // as many GPUs do. After that, none waits for more pictures.
        self.held() > 0 || most > 0 && self.count <= i64::from(most)
    }

    pub fn is_shared(&self) -> bool {
        self.shared.is_some()
    }

    fn share(&self) -> anyhow::Result<(Owned<ff::AVFrame>, Planes)> {
        let uploads = self.uploads.as_ref().context("not an encoder of VAAPI")?;
        // SAFETY: these take nothing.
        let (picture, mapped) = unsafe {
            (
                Owned::new(ff::av_frame_alloc())?,
                Owned::new(ff::av_frame_alloc())?,
            )
        };
        check!(
            "get a picture of the GPU",
            ff::av_hwframe_get_buffer(uploads.ptr(), picture.ptr(), 0)
        );
        // SAFETY: the frame is new and only used here.
        unsafe { (*mapped.ptr()).format = ff::AVPixelFormat::AV_PIX_FMT_DRM_PRIME as i32 };
        check!(
            "share a picture of the GPU",
            ff::av_hwframe_map(
                mapped.ptr(),
                picture.ptr(),
                ff::AV_HWFRAME_MAP_WRITE as i32 | ff::AV_HWFRAME_MAP_DIRECT as i32,
            )
        );
        // SAFETY: a frame of this format has a descriptor, which lives as long.
        let layout = unsafe { &*(*mapped.ptr()).data[0].cast::<ff::AVDRMFrameDescriptor>() };
        if layout.nb_layers != 2 {
            bail!("a picture with {} layers", layout.nb_layers);
        }
        let plane = |layer: usize| -> anyhow::Result<Plane<'_>> {
            let plane = &layout.layers[layer].planes[0];
            let object = &layout.objects[usize::try_from(plane.object_index)?];
            Ok(Plane {
                // SAFETY: it is open as long as the mapped frame.
                memory: unsafe { BorrowedFd::borrow_raw(object.fd) },
                modifier: object.format_modifier,
                offset: u32::try_from(plane.offset)?,
                stride: u32::try_from(plane.pitch)?,
            })
        };
        let size = (i32::try_from(self.width)?, i32::try_from(self.height)?);
        let planes = Planes::new(size, &plane(0)?, &plane(1)?)?;
        Ok((picture, planes))
    }

    /// Encodes what the GPU has put into [`Self::shared`].
    pub fn encode_shared(&mut self) -> anyhow::Result<Video<Vec<u8>>> {
        let (picture, _) = self.shared.as_ref().context("nothing is shared")?;
        let picture = picture.ptr();
        self.submit(picture)
    }

    /// The brightness and the colors of the picture, and how long their rows are.
    fn planes(&mut self) -> anyhow::Result<(&mut [u8], &mut [u8], [usize; 2])> {
        check!(
            "write to a picture",
            ff::av_frame_make_writable(self.picture.ptr())
        );
        // SAFETY: nobody else has the picture, and FFmpeg has made it with these
        // strides and this many rows.
        unsafe {
            let picture = &*self.picture.ptr();
            let strides = [
                usize::try_from(picture.linesize[0])?,
                usize::try_from(picture.linesize[1])?,
            ];
            Ok((
                slice::from_raw_parts_mut(picture.data[0], strides[0] * self.height),
                slice::from_raw_parts_mut(picture.data[1], strides[1] * self.height / 2),
                strides,
            ))
        }
    }

    fn convert(
        &mut self,
        canvas: &Canvas,
        damage: &[Rectangle<i32, Logical>],
    ) -> anyhow::Result<()> {
        let (width, height, shows, part) = (self.width, self.height, self.shows, self.part);
        let positive = |value: i32| usize::try_from(value).unwrap_or(0);
        let (part_x, part_y) = (positive(part.loc.x), positive(part.loc.y));
        let damage: Vec<_> = damage
            .iter()
            .filter_map(|area| area.intersection(part))
            .map(|area| Rectangle::new(area.loc - part.loc, area.size))
            .collect();
        let (lumas, colors, strides) = self.planes()?;
        lumas
            .par_chunks_mut(strides[0] * BAND)
            .zip(colors.par_chunks_mut(strides[1] * BAND / 2))
            .enumerate()
            .for_each(|(band, (luma, color))| {
                let first = band * BAND;
                for area in &damage {
                    let edge = positive;
                    // Colors are shared, so this begins and ends at even places.
                    let left = edge(area.loc.x) & !1;
                    let right = ((edge(area.loc.x + area.size.w) + 1) & !1).min(width);
                    let top = (edge(area.loc.y) & !1).max(first);
                    let bottom = ((edge(area.loc.y + area.size.h) + 1) & !1).min(height);
                    let bottom = bottom.min(first + BAND);
                    if left >= right || top >= bottom {
                        continue;
                    }
                    let (from, stride) = canvas.from(part_x + left, part_y + top);
                    if shows == Shows::Opacity {
                        for row in 0..bottom - top {
                            let start = (top - first + row) * strides[0] + left;
                            let to = &mut luma[start..start + right - left];
                            let from = &from[row * stride * BYTES..];
                            for (to, from) in to.iter_mut().zip(from.as_chunks::<BYTES>().0) {
                                *to = from[3];
                            }
                        }
                        continue;
                    }
                    let luma = &mut luma[(top - first) * strides[0] + left..];
                    let color = &mut color[(top - first) / 2 * strides[1] + left..];
                    let size = (right - left, bottom - top);
                    convert((from, stride), (luma, color, strides), size);
                }
            });
        Ok(())
    }

    /// A picture of the video in which nothing is new.
    pub fn nothing(&self) -> Video<Vec<u8>> {
        self.video(Vec::new(), false)
    }

    fn video(&self, data: Vec<u8>, begins: bool) -> Video<Vec<u8>> {
        Video {
            codec: self.compression,
            begins,
            data,
        }
    }

    fn submit(&mut self, picture: *mut ff::AVFrame) -> anyhow::Result<Video<Vec<u8>>> {
        // SAFETY: the picture is one of ours. An encoder that changes their order needs
        // to know it.
        unsafe { (*picture).pts = self.count };
        self.count += 1;
        check!("encode", ff::avcodec_send_frame(self.codec.ptr(), picture));
        let mut made = Vec::new();
        loop {
            // SAFETY: both belong to `self`.
            let code = unsafe { ff::avcodec_receive_packet(self.codec.ptr(), self.packet.ptr()) };
            if code == ff::AVERROR(ff::EAGAIN) {
                let next = self.outbox.next(made);
                let begins = !self.has_begun && !next.is_empty();
                self.has_begun |= begins;
                return Ok(self.video(next, begins));
            }
            if code < 0 {
                bail!("encode: {}", message(code));
            }
            // SAFETY: the packet has this many bytes until it is reused.
            made.push(unsafe {
                let packet = &*self.packet.ptr();
                slice::from_raw_parts(packet.data, usize::try_from(packet.size)?).to_vec()
            });
        }
    }
}

fn number(value: u32) -> i32 {
    i32::try_from(value).unwrap_or(i32::MAX)
}

/// The GPU to use if nobody has chosen one: the first that has a driver.
pub fn first_gpu() -> Option<PathBuf> {
    let mut nodes: Vec<_> = std::fs::read_dir("/dev/dri")
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            let name = path.file_name().and_then(|name| name.to_str());
            name.is_some_and(|name| name.starts_with("renderD"))
        })
        .filter(|path| {
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(path)
                .is_ok()
        })
        .collect();
    nodes.sort();
    nodes.into_iter().next()
}

/// Converts an area of BGRA with even lengths. All slices begin at its corner.
fn convert(
    (from, stride): (&[u8], usize),
    (luma, color, strides): (&mut [u8], &mut [u8], [usize; 2]),
    (width, height): (usize, usize),
) {
    let is_whole = from.len() >= height * stride * BYTES
        && luma.len() >= height * strides[0]
        && color.len() >= height / 2 * strides[1];
    if is_whole {
        return convert_whole((from, stride), (luma, color, strides), (width, height));
    }
    // The converter leaves out a last row that ends with the area and not with its stride.
    let above = height - 2;
    convert_whole((from, stride), (luma, color, strides), (width, above));
    let mut last = vec![0; 2 * width * BYTES];
    for (row, to) in last.chunks_exact_mut(width * BYTES).enumerate() {
        let start = (above + row) * stride * BYTES;
        to.copy_from_slice(&from[start..start + width * BYTES]);
    }
    let (mut last_luma, mut last_color) = (vec![0; 2 * width], vec![0; width]);
    let to = (&mut last_luma[..], &mut last_color[..], [width; 2]);
    convert_whole((&last, width), to, (width, 2));
    for (row, from) in last_luma.chunks_exact(width).enumerate() {
        luma[(above + row) * strides[0]..][..width].copy_from_slice(from);
    }
    color[above / 2 * strides[1]..][..width].copy_from_slice(&last_color);
}

fn convert_whole(
    (from, stride): (&[u8], usize),
    (luma, color, strides): (&mut [u8], &mut [u8], [usize; 2]),
    (width, height): (usize, usize),
) {
    if height == 0 {
        return;
    }
    let short = |length: usize| u32::try_from(length).unwrap_or(0);
    let mut to = YuvBiPlanarImageMut {
        y_plane: BufferStoreMut::Borrowed(luma),
        y_stride: short(strides[0]),
        uv_plane: BufferStoreMut::Borrowed(color),
        uv_stride: short(strides[1]),
        width: short(width),
        height: short(height),
    };
    let converted = bgra_to_yuv_nv12(
        &mut to,
        from,
        short(stride * BYTES),
        YuvRange::Full,
        YuvStandardMatrix::Bt709,
        YuvConversionMode::Balanced,
    );
    debug_assert!(converted.is_ok(), "{converted:?}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_becomes_h264() {
        let usual = Settings::default();
        let found = Encoding::find(None, None, &usual, 60).expect("x264 works everywhere");
        let mut canvas = Canvas::default();
        // Both are odd.
        let size = Size::from((333, 201));
        canvas.resize(size);
        let whole = Rectangle::from_size(size);
        let even = Size::from((334, 202));
        let encoder = Encoder::new(
            (&found.backend, Codec::H264),
            &usual,
            60,
            whole,
            even,
            Shows::Colors,
        );
        let mut encoder = encoder.expect("an encoder");
        let first = encoder.encode(&canvas, &[whole]).expect("a picture");
        assert!(first.begins && first.codec == Codec::H264);
        assert_eq!(first.data[..4], [0, 0, 0, 1], "it begins with a start code");
        let small = Rectangle::new((101, 51).into(), (3, 3).into());
        let second = encoder.encode(&canvas, &[small]).expect("a picture");
        assert!(!second.begins && second.data.len() < first.data.len());
    }

    #[test]
    fn a_change_anywhere_reaches_the_encoder() {
        let size = Size::from((200, 130));
        let whole = Rectangle::from_size(size);
        let mut canvas = Canvas::default();
        canvas.resize(size);
        let make = || Encoder::suitable(&Encoding::on_cpu(), whole, size, Shows::Colors).unwrap();
        let mut encoder = make();
        encoder.convert(&canvas, &[whole]).unwrap();
        // It ends where a band does, and where the picture does.
        for area in [(10, 50, 6, 14), (10, 64, 6, 66), (190, 100, 10, 30)] {
            let (x, y, width, height) = area;
            let area = Rectangle::new((x, y).into(), (width, height).into());
            let length = usize::try_from(width * height).unwrap();
            canvas.write(area, &vec![200; length * BYTES]);
            encoder.convert(&canvas, &[area]).unwrap();
        }
        let mut expected = make();
        expected.convert(&canvas, &[whole]).unwrap();
        let (luma, colors, [stride, _]) = encoder.planes().unwrap();
        let (expected_luma, expected_colors, _) = expected.planes().unwrap();
        for (row, (is, should)) in luma
            .chunks(stride)
            .zip(expected_luma.chunks(stride))
            .enumerate()
        {
            assert_eq!(is[..200], should[..200], "row {row}");
        }
        for (is, should) in colors.chunks(stride).zip(expected_colors.chunks(stride)) {
            assert_eq!(is[..200], should[..200]);
        }
    }

    #[test]
    fn a_video_stays_while_its_size_does() {
        let encoding = Encoding::on_cpu();
        let part = |width: i32| Rectangle::from_size((width, 100).into());
        let size = Size::from((256, 192));
        let mut encoder = Encoder::suitable(&encoding, part(200), size, Shows::Opacity).unwrap();
        assert!(encoder.takes(part(256), size));
        assert_eq!(encoder.part(), part(256));
        assert!(!encoder.takes(part(257), (320, 192).into()));
    }

    #[test]
    fn a_choice_that_does_not_work_leaves_another() {
        let usual = Settings::default();
        let works = list(None, &usual).into_iter().map(|it| it.works.is_ok());
        assert_eq!(works.collect::<Vec<_>>(), [false, false, true]);
        let found = Encoding::find(None, Some(Choice::Nvenc), &usual, 60).unwrap();
        assert!(matches!(found.backend, Backend::Software));
    }

    fn with(changes: &[(&str, &str)]) -> Settings {
        let mut settings = Settings::default();
        for (name, value) in changes {
            let setting = roamer_protocol::video::settings().find(|it| it.name == *name);
            settings.set(setting.unwrap(), value).unwrap();
        }
        settings
    }

    #[test]
    fn settings_that_do_not_work_do_not_count() {
        let broken = with(&[("options", "no-such-option=1"), ("qp", "30")]);
        let [vaapi, _, x264] = &list(None, &broken)[..] else {
            panic!("another encoder")
        };
        assert!(x264.only_settings && !vaapi.only_settings);
        let problem = format!("{:#}", x264.works.as_ref().unwrap_err());
        let expected = "the option no-such-option=1: ";
        assert!(problem.starts_with(expected), "{problem}");
        let mut found = Encoding::find(None, None, &broken, 60).unwrap();
        assert_eq!(found.settings, Settings::default());
        // As if they had failed later.
        found.settings = broken;
        assert!(found.simplify());
        assert_eq!(found.settings, Settings::default());
        assert!(!found.simplify());
    }

    /// Everything that encodes here. Says what does not, because the CI has no GPU.
    fn all(gpu: Option<&Path>) -> Vec<(Backend, Codec)> {
        let usual = Settings::default();
        let mut all = Vec::new();
        for choice in Choice::value_variants() {
            let open = || Backend::open(*choice, gpu, &usual);
            match open() {
                Ok(backend) => {
                    let codecs = backend.codecs(&usual);
                    for codec in backend.order() {
                        if codecs.contains(codec) {
                            all.push((open().unwrap(), *codec));
                        } else {
                            println!("SKIPPED: {backend} has no {codec} here");
                        }
                    }
                }
                Err(error) => println!("SKIPPED: {choice:?} does not work here: {error:#}"),
            }
        }
        all
    }

    /// Decodes as the viewer does: each picture has to come out at once. Returns the
    /// brightness, row by row.
    struct Decoder(Owned<ff::AVCodecContext>);

    impl Decoder {
        fn new(codec: Codec) -> Self {
            let id = match codec {
                Codec::H264 => ff::AVCodecID::AV_CODEC_ID_H264,
                Codec::Hevc => ff::AVCodecID::AV_CODEC_ID_HEVC,
                Codec::Av1 => ff::AVCodecID::AV_CODEC_ID_AV1,
            };
            // SAFETY: these take nothing else, and the context is only used here.
            unsafe {
                let decoder = ff::avcodec_find_decoder(id);
                let context = Owned::new(ff::avcodec_alloc_context3(decoder)).unwrap();
                (*context.ptr()).flags |= ff::AV_CODEC_FLAG_LOW_DELAY.cast_signed();
                (*context.ptr()).thread_type = ff::FF_THREAD_SLICE;
                assert_eq!(
                    ff::avcodec_open2(context.ptr(), decoder, ptr::null_mut()),
                    0
                );
                Self(context)
            }
        }

        fn decode(&mut self, data: &[u8]) -> Vec<Vec<u8>> {
            // SAFETY: the packet gets a buffer of its own, and the picture has as many rows
            // as it says.
            unsafe {
                let packet = Owned::new(ff::av_packet_alloc()).unwrap();
                let length = i32::try_from(data.len()).unwrap();
                assert_eq!(ff::av_new_packet(packet.ptr(), length), 0);
                ptr::copy_nonoverlapping(data.as_ptr(), (*packet.ptr()).data, data.len());
                assert_eq!(ff::avcodec_send_packet(self.0.ptr(), packet.ptr()), 0);
                let picture = Owned::new(ff::av_frame_alloc()).unwrap();
                let code = ff::avcodec_receive_frame(self.0.ptr(), picture.ptr());
                assert_eq!(code, 0, "no picture came out: {}", message(code));
                let picture = &*picture.ptr();
                assert_eq!(picture.color_range, ff::AVColorRange::AVCOL_RANGE_JPEG);
                assert_eq!(picture.colorspace, ff::AVColorSpace::AVCOL_SPC_BT709);
                let row = |y: i32| {
                    let start = isize::try_from(y * picture.linesize[0]).unwrap();
                    let length = usize::try_from(picture.width).unwrap();
                    slice::from_raw_parts(picture.data[0].offset(start), length).to_vec()
                };
                (0..picture.height).map(row).collect()
            }
        }
    }

    #[test]
    fn a_decoder_gets_back_each_picture_at_once() {
        let gpu = first_gpu();
        for (backend, codec) in &all(gpu.as_deref()) {
            // The second one is encoded in slices or tiles.
            for size in [(640, 512), (1280, 768)].map(Size::from) {
                let whole = Rectangle::from_size(size);
                let usual = Settings::default();
                let encoder =
                    Encoder::new((backend, *codec), &usual, 60, whole, size, Shows::Colors);
                let mut encoder = encoder.unwrap();
                let mut decoder = Decoder::new(*codec);
                let mut canvas = Canvas::default();
                canvas.resize(size);
                for number in 0..5_i32 {
                    let area = Rectangle::new((number * 64, 64).into(), (64, 64).into());
                    canvas.write(area, &vec![200; 64 * 64 * BYTES]);
                    let video = encoder.encode(&canvas, &[area]).unwrap();
                    let rows = decoder.decode(&video.data);
                    let at = usize::try_from(number * 64 + 32).unwrap();
                    let (is, next) = (rows[96][at], rows[96][at + 64]);
                    let what = format!("{backend}, {codec}, {size:?}, {number}: {is} {next}");
                    assert!(is.abs_diff(200) < 6 && next < 6, "{what}");
                }
            }
        }
    }

    fn decodes(codec: Codec, is_smooth: bool) -> Decodes {
        Decodes {
            codec,
            on_gpu: is_smooth,
            is_smooth,
        }
    }

    #[test]
    fn a_client_gets_the_best_codec_that_it_shows_smoothly() {
        let mut encoding = Encoding::on_cpu();
        encoding.backend = Backend::Nvenc;
        encoding.codecs = vec![Codec::Av1, Codec::Hevc, Codec::H264];
        let (slow_av1, hevc) = (decodes(Codec::Av1, false), decodes(Codec::Hevc, true));
        let mut gets = |choice: &str, decoders: &[Decodes]| {
            encoding.settings = with(&[("codec", choice)]);
            encoding.meet(decoders);
            encoding.codec
        };
        // HEVC with NVENC is not as smooth.
        assert_eq!(gets("automatic", &[slow_av1, hevc]), Codec::H264);
        assert_eq!(gets("automatic", &[slow_av1]), Codec::H264);
        assert_eq!(gets("automatic", &[]), Codec::H264);
        assert_eq!(
            gets("automatic", &[decodes(Codec::Av1, true), hevc]),
            Codec::Av1
        );
        assert_eq!(gets("av1", &[slow_av1, hevc]), Codec::Av1);
        assert_eq!(gets("av1", &[hevc]), Codec::H264);
        assert_eq!(gets("h264", &[hevc]), Codec::H264);
        encoding.settings = with(&[("codec", "hevc")]);
        encoding.meet(&[hevc]);
        encoding.give_up(Codec::Av1);
        assert_eq!(encoding.codec, Codec::Hevc, "that was another one");
        encoding.give_up(Codec::Hevc);
        assert_eq!(encoding.codec, Codec::H264);
        encoding.meet(&[hevc]);
        assert!(encoding.simplify());
        assert_eq!(encoding.codec, Codec::H264);
        encoding.meet(&[hevc]);
        assert_eq!(encoding.codec, Codec::H264, "it did not work before");
    }

    #[test]
    fn a_codec_that_does_not_work_leaves_the_other_settings() {
        let settings = with(&[("codec", "hevc"), ("qp", "30")]);
        let listed = list(None, &settings).pop().unwrap();
        assert!(listed.only_settings && listed.codecs.is_empty());
        let problem = format!("{:#}", listed.works.unwrap_err());
        assert_eq!(problem, "only a GPU encodes HEVC");
        let found = Encoding::find(None, None, &settings, 60).unwrap();
        assert_eq!(found.settings, with(&[("qp", "30")]));
        assert_eq!(found.codecs, [Codec::H264]);
    }

    /// Encodes a moving picture in every way that there is. With a GPU, that one, too.
    #[test]
    fn every_setting_makes_a_video_and_delays_only_what_it_says() {
        let gpu = first_gpu();
        let size = Size::from((640, 512));
        let whole = Rectangle::from_size(size);
        let ways: [(&[(&str, &str)], usize); 12] = [
            (&[], 0),
            (&[("rate-control", "constant"), ("bitrate", "5000")], 0),
            (
                &[
                    ("rate-control", "variable"),
                    ("min-qp", "10"),
                    ("max-qp", "40"),
                ],
                0,
            ),
            (&[("preset", "slowest"), ("references", "4")], 0),
            (&[("preset", "medium"), ("keyframe-interval", "10")], 0),
            (&[("preset", "fastest"), ("threads", "4")], 0),
            (&[("profile", "baseline"), ("b-frames", "2")], 0),
            (&[("profile", "main"), ("coder", "cavlc")], 0),
            (&[("profile", "high"), ("coder", "cabac")], 0),
            (
                &[
                    ("rate-control", "variable"),
                    ("adaptive-quantization", "on"),
                ],
                0,
            ),
            (&[("b-frames", "2")], 2),
            (
                &[
                    ("rate-control", "variable"),
                    ("lookahead", "8"),
                    ("b-frames", "4"),
                ],
                17,
            ),
        ];
        for (backend, codec) in &all(gpu.as_deref()) {
            for (changes, most) in ways {
                let settings = with(changes);
                // Only H.264 has a baseline without B-frames.
                let b_frames = settings.for_codec(*codec).b_frames;
                let most = most.max(usize::try_from(b_frames).unwrap());
                let way = (backend, *codec);
                let encoder = Encoder::new(way, &settings, 60, whole, size, Shows::Colors);
                let mut encoder = encoder.unwrap_or_else(|error| {
                    panic!("{backend}, {codec} with {changes:?}: {error:#}");
                });
                let mut canvas = Canvas::default();
                canvas.resize(size);
                let mut sent = 0;
                for number in 0..40_u8 {
                    let area = Rectangle::new((i32::from(number) * 8, 64).into(), (64, 64).into());
                    canvas.write(area, &vec![number * 6; 64 * 64 * BYTES]);
                    let video = encoder.encode(&canvas, &[area]).unwrap_or_else(|error| {
                        panic!("{backend}, {codec}, {changes:?}, {number}: {error:#}")
                    });
                    if video.data.is_empty() {
                        assert!(!video.begins);
                        let what = format!("{backend}, {codec}, {changes:?}");
                        assert!(sent <= 1, "{what}: a gap at {number}");
                    } else {
                        assert_eq!((video.codec, video.begins), (*codec, sent == 0));
                        if *codec != Codec::Av1 {
                            assert_eq!(video.data[..3], [0, 0, 0]);
                        }
                        sent += 1;
                    }
                }
                println!("{backend}, {codec}, {changes:?}: holds {}", encoder.held());
                assert!(encoder.held() <= most, "{backend}, {codec}, {changes:?}");
            }
        }
    }

    #[test]
    fn a_bitrate_is_kept() {
        let gpu = first_gpu();
        let size = Size::from((640, 512));
        let whole = Rectangle::from_size(size);
        let settings = with(&[("rate-control", "constant"), ("bitrate", "4000")]);
        let mut noise = 1_u32;
        let mut next = || {
            noise ^= noise << 13;
            noise ^= noise >> 17;
            noise ^= noise << 5;
            noise.to_le_bytes()[0] / 4
        };
        let length = usize::try_from(size.w * size.h).unwrap() * BYTES;
        // No encoder remembers so many by itself.
        let pictures = [(); 8].map(|()| (0..length).map(|_| next()).collect::<Vec<_>>());
        for (backend, codec) in all(gpu.as_deref()) {
            for rate in [60, 120] {
                let way = (&backend, codec);
                let encoder = Encoder::new(way, &settings, rate, whole, size, Shows::Colors);
                let mut encoder = encoder.unwrap();
                let mut canvas = Canvas::default();
                canvas.resize(size);
                let mut bytes = 0;
                // Two seconds, of which the first begins with a whole picture.
                for number in 0..2 * rate {
                    canvas.write(whole, &pictures[usize::try_from(number % 8).unwrap()]);
                    let video = encoder.encode(&canvas, &[whole]).unwrap();
                    bytes += if number < rate { 0 } else { video.data.len() };
                }
                let kbit = bytes * 8 / 1000;
                println!("{backend}, {codec}, {rate} pictures: {kbit} kbit in a second");
                assert!(
                    (2000..5000).contains(&kbit),
                    "{backend}, {codec}, {rate}: {kbit}"
                );
            }
        }
    }

    /// With small squares, as the grass and the leaves of a game. A part of them changes.
    #[test]
    fn a_gpu_keeps_a_constant_quality_below_the_highest_bitrate() {
        let gpu = first_gpu();
        let size = Size::from((640, 512));
        let whole = Rectangle::from_size(size);
        let mut noise = 1_u32;
        let mut square = || {
            noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            noise.to_le_bytes()[3] / 2
        };
        let mut squares: Vec<_> = (0..80 * 64).map(|_| square()).collect();
        let pictures = [(); 180].map(|()| {
            for changed in squares.iter_mut().step_by(4) {
                *changed = square();
            }
            squares.rotate_left(1);
            squares.clone()
        });
        let paint = |squares: &[u8]| {
            let pixels = (0..512 * 640).map(|at| squares[at / 640 / 8 * 80 + at % 640 / 8]);
            pixels.flat_map(|it| [it, it, it, 255]).collect::<Vec<_>>()
        };
        for (backend, codec) in all(gpu.as_deref()) {
            let kbit = |most: &str| {
                let settings = with(&[("max-bitrate", most)]);
                backend.cap(codec, &settings)?;
                let way = (&backend, codec);
                let encoder = Encoder::new(way, &settings, 60, whole, size, Shows::Colors);
                let mut encoder = encoder.unwrap();
                let mut canvas = Canvas::default();
                canvas.resize(size);
                let mut bytes = 0;
                for (number, squares) in pictures.iter().enumerate() {
                    canvas.write(whole, &paint(squares));
                    let video = encoder.encode(&canvas, &[whole]).unwrap();
                    bytes += if number < 60 { 0 } else { video.data.len() };
                }
                Some(bytes * 8 / 1000 / 2)
            };
            let Some(free) = kbit("500000") else { continue };
            let most = free / 3;
            let kept = kbit(&most.to_string()).unwrap();
            println!("{backend}, {codec}: {free} kbit in a second, and {kept} with at most {most}");
            assert!(kept < most * 6 / 5, "{backend}, {codec}: {kept} of {most}");
        }
    }
}
