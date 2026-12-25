//! Video with Media Foundation, which comes with Windows.
//!
//! H.264 is always there. The decoders for HEVC and AV1 are extensions from the Microsoft
//! Store, which many computers have from their maker.
//!
//! The editions of Windows with an N in their name lack it, until somebody installs the
//! Media Feature Pack. So its library is loaded when it is needed, and without it there
//! is no video.

#![expect(unsafe_code, reason = "Media Foundation is made of COM objects")]

use std::{
    ffi::c_void,
    mem::ManuallyDrop,
    ptr::{self, null_mut},
    sync::OnceLock,
    thread,
    time::{Duration, Instant},
};

use libloading::Library;
use roamer_protocol::video::{Codec, Coder, Outbox, Profile, RateControl, Settings, WORST};
use tracing::{debug, info, warn};
use windows::{
    Win32::{
        Foundation::{E_ABORT, HMODULE},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_HARDWARE,
            Direct3D10::ID3D10Multithread,
            Direct3D11::{
                D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice,
                ID3D11Device,
            },
        },
        Media::MediaFoundation::{
            CLSID_MSH264DecoderMFT, CLSID_MSH264EncoderMFT, CODECAPI_AVEncCommonBufferSize,
            CODECAPI_AVEncCommonMaxBitRate, CODECAPI_AVEncCommonMeanBitRate,
            CODECAPI_AVEncCommonQualityVsSpeed, CODECAPI_AVEncCommonRateControlMode,
            CODECAPI_AVEncH264CABACEnable, CODECAPI_AVEncMPVDefaultBPictureCount,
            CODECAPI_AVEncMPVGOPSize, CODECAPI_AVEncNumWorkerThreads, CODECAPI_AVEncVideoEncodeQP,
            CODECAPI_AVEncVideoMaxNumRefFrame, CODECAPI_AVEncVideoMaxQP, CODECAPI_AVEncVideoMinQP,
            CODECAPI_AVLowLatencyMode, ICodecAPI, IMFActivate, IMFDXGIBuffer, IMFDXGIDeviceManager,
            IMFMediaBuffer, IMFMediaEventGenerator, IMFMediaType, IMFSample, IMFTransform,
            METransformHaveOutput, METransformNeedInput, MF_E_NO_EVENTS_AVAILABLE,
            MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_EVENT_FLAG_NO_WAIT,
            MF_EVENT_TYPE, MF_LOW_LATENCY, MF_MT_AVG_BITRATE, MF_MT_DEFAULT_STRIDE,
            MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
            MF_MT_MPEG2_PROFILE, MF_MT_SUBTYPE, MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_YUV_MATRIX,
            MF_SA_D3D11_AWARE, MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION, MFMediaType_Video,
            MFNominalRange_0_255, MFSTARTUP_LITE, MFT_CATEGORY_VIDEO_DECODER,
            MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG, MFT_ENUM_FLAG_HARDWARE,
            MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT, MFT_MESSAGE_COMMAND_DRAIN,
            MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
            MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER,
            MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MFVideoFormat_AV1,
            MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_NV12,
            MFVideoInterlace_Progressive, MFVideoTransferMatrix_BT709,
            eAVEncAV1VProfile_Main_420_8, eAVEncCommonRateControlMode_CBR,
            eAVEncCommonRateControlMode_PeakConstrainedVBR, eAVEncCommonRateControlMode_Quality,
            eAVEncH264VProfile_Base, eAVEncH264VProfile_High, eAVEncH264VProfile_Main,
            eAVEncH265VProfile_Main_420_8,
        },
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
                CoTaskMemFree,
            },
            Variant::VARIANT,
        },
    },
    core::{Error, GUID, HRESULT, Interface, Result},
};

type Make = unsafe extern "system" fn(*mut *mut c_void) -> HRESULT;
type MakeBuffer = unsafe extern "system" fn(u32, *mut *mut c_void) -> HRESULT;
type Startup = unsafe extern "system" fn(u32, u32) -> HRESULT;

type MakeManager = unsafe extern "system" fn(*mut u32, *mut *mut c_void) -> HRESULT;
type Enumerate = unsafe extern "system" fn(
    GUID,
    MFT_ENUM_FLAG,
    *const MFT_REGISTER_TYPE_INFO,
    *const MFT_REGISTER_TYPE_INFO,
    *mut *mut Option<IMFActivate>,
    *mut u32,
) -> HRESULT;

