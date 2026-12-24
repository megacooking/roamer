//! Hears what the apps play, and nothing else.
//!
//! Windows can record a single program and what it has started, since version 2004. The
//! computer still plays the sound itself.

#![expect(unsafe_code, reason = "WASAPI is made of COM objects")]

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    mem::ManuallyDrop,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::null_mut,
    slice,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use roamer_protocol::{
    pipe::Out,
    stream::{SOUND, SOUND_RATE},
};
use tracing::{debug, info};
use windows::{
    Win32::{
        Foundation::HANDLE,
        Media::Audio::{
            AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK,
            AUDIOCLIENT_ACTIVATION_PARAMS, AUDIOCLIENT_ACTIVATION_PARAMS_0,
            AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS,
            ActivateAudioInterfaceAsync, IActivateAudioInterfaceAsyncOperation,
            IActivateAudioInterfaceCompletionHandler,
            IActivateAudioInterfaceCompletionHandler_Impl, IAudioCaptureClient, IAudioClient,
            PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, WAVE_FORMAT_PCM, WAVEFORMATEX,
        },
        System::{
            Com::{BLOB, COINIT_MULTITHREADED, CoInitializeEx, StructuredStorage::PROPVARIANT},
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
                TH32CS_SNAPPROCESS,
            },
            Threading::CreateEventW,
            Variant::VT_BLOB,
        },
    },
    core::{HRESULT, IUnknown, Interface, Ref, Result, implement},
};

/// Two channels with 16 bits each.
const FRAME: usize = 4;
const EVERY: Duration = Duration::from_millis(10);
/// Half a second, in bytes. More would only come late.
const MOST_ON_THE_WAY: u32 = SOUND_RATE * FRAME as u32 / 2;
/// Windows answers at once. This is only for a broken one.
const ANSWER: Duration = Duration::from_secs(3);

#[derive(Default)]
struct Shared {
    processes: Mutex<BTreeSet<u32>>,
    /// Bytes that the client has not taken yet.
    on_the_way: AtomicU32,
    stops: AtomicBool,
}

pub struct Sound {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Sound {
    fn drop(&mut self) {
        self.shared.stops.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Sound {
    pub fn start(out: Out) -> Self {
        let shared = Arc::<Shared>::default();
        let its = shared.clone();
        let thread = thread::Builder::new().name("sound".to_owned());
        let thread = thread.spawn(move || listen(&its, &out)).ok();
        Self { shared, thread }
    }

    /// The processes that have windows.
    pub fn follow(&self, processes: BTreeSet<u32>) {
        *lock(&self.shared.processes) = processes;
    }

    pub fn heard(&self, bytes: u32) {
        let waiting = &self.shared.on_the_way;
        // Nothing else makes it less.
        let bytes = bytes.min(waiting.load(Ordering::Relaxed));
        waiting.fetch_sub(bytes, Ordering::Relaxed);
    }
}

fn lock<T>(it: &Mutex<T>) -> MutexGuard<'_, T> {
    it.lock().unwrap_or_else(PoisonError::into_inner)
}

fn listen(shared: &Shared, out: &Out) {
    // SAFETY: takes no pointers. If COM is ready already, that is fine.
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    // Nothing for a process that cannot be heard.
    let mut ears = BTreeMap::<u32, Option<Ear>>::new();
    let mut parents = HashMap::new();
    let mut quiet = 0;
    while !shared.stops.load(Ordering::Relaxed) {
        let wanted = lock(&shared.processes).clone();
        if wanted.iter().any(|process| !parents.contains_key(process)) {
            parents = parents_of_all();
            // Otherwise it would look again all the time.
            for process in &wanted {
                parents.entry(*process).or_insert(0);
            }
        }
        let wanted = without_children(&wanted, &parents);
        ears.retain(|process, _| wanted.contains(process));
        for process in wanted {
            ears.entry(process).or_insert_with(|| {
                let ear = Ear::new(process);
                ear.inspect_err(|error| info!(%error, process, "cannot hear an app"))
                    .ok()
            });
        }
        for ear in ears.values_mut() {
            let lost = ear.as_mut().is_some_and(|ear| ear.collect().is_err());
            if lost {
                debug!("an app cannot be heard any more");
                *ear = None;
            }
        }
        let sound = mix(ears.values_mut().flatten().map(|ear| &mut ear.sound));
        let length = sound.len() as u32;
        // An app can go on to play nothing for hours.
        quiet = if sound.iter().all(|byte| *byte == 0) {
            length.saturating_add(quiet)
        } else {
            0
        };
        let is_heard = length > 0 && quiet < SOUND_RATE * FRAME as u32;
        if is_heard && shared.on_the_way.load(Ordering::Relaxed) + length <= MOST_ON_THE_WAY {
            shared.on_the_way.fetch_add(length, Ordering::Relaxed);
            out.send(SOUND, sound);
        }
        thread::sleep(EVERY);
    }
}

/// Windows records a process with its children, so nobody must be heard twice.
fn without_children(all: &BTreeSet<u32>, parents: &HashMap<u32, u32>) -> BTreeSet<u32> {
    let is_child = |process: &u32| {
        let mut above = std::iter::successors(Some(*process), |it| parents.get(it).copied());
        // Numbers are used again, so this could go around in circles.
        above
            .by_ref()
            .skip(1)
            .take(64)
            .any(|above| above != *process && all.contains(&above))
    };
    all.iter().copied().filter(|it| !is_child(it)).collect()
}

fn parents_of_all() -> HashMap<u32, u32> {
    let mut parents = HashMap::new();
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..PROCESSENTRY32W::default()
    };
    // SAFETY: the structure is as large as it says, and the handle is closed again.
    unsafe {
        let Ok(list) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return parents;
        };
        let _closes = OwnedHandle::from_raw_handle(list.0);
        let mut found = Process32FirstW(list, &mut entry);
        while found.is_ok() {
            parents.insert(entry.th32ProcessID, entry.th32ParentProcessID);
            found = Process32NextW(list, &mut entry);
        }
    }
    parents
}

