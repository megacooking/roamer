//! H.264 with Media Foundation, which comes with Windows.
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
};

use libloading::Library;
use roamer_protocol::video::{Coder, Outbox, Profile, RateControl, Settings};
use tracing::{debug, info, warn};
use windows::{
    Win32::{
        Media::MediaFoundation::{
            CLSID_MSH264DecoderMFT, CLSID_MSH264EncoderMFT, CODECAPI_AVEncCommonBufferSize,
            CODECAPI_AVEncCommonMaxBitRate, CODECAPI_AVEncCommonMeanBitRate,
            CODECAPI_AVEncCommonQualityVsSpeed, CODECAPI_AVEncCommonRateControlMode,
            CODECAPI_AVEncH264CABACEnable, CODECAPI_AVEncMPVDefaultBPictureCount,
            CODECAPI_AVEncMPVGOPSize, CODECAPI_AVEncNumWorkerThreads, CODECAPI_AVEncVideoEncodeQP,
            CODECAPI_AVEncVideoMaxNumRefFrame, CODECAPI_AVEncVideoMaxQP, CODECAPI_AVEncVideoMinQP,
            CODECAPI_AVLowLatencyMode, ICodecAPI, IMFMediaBuffer, IMFMediaType, IMFSample,
            IMFTransform, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE,
            MF_LOW_LATENCY, MF_MT_AVG_BITRATE, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE,
            MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG2_PROFILE,
            MF_MT_SUBTYPE, MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_YUV_MATRIX, MF_VERSION,
            MFMediaType_Video, MFNominalRange_0_255, MFSTARTUP_LITE, MFT_MESSAGE_COMMAND_DRAIN,
            MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
            MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFVideoFormat_H264,
            MFVideoFormat_NV12, MFVideoInterlace_Progressive, MFVideoTransferMatrix_BT709,
            eAVEncCommonRateControlMode_CBR, eAVEncCommonRateControlMode_PeakConstrainedVBR,
            eAVEncCommonRateControlMode_Quality, eAVEncH264VProfile_Base, eAVEncH264VProfile_High,
            eAVEncH264VProfile_Main,
        },
        System::{
            Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx},
            Variant::VARIANT,
        },
    },
    core::{Error, GUID, HRESULT, Interface, Result},
};

type Make = unsafe extern "system" fn(*mut *mut c_void) -> HRESULT;
type MakeBuffer = unsafe extern "system" fn(u32, *mut *mut c_void) -> HRESULT;
type Startup = unsafe extern "system" fn(u32, u32) -> HRESULT;