struct Platform {
    media_type: Make,
    sample: Make,
    buffer: MakeBuffer,
    manager: MakeManager,
    enumerate: Enumerate,
}

impl Platform {
    /// What this Windows has for a codec, best first.
    fn find(&self, category: GUID, flags: MFT_ENUM_FLAG, codec: Codec) -> Vec<IMFActivate> {
        let video = |format: GUID| MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: format,
        };
        let (coded, plain) = (video(format_of(codec)), video(MFVideoFormat_NV12));
        let (from, to) = if category == MFT_CATEGORY_VIDEO_DECODER {
            (coded, plain)
        } else {
            (plain, coded)
        };
        let flags = MFT_ENUM_FLAG(flags.0 | MFT_ENUM_FLAG_SORTANDFILTER.0);
        let (mut list, mut count) = (null_mut(), 0);
        // SAFETY: the pointers live long enough. If it works, the list has so many entries,
        // and both they and the list are ours. Each entry is taken once.
        unsafe {
            let found = (self.enumerate)(category, flags, &from, &to, &mut list, &mut count);
            if let Err(error) = found.ok() {
                info!(%error, %codec, "could not look for it");
                return Vec::new();
            }
            let entries = (0..count as usize).filter_map(|at| ptr::read(list.add(at)));
            let entries = entries.collect();
            CoTaskMemFree(Some(list.cast()));
            entries
        }
    }
}

fn format_of(codec: Codec) -> GUID {
    match codec {
        Codec::H264 => MFVideoFormat_H264,
        Codec::Hevc => MFVideoFormat_HEVC,
        Codec::Av1 => MFVideoFormat_AV1,
    }
}

/// Nothing if this Windows has no Media Foundation.
fn platform() -> Option<&'static Platform> {
    static PLATFORM: OnceLock<Option<Platform>> = OnceLock::new();
    PLATFORM
        .get_or_init(|| {
            // SAFETY: the types are those in `mfapi.h`, and the library is a part of
            // Windows. It never goes away, because it may have started threads.
            unsafe {
                let library = Library::new("mfplat.dll");
                let library = library.inspect_err(|error| info!(%error, "there is no video"));
                let library = Box::leak(Box::new(library.ok()?));
                let startup: Startup = *library.get("MFStartup").ok()?;
                startup(MF_VERSION, MFSTARTUP_LITE).ok().ok()?;
                Some(Platform {
                    media_type: *library.get("MFCreateMediaType").ok()?,
                    sample: *library.get("MFCreateSample").ok()?,
                    buffer: *library.get("MFCreateMemoryBuffer").ok()?,
                    manager: *library.get("MFCreateDXGIDeviceManager").ok()?,
                    enumerate: *library.get("MFTEnumEx").ok()?,
                })
            }
        })
        .as_ref()
}

/// # Safety
///
/// `make` has to write an object of the type `T`.
unsafe fn made<T: Interface>(make: impl FnOnce(*mut *mut c_void) -> HRESULT) -> Result<T> {
    let mut it = null_mut();
    make(&mut it).ok()?;
    if it.is_null() {
        return Err(Error::empty());
    }
    // SAFETY: the caller promises it, and the object now belongs to us.
    Ok(unsafe { T::from_raw(it) })
}

/// Two numbers in one, as Media Foundation has sizes and rates.
fn pair(first: u32, second: u32) -> u64 {
    u64::from(first) << 32 | u64::from(second)
}

/// Any thread may say this more than once. If it has said something else before, COM is
/// ready, too.
fn use_com() {
    // SAFETY: takes no pointers.
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
}

struct Card(IMFDXGIDeviceManager);

// SAFETY: the manager is made for use by several threads, and its device is protected.
unsafe impl Send for Card {}
// SAFETY: as above.
unsafe impl Sync for Card {}

/// The graphics card. One device is enough for all videos.
fn card(platform: &Platform) -> Option<&'static Card> {
    static CARD: OnceLock<Option<Card>> = OnceLock::new();
    // SAFETY: the pointers live long enough, and the manager is of this type.
    let open = || unsafe {
        let mut device = None;
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )?;
        let device: ID3D11Device = device.ok_or_else(Error::empty)?;
        // The decoder and the copy of its pictures both use it.
        let _ = device
            .cast::<ID3D10Multithread>()?
            .SetMultithreadProtected(true);
        let mut token = 0;
        let manager: IMFDXGIDeviceManager = made(|it| (platform.manager)(&mut token, it))?;
        manager.ResetDevice(&device, token)?;
        Result::Ok(Card(manager))
    };
    let found = CARD.get_or_init(|| {
        let card = open();
        card.inspect_err(|error| info!(%error, "no graphics card decodes video"))
            .ok()
    });
    found.as_ref()
}

