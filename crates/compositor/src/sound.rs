//! Sends the sound of the session to the client.
//!
//! A sound server writes what the apps play to a pipe. Nothing is kept: sound
//! that comes late has no use, so it is dropped when the network is slow or
//! nobody is connected.

use std::{
    fs::File,
    io::{self, Read},
    path::Path,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use ironrdp_rdpsnd::{
    pdu::{AudioFormat, WaveFormat},
    server::{NegotiatedFormat, RdpsndError, RdpsndServerHandler, RdpsndServerMessage},
};
use ironrdp_server::ServerEvent;
use rustix::pipe::fcntl_setpipe_size;
use tokio::sync::{Semaphore, mpsc};
use tracing::{debug, info, warn};

use crate::{rdp::lock, stream::Out};

const RATE: u32 = roamer_protocol::stream::SOUND_RATE;
/// 16 bits for each of two channels.
const BYTES_PER_FRAME: u16 = 4;
/// About a tenth of a second.
const BUFFER: usize = 16 * 1024;
/// So many pieces may be on their way out.
const MAX_WAITING: usize = 4;
const TOO_LATE: Duration = Duration::from_millis(200);
/// Apps that are silent often still play, so after a second of it nothing is sent.
const MAX_SILENCE: usize = RATE as usize * BYTES_PER_FRAME as usize;

/// Takes the sound while a client wants it.
#[derive(Clone, Default)]
pub struct Speakers(Arc<Mutex<Option<Listener>>>);

enum Listener {
    Rdp {
        events: mpsc::UnboundedSender<ServerEvent>,
        waiting: Arc<Semaphore>,
    },
    Stream(Out),
}

/// The client hears the session until this is gone.
pub struct Playing(Speakers);

impl Drop for Playing {
    fn drop(&mut self) {
        *lock(&self.0.0) = None;
    }
}

impl Speakers {
    /// Sends what comes out of the pipe at `path`.
    pub fn play(&self, path: &Path) -> io::Result<()> {
        // Opened for writing too, so that it never ends.
        let mut pipe = File::options().read(true).write(true).open(path)?;
        fcntl_setpipe_size(&pipe, BUFFER)?;
        let speakers = self.clone();
        thread::Builder::new()
            .name("sound".to_owned())
            .spawn(move || {
                let result = speakers.pass_on(&mut pipe);
                warn!(?result, "the session has lost its sound");
            })?;
        Ok(())
    }

    fn pass_on(&self, pipe: &mut impl Read) -> io::Result<()> {
        let began = Instant::now();
        let mut buffer = vec![0; BUFFER];
        let mut filled = 0;
        let mut silent = 0;
        loop {
            let count = pipe.read(&mut buffer[filled..])?;
            if count == 0 {
                return Ok(());
            }
            filled += count;
            let whole = filled - filled % usize::from(BYTES_PER_FRAME);
            let sound = &buffer[..whole];
            if sound.iter().all(|byte| *byte == 0) {
                silent += whole;
            } else {
                silent = 0;
            }
            if whole > 0 && silent <= MAX_SILENCE {
                self.send(sound, began);
            }
            buffer.copy_within(whole..filled, 0);
            filled -= whole;
        }
    }

    /// For a client that does not speak RDP.
    pub fn play_on(&self, out: Out) -> Playing {
        *lock(&self.0) = Some(Listener::Stream(out));
        Playing(self.clone())
    }

    fn send(&self, sound: &[u8], began: Instant) {
        let listener = lock(&self.0);
        let (events, waiting) = match &*listener {
            Some(Listener::Rdp { events, waiting }) => (events, waiting),
            Some(Listener::Stream(out)) => return out.sound(sound),
            None => return,
        };
        let Ok(permit) = waiting.clone().try_acquire_owned() else {
            return debug!("the client is too slow for the sound");
        };
        let now = Instant::now();
        // The protocol lets it wrap around.
        let [a, b, c, d, ..] = (now - began).as_millis().to_le_bytes();
        let _ = events.send(ServerEvent::RdpsndWithValidity {
            message: RdpsndServerMessage::Wave(sound.to_vec(), u32::from_le_bytes([a, b, c, d])),
            permit: Some(permit),
            is_current: Box::new(move || now.elapsed() < TOO_LATE),
        });
    }

    pub fn for_client(&self, events: mpsc::UnboundedSender<ServerEvent>) -> Channel {
        Channel {
            speakers: self.clone(),
            events,
            formats: [AudioFormat {
                format: WaveFormat::PCM,
                n_channels: 2,
                n_samples_per_sec: RATE,
                n_avg_bytes_per_sec: RATE * u32::from(BYTES_PER_FRAME),
                n_block_align: BYTES_PER_FRAME,
                bits_per_sample: 16,
                data: None,
            }],
        }
    }
}

/// The server's end of the sound channel.
pub struct Channel {
    speakers: Speakers,
    events: mpsc::UnboundedSender<ServerEvent>,
    formats: [AudioFormat; 1],
}

impl std::fmt::Debug for Channel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Channel")
    }
}