/// Takes all that is there. Whoever has less is silent at the end.
fn mix<'a>(sources: impl Iterator<Item = &'a mut VecDeque<i16>>) -> Vec<u8> {
    let mut all: Vec<i32> = Vec::new();
    for source in sources {
        all.resize(all.len().max(source.len()), 0);
        for (sum, sample) in all.iter_mut().zip(source.drain(..)) {
            *sum += i32::from(sample);
        }
    }
    let clip = |sum: i32| sum.clamp(i16::MIN.into(), i16::MAX.into()) as i16;
    all.into_iter()
        .flat_map(|sum| clip(sum).to_le_bytes())
        .collect()
}

/// Records one process and its children.
struct Ear {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    sound: VecDeque<i16>,
    _event: OwnedHandle,
}

impl Drop for Ear {
    fn drop(&mut self) {
        // SAFETY: takes no pointers.
        let _ = unsafe { self.client.Stop() };
    }
}

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Answer(mpsc::Sender<()>);

impl IActivateAudioInterfaceCompletionHandler_Impl for Answer_Impl {
    fn ActivateCompleted(&self, _: Ref<IActivateAudioInterfaceAsyncOperation>) -> Result<()> {
        let _ = self.0.send(());
        Ok(())
    }
}

impl Ear {
    fn new(process: u32) -> Result<Self> {
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 2,
            nSamplesPerSec: SOUND_RATE,
            nAvgBytesPerSec: SOUND_RATE * FRAME as u32,
            nBlockAlign: FRAME as u16,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        // SAFETY: the format lives long enough. The event does until the client is gone.
        unsafe {
            let client = client_for(process)?;
            // As in Microsoft's own example. This kind of client needs the event.
            let flags = AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK;
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 200_000, 0, &format, None)?;
            let event = OwnedHandle::from_raw_handle(CreateEventW(None, false, false, None)?.0);
            client.SetEventHandle(HANDLE(event.as_raw_handle()))?;
            let capture = client.GetService()?;
            client.Start()?;
            Ok(Self {
                client,
                capture,
                sound: VecDeque::new(),
                _event: event,
            })
        }
    }

    fn collect(&mut self) -> Result<()> {
        // SAFETY: the buffer has as many frames as it says until it is released.
        unsafe {
            while self.capture.GetNextPacketSize()? > 0 {
                let (mut start, mut count, mut flags) = (null_mut(), 0, 0);
                self.capture
                    .GetBuffer(&mut start, &mut count, &mut flags, None, None)?;
                let samples = count as usize * 2;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || start.is_null() {
                    self.sound.extend(std::iter::repeat_n(0, samples));
                } else {
                    self.sound
                        .extend(slice::from_raw_parts(start.cast::<i16>(), samples));
                }
                self.capture.ReleaseBuffer(count)?;
            }
        }
        Ok(())
    }
}

fn client_for(process: u32) -> Result<IAudioClient> {
    let mut wanted = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: process,
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
            },
        },
    };
    // It points to what is on the stack, so nobody may free it.
    let mut options = ManuallyDrop::new(PROPVARIANT::default());
    let (answer, answered) = mpsc::channel();
    let handler: IActivateAudioInterfaceCompletionHandler = Answer(answer).into();
    // SAFETY: the options live until Windows has answered. If it does not, then this
    // waits in vain, but nothing points into the stack any more, because Windows copies
    // them in the call.
    unsafe {
        let inner = &mut *options.Anonymous.Anonymous;
        inner.vt = VT_BLOB;
        inner.Anonymous.blob = BLOB {
            cbSize: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
            pBlobData: (&raw mut wanted).cast(),
        };
        let operation = ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&raw const *options),
            &handler,
        )?;
        let _ = answered.recv_timeout(ANSWER);
        let (mut result, mut client) = (HRESULT(0), None::<IUnknown>);
        operation.GetActivateResult(&mut result, &mut client)?;
        result.ok()?;
        client.ok_or_else(windows::core::Error::empty)?.cast()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_child_is_heard_with_its_parent() {
        let parents = HashMap::from([(10, 1), (11, 10), (12, 11), (20, 1), (30, 30)]);
        let heard = without_children(&BTreeSet::from([10, 12, 20, 30]), &parents);
        assert_eq!(heard, BTreeSet::from([10, 20, 30]));
    }

    #[test]
    fn sounds_are_added_up() {
        let mut one = VecDeque::from([1, 2, 30_000]);
        let mut two = VecDeque::from([10, 20, 30_000, 5]);
        let sound = mix([&mut one, &mut two].into_iter());
        let samples = sound.as_chunks().0.iter().map(|it| i16::from_le_bytes(*it));
        assert_eq!(samples.collect::<Vec<_>>(), [11, 22, i16::MAX, 5]);
        assert!(one.is_empty() && two.is_empty());
    }

    #[test]
    fn this_program_has_a_parent() {
        assert!(parents_of_all().contains_key(&std::process::id()));
    }
}