/// What a transform of a graphics card says. Without its word, it takes and gives nothing.
struct Events {
    it: IMFMediaEventGenerator,
    /// How many pictures it wants, and how many videos it has.
    wants: u32,
    has: u32,
    /// How many pictures it has got whose videos have not come yet.
    owes: u32,
}

/// A graphics card needs a few milliseconds for a picture. When it begins, it may sleep.
const PATIENCE: Duration = Duration::from_secs(1);

impl Events {
    fn wait(&mut self, is_enough: impl Fn(&Self) -> bool) -> Result<()> {
        let end = Instant::now() + PATIENCE;
        while !is_enough(self) {
            // SAFETY: takes no pointers.
            let event = unsafe { self.it.GetEvent(MF_EVENT_FLAG_NO_WAIT) };
            match event {
                // SAFETY: the event is there.
                Ok(event) => match MF_EVENT_TYPE(unsafe { event.GetType()? } as i32) {
                    kind if kind == METransformNeedInput => self.wants += 1,
                    kind if kind == METransformHaveOutput => self.has += 1,
                    _ => {}
                },
                Err(error) if error.code() != MF_E_NO_EVENTS_AVAILABLE => return Err(error),
                Err(_) if Instant::now() > end => return Err(E_ABORT.into()),
                Err(_) => thread::sleep(Duration::from_micros(300)),
            }
        }
        Ok(())
    }
}

/// A decoder or an encoder.
struct Transform {
    platform: &'static Platform,
    it: IMFTransform,
    /// Only for one of a graphics card.
    events: Option<Events>,
    /// In units of 100 ns. It only has to grow.
    time: i64,
    /// From one picture to the next.
    step: i64,
}

/// In a second.
const UNITS: i64 = 10_000_000;

impl Transform {
    fn new(class: &GUID) -> Option<Self> {
        let platform = platform()?;
        use_com();
        // SAFETY: the class makes objects of this type.
        let it = unsafe { CoCreateInstance(class, None, CLSCTX_INPROC_SERVER) };
        let it = it.inspect_err(|error| info!(%error, "there is no video"));
        Some(Self::from(platform, it.ok()?))
    }

    fn from(platform: &'static Platform, it: IMFTransform) -> Self {
        Self {
            platform,
            it,
            events: None,
            time: 0,
            step: UNITS / 60,
        }
    }

    /// One of a graphics card. It stays locked until somebody says that he knows of events.
    fn with_events(platform: &'static Platform, it: IMFTransform) -> Result<Self> {
        // SAFETY: the pointers live long enough.
        unsafe {
            it.GetAttributes()?
                .SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?
        };
        let events = Events {
            it: it.cast()?,
            wants: 0,
            has: 0,
            owes: 0,
        };
        Ok(Self {
            events: Some(events),
            ..Self::from(platform, it)
        })
    }

    fn media_type(&self, format: &GUID) -> Result<IMFMediaType> {
        // SAFETY: it makes a media type, and the pointers live long enough.
        unsafe {
            let it: IMFMediaType = made(|it| (self.platform.media_type)(it))?;
            it.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            it.SetGUID(&MF_MT_SUBTYPE, format)?;
            Ok(it)
        }
    }

    fn begin(&self) -> Result<()> {
        // SAFETY: these messages have no parameter.
        unsafe {
            self.it
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            self.it
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
        }
    }

    fn sample(&self, size: u32) -> Result<(IMFSample, IMFMediaBuffer)> {
        // SAFETY: they make objects of these types.
        unsafe {
            let sample: IMFSample = made(|it| (self.platform.sample)(it))?;
            let buffer: IMFMediaBuffer = made(|it| (self.platform.buffer)(size, it))?;
            sample.AddBuffer(&buffer)?;
            Ok((sample, buffer))
        }
    }

