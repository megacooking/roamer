//! Plays sound with WASAPI, the interface of Windows for it.

#![expect(unsafe_code, reason = "WASAPI is made of COM objects")]

use std::{
    ptr,
    thread::sleep,
    time::{Duration, Instant},
};

use roamer_protocol::stream::SOUND_RATE;
use tracing::{debug, info};
use windows::{
    Win32::{
        Media::Audio::{
            AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
            AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, IAudioClient, IAudioRenderClient,
            IMMDeviceEnumerator, MMDeviceEnumerator, WAVE_FORMAT_PCM, WAVEFORMATEX, eConsole,
            eRender,
        },
        System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
        },
    },
    core::Result,
};

use crate::speakers::BUFFER;

/// The bytes of one moment: two channels with 16 bits each.
const FRAME: usize = 4;
/// What Windows keeps at most, in units of 100 ns.
const ROOM: i64 = 2_000_000;
/// A device that has taken nothing for so long is gone.
const STUCK: Duration = Duration::from_secs(1);

pub struct Playing {
    client: IAudioClient,
    output: IAudioRenderClient,
}

impl Playing {
    /// Nothing if there is no device for sound.
    pub fn start() -> Option<Self> {
        let started = Self::try_start();
        started
            .inspect_err(|error| info!(%error, "there is no sound"))
            .ok()
    }

    fn try_start() -> Result<Self> {
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 2,
            nSamplesPerSec: SOUND_RATE,
            nAvgBytesPerSec: SOUND_RATE * FRAME as u32,
            nBlockAlign: FRAME as u16,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        // SAFETY: the format lives long enough, and the classes make objects of these
        // types. If COM is ready already, it says so, and that is fine.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let devices: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER)?;
            let device = devices.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let client: IAudioClient = device.Activate(CLSCTX_INPROC_SERVER, None)?;
            // The device has another format, and Windows converts.
            let convert =
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, convert, ROOM, 0, &format, None)?;
            let output = client.GetService()?;
            client.Start()?;
            Ok(Self { client, output })
        }
    }

    /// Waits until Windows takes it. Returns whether it did.
    pub fn write(&mut self, sound: &[u8]) -> bool {
        self.try_write(sound)
            .inspect_err(|error| debug!(%error, "could not play"))
            .is_ok_and(|done| done)
    }

    fn try_write(&mut self, sound: &[u8]) -> Result<bool> {
        let cushion = BUFFER as usize;
        // SAFETY: takes no pointers.
        let waiting = || unsafe { self.client.GetCurrentPadding() };
        if waiting()? == 0 {
            // It has run dry, so it begins with a cushion again.
            self.put(&vec![0; cushion])?;
        }
        for part in sound.chunks(cushion / 2) {
            let since = Instant::now();
            while waiting()? as usize * FRAME + part.len() > 2 * cushion {
                if since.elapsed() > STUCK {
                    return Ok(false);
                }
                sleep(Duration::from_millis(2));
            }
            self.put(part)?;
        }
        Ok(true)
    }

    /// There must be room for it.
    fn put(&self, sound: &[u8]) -> Result<()> {
        let count = sound.len() / FRAME;
        // SAFETY: the buffer has room for as many frames as it was asked for.
        unsafe {
            let start = self.output.GetBuffer(count as u32)?;
            ptr::copy_nonoverlapping(sound.as_ptr(), start, count * FRAME);
            self.output.ReleaseBuffer(count as u32, 0)
        }
    }
}