struct Platform {
    media_type: Make,
    sample: Make,
    buffer: MakeBuffer,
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

/// A decoder or an encoder.
struct Transform {
    platform: &'static Platform,
    it: IMFTransform,
    /// In units of 100 ns. It only has to grow.
    time: i64,
}

const FRAME: i64 = 10_000_000 / 60;

impl Transform {
    fn new(class: &GUID) -> Option<Self> {
        let platform = platform()?;
        // SAFETY: a thread may say this more than once. If it has said something else
        // before, COM is ready, too.
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        // SAFETY: the class makes objects of this type.
        let it = unsafe { CoCreateInstance(class, None, CLSCTX_INPROC_SERVER) };
        let it = it.inspect_err(|error| info!(%error, "there is no video"));
        Some(Self {
            platform,
            it: it.ok()?,
            time: 0,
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
        // SAFETY: the buffer has room for all of the data.
        unsafe {
            let mut start = null_mut();
            buffer.Lock(&mut start, None, None)?;
            ptr::copy_nonoverlapping(data.as_ptr(), start, data.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(size)?;
            sample.SetSampleTime(self.time)?;
            sample.SetSampleDuration(FRAME)?;
            self.time += FRAME;
            self.it.ProcessInput(0, &sample, 0)
        }
    }

    /// Takes one result, if there is one.
    fn take(&self) -> Result<Vec<u8>> {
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
            let buffer = sample
                .ok_or_else(Error::empty)?
                .ConvertToContiguousBuffer()?;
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

pub struct Decoder {
    transform: Transform,
    size: (usize, usize),
    stride: usize,
    last: Vec<u8>,
}

impl Decoder {
    pub fn new() -> Option<Self> {
        let mut it = Self {
            transform: Transform::new(&CLSID_MSH264DecoderMFT)?,
            size: (0, 0),
            stride: 0,
            last: Vec::new(),
        };
        let ready = it.prepare();
        ready
            .inspect_err(|error| info!(%error, "there is no video"))
            .ok()?;
        Some(it)
    }

    fn prepare(&mut self) -> Result<()> {
        let transform = &self.transform;
        // SAFETY: the pointers live long enough.
        unsafe {
            // Otherwise it holds pictures back.
            transform
                .it
                .GetAttributes()?
                .SetUINT32(&MF_LOW_LATENCY, 1)?;
            let input = transform.media_type(&MFVideoFormat_H264)?;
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

    /// Gives nothing if the data is broken.
    pub fn decode(&mut self, data: &[u8]) -> Option<Picture<'_>> {
        let put = self.transform.put(data);
        put.inspect_err(|error| debug!(%error, "the video is broken"))
            .ok()?;
        let mut is_new = false;
        loop {
            match self.transform.take() {
                // If there are several, only the last one counts.
                Ok(data) => (self.last, is_new) = (data, true),
                Err(error) if error.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                Err(error) if error.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    self.choose_output().ok()?;
                }
                Err(error) => {
                    debug!(%error, "the video is broken");
                    return None;
                }
            }
        }
        let (width, height) = self.size;
        let brightness = self.stride * height;
        let is_whole = self.stride >= width && self.last.len() >= brightness + brightness / 2;
        (is_new && is_whole && brightness > 0).then(|| {
            let (first, second) = self.last.split_at(brightness);
            Picture {
                size: self.size,
                planes: [first, second],
                stride: self.stride,
            }
        })
    }
}

/// So many bits for each pixel are enough to look good. It counts only for an encoder
/// that does not know a constant quality.
const BITS: f64 = 0.12;
/// The encoder of Windows takes no lower one.
const LOWEST_QP: u32 = 16;
/// Only a client that has lost something needs a whole picture again, and it gets a new
/// encoder.
const NEVER: u32 = 0x7FFF_FFFF;
/// An encoder that holds back more pictures than this has to give them.
const MOST_HELD: usize = 16;

pub struct Encoder {
    size: (u32, u32),
    rate: u32,
    settings: Settings,
    /// Nothing if the last one takes no more.
    transform: Option<Transform>,
    outbox: Outbox,
}

impl Encoder {
    /// Both lengths must be even.
    pub fn new(size: (u32, u32), rate: u32, settings: &Settings) -> Option<Self> {
        let mut it = Self {
            size,
            rate,
            settings: settings.clone().sound(),
            transform: None,
            outbox: Outbox::default(),
        };
        it.transform = it.begin();
        if it.transform.is_none() && it.settings != Settings::default() {
            warn!("the settings of the encoder do not work here, so they do not count");
            it.settings = Settings::default();
            it.transform = it.begin();
        }
        it.transform.is_some().then_some(it)
    }

    /// How many pictures it has got and not given yet.
    pub fn held(&self) -> usize {
        self.outbox.held()
    }

    /// What Media Foundation calls the settings.
    fn options(&self) -> Vec<(GUID, VARIANT)> {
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
            let (best, worst) = settings.limits();
            if let Some(best) = best {
                set(CODECAPI_AVEncVideoMinQP, best);
            }
            if let Some(worst) = worst {
                set(CODECAPI_AVEncVideoMaxQP, worst);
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
            let qp = u64::from(settings.qp.max(LOWEST_QP));
            options.push((CODECAPI_AVEncVideoEncodeQP, VARIANT::from(qp)));
        }
        let is_cabac = match settings.coder {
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
        let transform = Transform::new(&CLSID_MSH264EncoderMFT)?;
        let (width, height) = self.size;
        self.prepare(&transform)
            .inspect_err(|error| info!(%error, width, height, "cannot encode video"))
            .ok()?;
        Some(transform)
    }

    fn prepare(&self, transform: &Transform) -> Result<()> {
        let ((width, height), rate) = (self.size, self.rate);
        let bits = (f64::from(width * height) * f64::from(rate) * BITS) as u32;
        let bits = bits.clamp(2_000_000, 60_000_000);
        let bits = (self.settings.bitrates()).map_or(bits, |(usual, _)| usual * 1000);
        let profile = match self.settings.profile {
            Profile::Baseline => eAVEncH264VProfile_Base,
            Profile::Main | Profile::Automatic => eAVEncH264VProfile_Main,
            Profile::High => eAVEncH264VProfile_High,
        };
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
                for (name, value) in self.options() {
                    if let Err(error) = options.SetValue(&name, &value) {
                        debug!(%error, ?name, "the encoder does not know an option");
                    }
                }
            }
            let output = video(&MFVideoFormat_H264)?;
            output.SetUINT32(&MF_MT_AVG_BITRATE, bits)?;
            output.SetUINT32(&MF_MT_MPEG2_PROFILE, profile.0 as u32)?;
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
        let rest = drained.and_then(|()| Self::take_all(&transform));
        let rest = rest.inspect_err(|error| debug!(%error, "could not get a video"));
        // The client shows only the last one.
        let video = [vec![video], rest.ok()?].concat().concat();
        Some(video).filter(|video| !video.is_empty())
    }

    fn encode_with(transform: &mut Transform, picture: &[u8]) -> Result<Vec<Vec<u8>>> {
        transform.put(picture)?;
        Self::take_all(transform)
    }

    fn take_all(transform: &Transform) -> Result<Vec<Vec<u8>>> {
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Not every Wine has it, and neither has every Windows.
    #[test]
    fn pictures_come_back_almost_as_they_were() {
        let (width, height) = (320_usize, 240_usize);
        let (Some(mut encoder), Some(mut decoder)) = (
            Encoder::new((320, 240), 60, &Settings::default()),
            Decoder::new(),
        ) else {
            return eprintln!("there is no H.264 here");
        };
        let brightness = |number: usize| 20 + (number / 2) as u8;
        let mut late = 0;
        for number in 0..100 {
            let mut picture = vec![brightness(number); width * height];
            picture.extend(vec![128; width * height / 2]);
            let video = encoder.encode(&picture).expect("a video");
            let Some(it) = decoder.decode(&video) else {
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
        assert!(decoder.decode(b"no video").is_none());
    }

    /// Wine ignores most of them, so this only shows that none of them breaks something.
    #[test]
    fn every_setting_still_makes_a_video() {
        let usual = Settings::default();
        if Encoder::new((320, 240), 60, &usual).is_none() {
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
            let encoder = Encoder::new((320, 240), 60, &settings);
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