    fn put(&mut self, data: &[u8]) -> Result<()> {
        let size = u32::try_from(data.len()).map_err(|_| Error::empty())?;
        let (sample, buffer) = self.sample(size)?;
        if let Some(events) = &mut self.events {
            events.wait(|it| it.wants > 0)?;
            events.wants -= 1;
            events.owes += 1;
        }
        // SAFETY: the buffer has room for all of the data.
        unsafe {
            let mut start = null_mut();
            buffer.Lock(&mut start, None, None)?;
            ptr::copy_nonoverlapping(data.as_ptr(), start, data.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(size)?;
            sample.SetSampleTime(self.time)?;
            sample.SetSampleDuration(self.step)?;
            self.time += self.step;
            self.it.ProcessInput(0, &sample, 0)
        }
    }

    /// Takes one result, if there is one.
    fn take(&mut self) -> Result<Vec<u8>> {
        self.take_from(false)
    }

    /// If it has to come from the graphics card, anything else is an error.
    fn take_from(&mut self, needs_card: bool) -> Result<Vec<u8>> {
        if let Some(events) = &mut self.events {
            if events.owes == 0 {
                return Err(MF_E_TRANSFORM_NEED_MORE_INPUT.into());
            }
            events.wait(|it| it.has > 0)?;
            events.has -= 1;
            events.owes -= 1;
        }
        // SAFETY: the structures are filled as the documentation says. What the
        // transform puts into them is taken out again and dropped.
        unsafe {
            let info = self.it.GetOutputStreamInfo(0)?;
            let brings_its_own = info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;
            let ours = if brings_its_own {
                None
            } else {
                Some(self.sample(info.cbSize)?.0)
            };
            let mut output = [MFT_OUTPUT_DATA_BUFFER {
                pSample: ManuallyDrop::new(ours),
                ..MFT_OUTPUT_DATA_BUFFER::default()
            }];
            let mut status = 0;
            let done = self.it.ProcessOutput(0, &mut output, &mut status);
            let [output] = output;
            drop(ManuallyDrop::into_inner(output.pEvents));
            let sample = ManuallyDrop::into_inner(output.pSample);
            done?;
            let sample = sample.ok_or_else(Error::empty)?;
            if needs_card {
                // Without a driver for it, the decoder goes on without the graphics card.
                sample.GetBufferByIndex(0)?.cast::<IMFDXGIBuffer>()?;
            }
            // For a picture of the graphics card, locking this copies it, without any
            // space after the rows.
            let buffer = sample.ConvertToContiguousBuffer()?;
            let (mut start, mut length) = (null_mut(), 0);
            buffer.Lock(&mut start, None, Some(&mut length))?;
            let data = std::slice::from_raw_parts(start, length as usize).to_vec();
            buffer.Unlock()?;
            Ok(data)
        }
    }
}

/// 4:2:0 with the full range. Blue and red take turns.
pub struct Picture<'a> {
    pub size: (usize, usize),
    /// The brightness, and then the colors.
    pub planes: [&'a [u8]; 2],
    /// The length of a row in both.
    pub stride: usize,
}

/// The data is broken, or the decoder is.
#[derive(Debug)]
pub struct Broken;

pub struct Decoder {
    transform: Transform,
    codec: Codec,
    on_gpu: bool,
    size: (usize, usize),
    stride: usize,
    last: Vec<u8>,
}

impl Decoder {
    /// The size is that of the video. Not all decoders find it out.
    pub fn new(codec: Codec, on_gpu: bool, size: (u16, u16)) -> Option<Self> {
        use_com();
        let make = |transform: Option<Transform>| {
            let mut it = Self {
                transform: transform?,
                codec,
                on_gpu,
                size: (0, 0),
                stride: 0,
                last: Vec::new(),
            };
            let ready = it.prepare(size);
            ready
                .inspect_err(|error| info!(%error, %codec, on_gpu, "there is no decoder"))
                .ok()?;
            Some(it)
        };
        if codec == Codec::H264 {
            return make(Transform::new(&CLSID_MSH264DecoderMFT));
        }
        let platform = platform()?;
        // Those of Windows also use the graphics card in this way.
        let found = platform.find(MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG_SYNCMFT, codec);
        if found.is_empty() {
            info!(%codec, "Windows lacks the extension that decodes it");
        }
        // SAFETY: the entries make transforms.
        let mut found = found
            .iter()
            .filter_map(|it| unsafe { it.ActivateObject() }.ok());
        found.find_map(|it| make(Some(Transform::from(platform, it))))
    }

