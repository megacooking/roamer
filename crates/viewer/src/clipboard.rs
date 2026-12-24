//! What is copied on one side can be pasted on the other.
//!
//! Both sides only say what there is. The data moves when somebody pastes.

use std::{
    collections::VecDeque,
    fs::File,
    io::{self, Read, Write},
    os::fd::{AsFd, OwnedFd},
    sync::Mutex,
    thread,
    time::{Duration, Instant},
};

use roamer_protocol::stream::{Content, ToHost};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    pipe::{PipeFlags, pipe_with},
};
use tracing::{debug, warn};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, delegate_noop, event_created_child,
    globals::GlobalList,
    protocol::{
        wl_data_device::{self, WlDataDevice},
        wl_data_device_manager::WlDataDeviceManager,
        wl_data_offer::{self, WlDataOffer},
        wl_data_source::{self, WlDataSource},
        wl_seat::WlSeat,
    },
};

use crate::{desktop::App, host::Replies};

/// How long an app may do nothing while another waits for its data.
const PATIENCE: Timespec = Timespec {
    tv_sec: 5,
    tv_nsec: 0,
};
/// What was copied so long ago does not replace what the user has copied here.
const RECENT: Duration = Duration::from_secs(2);
const LARGEST: usize = 64 << 20;

/// What Linux apps call it. The best comes first.
fn types(content: Content) -> &'static [&'static str] {
    match content {
        Content::Text => &[
            "text/plain;charset=utf-8",
            "UTF8_STRING",
            "text/plain",
            "TEXT",
            "STRING",
        ],
        Content::Html => &["text/html"],
        Content::Image => &["image/png", "image/bmp"],
    }
}

fn best_of(content: Content, offered: &[String]) -> Option<&'static str> {
    let mut names = types(content).iter().copied();
    names.find(|name| offered.iter().any(|other| other == name))
}

fn contents(offered: &[String]) -> Vec<Content> {
    let all = [Content::Text, Content::Html, Content::Image];
    let there = |content: &Content| best_of(*content, offered).is_some();
    all.into_iter().filter(there).collect()
}

pub struct Clipboard {
    manager: WlDataDeviceManager,
    device: WlDataDevice,
    /// What an app of this computer has copied.
    offer: Option<WlDataOffer>,
    /// What an app of the host has copied, if this has the clipboard.
    source: Option<WlDataSource>,
    /// The same, until there is a click or a key to take the clipboard with.
    waiting: Option<(Vec<Content>, Instant)>,
    /// The apps that wait for the host, in the order in which it was asked.
    pasting: VecDeque<OwnedFd>,
}

/// The types that an offer has.
type Offered = Mutex<Vec<String>>;

fn offered(offer: &WlDataOffer) -> Vec<String> {
    let types = offer.data::<Offered>().and_then(|types| types.lock().ok());
    types.map(|types| types.clone()).unwrap_or_default()
}

impl Clipboard {
    pub fn new(globals: &GlobalList, handle: &QueueHandle<App>, seat: &WlSeat) -> Option<Self> {
        let manager: WlDataDeviceManager = globals.bind(handle, 1..=3, ()).ok()?;
        Some(Self {
            device: manager.get_data_device(seat, handle, ()),
            manager,
            offer: None,
            source: None,
            waiting: None,
            pasting: VecDeque::new(),
        })
    }

    /// An app of the host has copied something, or has forgotten what it had.
    pub fn copied_there(
        &mut self,
        contents: Vec<Content>,
        serial: Option<u32>,
        handle: &QueueHandle<App>,
    ) {
        debug!(?contents, "copied on the host");
        self.waiting = None;
        if contents.is_empty() {
            if let (Some(source), Some(serial)) = (self.source.take(), serial) {
                self.device.set_selection(None, serial);
                source.destroy();
            }
        } else if let Some(serial) = serial {
            self.take(&contents, serial, handle);
        } else {
            self.waiting = Some((contents, Instant::now()));
        }
    }

    fn take(&mut self, contents: &[Content], serial: u32, handle: &QueueHandle<App>) {
        let source = self.manager.create_data_source(handle, ());
        let names = contents.iter().flat_map(|content| match content {
            // The host sends no other.
            Content::Image => &["image/png"],
            content => types(*content),
        });
        for name in names {
            source.offer((*name).to_owned());
        }
        self.device.set_selection(Some(&source), serial);
        if let Some(old) = self.source.replace(source) {
            old.destroy();
        }
    }

    /// An app of the host pastes what is here.
    pub fn paste_there(&self, content: Content, replies: &Replies) {
        let offer = self.offer.as_ref();
        let wanted = offer.and_then(|offer| Some((offer, best_of(content, &offered(offer))?)));
        let Some((offer, name)) = wanted else {
            return replies.clipboard(None);
        };
        let (reader, writer) = match pipe_with(PipeFlags::CLOEXEC) {
            Ok(both) => both,
            Err(error) => {
                warn!(%error, "could not make a pipe");
                return replies.clipboard(None);
            }
        };
        offer.receive(name.to_owned(), writer.as_fd());
        let answer = replies.clone();
        // The app may be this slow, or stuck.
        let spawned = thread::Builder::new()
            .name("copy".to_owned())
            .spawn(move || {
                let data = read(reader);
                let data = data.inspect_err(|error| warn!(%error, "could not copy"));
                answer.clipboard(data.ok());
            });
        if let Err(error) = spawned {
            warn!(%error, "could not copy");
            replies.clipboard(None);
        }
    }