impl RdpsndServerHandler for Channel {
    fn get_formats(&self) -> &[AudioFormat] {
        &self.formats
    }

    fn choose_format<'a>(
        &mut self,
        common: &'a [NegotiatedFormat],
    ) -> Option<&'a NegotiatedFormat> {
        common.first()
    }

    fn start(&mut self, _: &NegotiatedFormat) -> Result<(), Box<dyn RdpsndError>> {
        info!("the client plays sound");
        *lock(&self.speakers.0) = Some(Listener::Rdp {
            events: self.events.clone(),
            waiting: Arc::new(Semaphore::new(MAX_WAITING)),
        });
        Ok(())
    }

    fn stop(&mut self) {
        *lock(&self.speakers.0) = None;
    }
}

impl Drop for Channel {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Gives its parts one by one, as a pipe does.
    struct Parts(Vec<Vec<u8>>);

    impl Read for Parts {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            if self.0.is_empty() {
                return Ok(0);
            }
            let part = self.0.remove(0);
            buffer[..part.len()].copy_from_slice(&part);
            Ok(part.len())
        }
    }

    /// Sends at once, so nothing ever waits.
    fn heard(parts: &[&[u8]]) -> Vec<Vec<u8>> {
        let speakers = Speakers::default();
        let (events, mut received) = mpsc::unbounded_channel();
        *lock(&speakers.0) = Some(Listener::Rdp {
            events,
            waiting: Arc::new(Semaphore::new(1000)),
        });
        let parts = parts.iter().map(|part| part.to_vec()).collect();
        speakers.pass_on(&mut Parts(parts)).unwrap();
        let mut heard = Vec::new();
        while let Ok(ServerEvent::RdpsndWithValidity { message, .. }) = received.try_recv() {
            if let RdpsndServerMessage::Wave(sound, _) = message {
                heard.push(sound);
            }
        }
        heard
    }

    #[test]
    fn only_whole_frames_are_sent() {
        let sent = heard(&[b"abcdef", b"g", b"hijkl"]);
        assert_eq!(sent, [b"abcd".to_vec(), b"efghijkl".to_vec()]);
    }

    #[test]
    fn long_silence_is_not_sent() {
        let silence = vec![0; MAX_SILENCE / 12];
        let mut parts = vec![silence.as_slice(); 20];
        parts.push(b"loud");
        let sent = heard(&parts);
        assert_eq!(sent.len(), 13);
        assert_eq!(sent[12], b"loud");
    }

    #[test]
    fn a_slow_client_misses_sound() {
        let speakers = Speakers::default();
        speakers.send(b"nobody there", Instant::now());
        let (events, mut received) = mpsc::unbounded_channel();
        *lock(&speakers.0) = Some(Listener::Rdp {
            events,
            waiting: Arc::new(Semaphore::new(MAX_WAITING)),
        });
        for _ in 0..MAX_WAITING + 3 {
            speakers.send(b"loud", Instant::now());
        }
        assert_eq!(received.len(), MAX_WAITING);
        drop(received.try_recv());
        speakers.send(b"loud", Instant::now());
        assert_eq!(received.len(), MAX_WAITING);
    }
}