    fn prepare(&mut self, size: (u16, u16)) -> Result<()> {
        let transform = &self.transform;
        // SAFETY: the pointers live long enough, and the message takes the manager.
        unsafe {
            let attributes = transform.it.GetAttributes()?;
            // Otherwise it holds pictures back.
            attributes.SetUINT32(&MF_LOW_LATENCY, 1)?;
            if self.on_gpu {
                attributes
                    .GetUINT32(&MF_SA_D3D11_AWARE)
                    .ok()
                    .filter(|knows| *knows != 0)
                    .ok_or_else(Error::empty)?;
                let card = card(transform.platform).ok_or_else(Error::empty)?;
                let manager = card.0.as_raw() as usize;
                transform
                    .it
                    .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager)?;
            }
            let input = transform.media_type(&format_of(self.codec))?;
            if self.codec != Codec::H264 {
                input.SetUINT64(&MF_MT_FRAME_SIZE, pair(size.0.into(), size.1.into()))?;
            }
            transform.it.SetInputType(0, &input, 0)?;
        }
        self.choose_output()?;
        self.transform.begin()
    }

    /// Takes the format that the converter for colors knows. The size is known only
    /// with the first picture.
    fn choose_output(&mut self) -> Result<()> {
        let it = &self.transform.it;
        // SAFETY: the pointers live long enough.
        unsafe {
            for number in 0.. {
                let offered = it.GetOutputAvailableType(0, number)?;
                if offered.GetGUID(&MF_MT_SUBTYPE)? != MFVideoFormat_NV12 {
                    continue;
                }
                it.SetOutputType(0, &offered, 0)?;
                let size = offered.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or_default();
                self.size = ((size >> 32) as usize, size as u32 as usize);
                let stride = offered.GetUINT32(&MF_MT_DEFAULT_STRIDE);
                self.stride = stride.map_or(self.size.0, |stride| stride as usize);
                debug!(size = ?self.size, self.stride, "the video begins");
                return Ok(());
            }
        }
        Err(Error::empty())
    }

    /// Gives nothing if it waits for more.
    pub fn decode(&mut self, data: &[u8]) -> std::result::Result<Option<Picture<'_>>, Broken> {
        let broken = |error: Error| {
            debug!(%error, "the video is broken");
            Broken
        };
        self.transform.put(data).map_err(broken)?;
        let mut is_new = false;
        loop {
            match self.transform.take_from(self.on_gpu) {
                // If there are several, only the last one counts.
                Ok(data) => (self.last, is_new) = (data, true),
                Err(error) if error.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                Err(error) if error.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    self.choose_output().map_err(broken)?;
                }
                Err(error) => return Err(broken(error)),
            }
        }
        let (width, height) = self.size;
        let brightness = self.stride * height;
        let is_whole = self.stride >= width && self.last.len() >= brightness + brightness / 2;
        if !is_new {
            return Ok(None);
        }
        if !is_whole || brightness == 0 {
            return Err(Broken);
        }
        let (first, second) = self.last.split_at(brightness);
        Ok(Some(Picture {
            size: self.size,
            planes: [first, second],
            stride: self.stride,
        }))
    }
}

/// So many bits for each pixel are enough to look good. It counts only for an encoder
/// that does not know a constant quality.
const BITS: f64 = 0.12;
/// The encoder of Windows for H.264 takes no lower one.
const LOWEST_QP: u32 = 16;
/// Only a client that has lost something needs a whole picture again, and it gets a new
/// encoder.
const NEVER: u32 = 0x7FFF_FFFF;
/// An encoder that holds back more pictures than this has to give them.
const MOST_HELD: usize = 16;

pub struct Encoder {
    codec: Codec,
    size: (u32, u32),
    rate: u32,
    settings: Settings,
    /// Nothing if the last one takes no more.
    transform: Option<Transform>,
    outbox: Outbox,
}

impl Encoder {
    /// Both lengths must be even. Windows encodes H.264, and a graphics card the others.
    pub fn new(codec: Codec, size: (u32, u32), rate: u32, settings: &Settings) -> Option<Self> {
        let mut it = Self {
            codec,
            size,
            rate,
            settings: settings.for_codec(codec),
            transform: None,
            outbox: Outbox::default(),
        };
        if codec != Codec::H264 {
            // With B-frames, nobody could tell a late video from one that never comes.
            it.settings.b_frames = 0;
        }
        it.transform = it.begin();
        if it.transform.is_none() && it.settings != Settings::default() {
            warn!("the settings of the encoder do not work here, so they do not count");
            it.settings = Settings::default();
            it.transform = it.begin();
        }
        it.transform.is_some().then_some(it)
    }

    pub fn codec(&self) -> Codec {
        self.codec
    }

    /// How many pictures it has got and not given yet.
    pub fn held(&self) -> usize {
        self.outbox.held()
    }