    /// The host has sent what an app here wants to paste.
    pub fn answered(&mut self, mut message: Vec<u8>) {
        let Some(app) = self.pasting.pop_front() else {
            return;
        };
        if message.first() != Some(&1) {
            return debug!("the host has nothing to paste");
        }
        message.remove(0);
        // The app may take its time.
        let spawned = thread::Builder::new()
            .name("paste".to_owned())
            .spawn(move || File::from(app).write_all(&message));
        if let Err(error) = spawned {
            warn!(%error, "could not paste");
        }
    }
}

fn read(pipe: OwnedFd) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    let mut part = vec![0; 1 << 16];
    let mut pipe = File::from(pipe);
    loop {
        let mut ready = [PollFd::new(&pipe, PollFlags::IN)];
        if poll(&mut ready, Some(&PATIENCE))? == 0 {
            return Err(io::ErrorKind::TimedOut.into());
        }
        match pipe.read(&mut part)? {
            0 => return Ok(data),
            count if data.len() + count > LARGEST => return Err(io::ErrorKind::FileTooLarge.into()),
            count => data.extend_from_slice(&part[..count]),
        }
    }
}

impl Dispatch<WlDataDevice, ()> for App {
    fn event(
        app: &mut Self,
        _: &WlDataDevice,
        event: wl_data_device::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(clipboard) = &mut app.clipboard else {
            return;
        };
        match event {
            wl_data_device::Event::Selection { id } => {
                if clipboard.source.is_some() {
                    // It is what the host has copied.
                    if let Some(offer) = id {
                        offer.destroy();
                    }
                    return;
                }
                let had = clipboard.offer.is_some();
                if let Some(old) = std::mem::replace(&mut clipboard.offer, id) {
                    old.destroy();
                }
                let there = clipboard.offer.as_ref().map(offered).unwrap_or_default();
                if clipboard.offer.is_some() || had {
                    clipboard
                        .waiting
                        .take_if(|(_, since)| since.elapsed() > RECENT);
                    app.replies.tell(&ToHost::Copied(contents(&there)));
                }
            }
            // Nothing can be dropped here.
            wl_data_device::Event::Enter {
                serial,
                id: Some(offer),
                ..
            } => {
                offer.accept(serial, None);
                offer.destroy();
            }
            _ => {}
        }
    }

    event_created_child!(App, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, Offered::default()),
    ]);
}

impl Dispatch<WlDataOffer, Offered> for App {
    fn event(
        _: &mut Self,
        _: &WlDataOffer,
        event: wl_data_offer::Event,
        types: &Offered,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_offer::Event::Offer { mime_type } = event
            && let Ok(mut types) = types.lock()
        {
            types.push(mime_type);
        }
    }
}

impl Dispatch<WlDataSource, ()> for App {
    fn event(
        app: &mut Self,
        source: &WlDataSource,
        event: wl_data_source::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(clipboard) = &mut app.clipboard else {
            return;
        };
        match event {
            wl_data_source::Event::Send { mime_type, fd } => {
                let known = contents(&[mime_type]);
                // Without an answer, the app sees the end at once.
                if let Some(content) = known.first() {
                    clipboard.pasting.push_back(fd);
                    app.replies.tell(&ToHost::Paste(*content));
                }
            }
            wl_data_source::Event::Cancelled => {
                source.destroy();
                clipboard.source.take_if(|ours| ours == source);
            }
            _ => {}
        }
    }
}

impl App {
    /// There is a click or a key, so the desktop lets us have the clipboard.
    pub fn take_clipboard(&mut self) {
        if let (Some(clipboard), Some(serial)) = (&mut self.clipboard, self.input.serial())
            && let Some((contents, _)) = clipboard.waiting.take()
        {
            clipboard.take(&contents, serial, &self.handle);
        }
    }
}

delegate_noop!(App: WlDataDeviceManager);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_best_type_is_taken() {
        let offered = ["STRING", "x-special/files", "image/bmp", "UTF8_STRING"];
        let offered = offered.map(str::to_owned);
        assert_eq!(contents(&offered), [Content::Text, Content::Image]);
        assert_eq!(best_of(Content::Text, &offered), Some("UTF8_STRING"));
        assert_eq!(best_of(Content::Html, &offered), None);
    }

    #[test]
    fn a_pipe_is_read_to_its_end() {
        let (reader, writer) = pipe_with(PipeFlags::CLOEXEC).unwrap();
        let data: Vec<u8> = (0..200_000).map(|it: u32| it.to_le_bytes()[0]).collect();
        let sent = data.clone();
        thread::spawn(move || File::from(writer).write_all(&sent));
        assert_eq!(read(reader).unwrap(), data);
    }
}