    /// What Media Foundation calls the settings. `worst` is the QP of the least quality.
    fn options(&self, worst: u32) -> Vec<(GUID, VARIANT)> {
        let settings = &self.settings;
        let mut options = vec![
            (
                CODECAPI_AVLowLatencyMode,
                VARIANT::from(settings.b_frames == 0),
            ),
            (
                CODECAPI_AVEncMPVGOPSize,
                VARIANT::from(match settings.keyframe_interval {
                    0 => NEVER,
                    interval => interval,
                }),
            ),
            (
                CODECAPI_AVEncCommonRateControlMode,
                VARIANT::from(match settings.rate_control {
                    RateControl::Quality => eAVEncCommonRateControlMode_Quality.0,
                    RateControl::Constant => eAVEncCommonRateControlMode_CBR.0,
                    RateControl::Variable => eAVEncCommonRateControlMode_PeakConstrainedVBR.0,
                } as u32),
            ),
        ];
        let mut set = |name, value: u32| options.push((name, VARIANT::from(value)));
        if let Some((usual, most)) = settings.bitrates() {
            set(CODECAPI_AVEncCommonMeanBitRate, usual * 1000);
            set(CODECAPI_AVEncCommonMaxBitRate, most * 1000);
            // In bytes.
            let buffer = settings.buffer_for(most).saturating_mul(1000 / 8);
            set(CODECAPI_AVEncCommonBufferSize, buffer);
            let (best, limit) = settings.limits();
            if let Some(best) = best {
                set(CODECAPI_AVEncVideoMinQP, self.codec.quantizer(best, worst));
            }
            if let Some(limit) = limit {
                set(CODECAPI_AVEncVideoMaxQP, self.codec.quantizer(limit, worst));
            }
        }
        if let Some(speed) = settings.preset.speed() {
            // 100 is the slowest.
            set(
                CODECAPI_AVEncCommonQualityVsSpeed,
                u32::from(7 - speed) * 100 / 6,
            );
        }
        if settings.b_frames > 0 {
            set(CODECAPI_AVEncMPVDefaultBPictureCount, settings.b_frames);
        }
        if settings.references > 0 {
            set(CODECAPI_AVEncVideoMaxNumRefFrame, settings.references);
        }
        if settings.threads > 0 {
            set(CODECAPI_AVEncNumWorkerThreads, settings.threads);
        }
        if settings.rate_control == RateControl::Quality {
            // The other three numbers in it are for certain kinds of pictures.
            let qp = match self.codec {
                Codec::H264 => settings.qp.max(LOWEST_QP),
                other => other.quantizer(settings.qp, worst),
            };
            let qp = u64::from(qp);
            options.push((CODECAPI_AVEncVideoEncodeQP, VARIANT::from(qp)));
        }
        let is_cabac = match settings.coder {
            _ if self.codec != Codec::H264 => None,
            Coder::Automatic => None,
            Coder::Cabac => Some(true),
            Coder::Cavlc => Some(false),
        };
        if let Some(is_cabac) = is_cabac {
            options.push((CODECAPI_AVEncH264CABACEnable, VARIANT::from(is_cabac)));
        }
        options
    }

    fn begin(&self) -> Option<Transform> {
        let (width, height) = self.size;
        let prepare = |mut transform: Transform| {
            let codec = self.codec;
            transform.step = UNITS / i64::from(self.rate.max(1));
            self.prepare(&transform)
                .inspect_err(|error| info!(%error, %codec, width, height, "cannot encode video"))
                .ok()?;
            Some(transform)
        };
        if self.codec == Codec::H264 {
            return prepare(Transform::new(&CLSID_MSH264EncoderMFT)?);
        }
        use_com();
        let platform = platform()?;
        let flags = MFT_ENUM_FLAG_HARDWARE;
        let found = platform.find(MFT_CATEGORY_VIDEO_ENCODER, flags, self.codec);
        found.iter().find_map(|it| {
            // SAFETY: the entry makes a transform.
            let it = unsafe { it.ActivateObject() }.ok()?;
            prepare(Transform::with_events(platform, it).ok()?)
        })
    }

    fn prepare(&self, transform: &Transform) -> Result<()> {
        let ((width, height), rate) = (self.size, self.rate);
        let bits = (f64::from(width * height) * f64::from(rate) * BITS) as u32;
        let bits = bits.clamp(2_000_000, 60_000_000);
        let bits = (self.settings.bitrates()).map_or(bits, |(usual, _)| usual * 1000);
        let profile = match (self.codec, self.settings.profile) {
            (Codec::Hevc, _) => eAVEncH265VProfile_Main_420_8.0,
            (Codec::Av1, _) => eAVEncAV1VProfile_Main_420_8.0,
            (Codec::H264, Profile::Baseline) => eAVEncH264VProfile_Base.0,
            (Codec::H264, Profile::Main | Profile::Automatic) => eAVEncH264VProfile_Main.0,
            (Codec::H264, Profile::High) => eAVEncH264VProfile_High.0,
        };
        let coded = format_of(self.codec);
        let video = |format| {
            let it = transform.media_type(format)?;
            // SAFETY: the pointers live long enough.
            unsafe {
                it.SetUINT64(&MF_MT_FRAME_SIZE, pair(width, height))?;
                it.SetUINT64(&MF_MT_FRAME_RATE, pair(rate, 1))?;
                it.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
                it.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_0_255.0 as u32)?;
                it.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
            }
            Result::Ok(it)
        };
        // SAFETY: the pointers live long enough, and the values have the types that the
        // documentation asks for.
        unsafe {
            if let Ok(options) = transform.it.cast::<ICodecAPI>() {
                for (name, value) in self.options(worst_qp(&options)) {
                    if let Err(error) = options.SetValue(&name, &value) {
                        debug!(%error, ?name, "the encoder does not know an option");
                    }
                }
            }
            let output = video(&coded)?;
            output.SetUINT32(&MF_MT_AVG_BITRATE, bits)?;
            output.SetUINT32(&MF_MT_MPEG2_PROFILE, profile as u32)?;
            transform.it.SetOutputType(0, &output, 0)?;
            transform
                .it
                .SetInputType(0, &video(&MFVideoFormat_NV12)?, 0)?;
        }
        transform.begin()
    }

    /// Takes the brightness of all rows, and then the colors, with rows of the width.
    /// Every picture gives a video, unless the settings ask for B-frames. Then nothing may
    /// come for the first ones. If this fails, the next one gets a new transform.
    pub fn encode(&mut self, picture: &[u8]) -> Option<Vec<u8>> {
        let mut transform = match self.transform.take() {
            Some(transform) => transform,
            None => self.begin()?,
        };
        let made = Self::encode_with(&mut transform, picture);
        let made = made.inspect_err(|error| debug!(%error, "could not encode"));
        let video = self.outbox.next(made.ok()?);
        let most_held = match self.settings.b_frames {
            0 => 0,
            _ => MOST_HELD,
        };
        if self.outbox.held() <= most_held {
            self.transform = Some(transform);
            return Some(video);
        }
        // With low latency this should not happen, but one of the encoders of Wine waits
        // for about 50 pictures. It gives what it holds, but takes nothing after that.
        debug!("the encoder holds a picture back");
        self.outbox = Outbox::default();
        // SAFETY: this message has no parameter.
        let drained = unsafe { transform.it.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0) };
        let rest = drained.and_then(|()| Self::take_all(&mut transform));
        let rest = rest.inspect_err(|error| debug!(%error, "could not get a video"));
        // The client shows only the last one.
        let video = [vec![video], rest.ok()?].concat().concat();
        Some(video).filter(|video| !video.is_empty())
    }

    fn encode_with(transform: &mut Transform, picture: &[u8]) -> Result<Vec<Vec<u8>>> {
        transform.put(picture)?;
        Self::take_all(transform)
    }

    fn take_all(transform: &mut Transform) -> Result<Vec<Vec<u8>>> {
        let mut made = Vec::new();
        loop {
            match transform.take() {
                Ok(data) => made.push(data),
                Err(error) if error.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(made),
                Err(error) => return Err(error),
            }
        }
    }
}

/// AV1 counts its QP in another way, and the drivers do not agree on how.
fn worst_qp(options: &ICodecAPI) -> u32 {
    let [mut least, mut most, mut step]: [VARIANT; 3] = std::array::from_fn(|_| VARIANT::default());
    let name = &CODECAPI_AVEncVideoEncodeQP;
    // SAFETY: the pointers live long enough.
    let known = unsafe { options.GetParameterRange(name, &mut least, &mut most, &mut step) };
    let most = known.and_then(|()| u64::try_from(&most));
    // Only the lowest 16 bits are for all pictures.
    most.map_or(WORST, |most| (most & 0xFFFF) as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Not every Wine has it, and neither has every Windows.
    #[test]
    fn pictures_come_back_almost_as_they_were() {
        let (width, height) = (320_usize, 240_usize);
        let (Some(mut encoder), Some(mut decoder)) = (
            Encoder::new(Codec::H264, (320, 240), 60, &Settings::default()),
            Decoder::new(Codec::H264, false, (320, 240)),
        ) else {
            return eprintln!("there is no H.264 here");
        };
        let brightness = |number: usize| 20 + (number / 2) as u8;
        let mut late = 0;
        for number in 0..100 {
            let mut picture = vec![brightness(number); width * height];
            picture.extend(vec![128; width * height / 2]);
            let video = encoder.encode(&picture).expect("a video");
            let Some(it) = decoder.decode(&video).expect("a whole video") else {
                late += 1;
                continue;
            };
            assert!(it.size.0 >= width && it.size.1 >= height, "{:?}", it.size);
            assert!(it.planes[1][it.stride * 50 + 100].abs_diff(128) < 6);
            let (seen, sent) = (it.planes[0][it.stride * 100 + 100], brightness(number));
            assert!(seen.abs_diff(sent) < 6, "{number}: {seen} of {sent}");
        }
        // Some give each picture only with the next one.
        assert!(late <= 1, "{late} did not come");
        assert!(!matches!(decoder.decode(b"no video"), Ok(Some(_))));
    }

    /// Only H.264 is in every Windows, so the others cannot be asked for here.
    #[test]
    fn windows_lists_a_decoder_that_opens() {
        use_com();
        let Some(platform) = platform() else {
            return eprintln!("there is no Media Foundation here");
        };
        let flags = MFT_ENUM_FLAG_SYNCMFT;
        let found = platform.find(MFT_CATEGORY_VIDEO_DECODER, flags, Codec::H264);
        if found.is_empty() {
            return eprintln!("there is no H.264 here");
        }
        // SAFETY: the entry makes a transform.
        let it: IMFTransform = unsafe { found[0].ActivateObject() }.expect("a transform");
        let transform = Transform::from(platform, it);
        transform.media_type(&MFVideoFormat_H264).unwrap();
        println!("a graphics card: {}", card(platform).is_some());
    }

    /// Wine has none, and the computer of the CI neither.
    #[test]
    fn a_graphics_card_gives_each_video_at_once() {
        for codec in [Codec::Hevc, Codec::Av1] {
            let settings = Settings::default();
            let Some(mut encoder) = Encoder::new(codec, (640, 512), 60, &settings) else {
                println!("SKIPPED: no graphics card encodes {codec}");
                continue;
            };
            for number in 0..30_u8 {
                let picture = vec![number * 4; 640 * 512 * 3 / 2];
                assert!(!encoder.encode(&picture).expect("a video").is_empty());
            }
        }
    }

    /// Wine ignores most of them, so this only shows that none of them breaks something.
    #[test]
    fn every_setting_still_makes_a_video() {
        let usual = Settings::default();
        if Encoder::new(Codec::H264, (320, 240), 60, &usual).is_none() {
            return eprintln!("there is no H.264 here");
        }
        let ways = [
            r#"{"rate-control": "constant", "bitrate": 5000, "buffer": 50}"#,
            r#"{"rate-control": "variable", "min-qp": 10, "max-qp": 40}"#,
            r#"{"preset": "slowest", "references": 2, "threads": 2}"#,
            r#"{"preset": "fastest", "qp": 1, "keyframe-interval": 30}"#,
            r#"{"profile": "baseline", "b-frames": 2, "coder": "cabac"}"#,
            r#"{"profile": "high", "coder": "cabac", "b-frames": 2}"#,
        ];
        for way in ways {
            let settings = Settings::from_argument(way).unwrap();
            let encoder = Encoder::new(Codec::H264, (320, 240), 60, &settings);
            let mut encoder = encoder.unwrap_or_else(|| panic!("{way}"));
            let (mut sent, mut empty) = (0, 0);
            for number in 0..60_u8 {
                let picture = vec![number * 4; 320 * 240 * 3 / 2];
                let video = encoder.encode(&picture);
                let video = video.unwrap_or_else(|| panic!("{way}: nothing for {number}"));
                *(if video.is_empty() {
                    &mut empty
                } else {
                    &mut sent
                }) += 1;
            }
            println!("{way}: {sent} sent, {empty} empty, {} held", encoder.held());
            let may_wait = settings.sound().b_frames > 0;
            assert!(sent > 0 && (empty == 0 || may_wait), "{way}: {empty}");
        }
    }
}
