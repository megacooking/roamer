//! One clipboard for the Wayland apps, the X11 apps and the client.
//!
//! Whoever copied last owns it. The others learn which types there are, and
//! the data itself moves only when somebody pastes.

use std::{collections::VecDeque, os::fd::OwnedFd, sync::mpsc, thread};

use ironrdp_cliprdr::{
    backend::ClipboardMessage,
    pdu::{ClipboardFormat, ClipboardFormatId, OwnedFormatDataResponse},
};
use rustix::pipe::{PipeFlags, pipe_with};
use smithay::{
    input::Seat,
    wayland::selection::{
        SelectionHandler, SelectionSource, SelectionTarget,
        data_device::{
            clear_data_device_selection, request_data_device_client_selection,
            set_data_device_selection,
        },
        ext_data_control,
        primary_selection::{
            PrimarySelectionHandler, PrimarySelectionState, clear_primary_selection,
            request_primary_client_selection, set_primary_selection,
        },
        wlr_data_control,
    },
    xwayland::X11Surface,
};
use tracing::{debug, warn};

use crate::{
    convert::{self, Kind},
    rdp::Link,
    state::State,
    transfer,
};

/// More pastes than this at once are a mistake of an app.
const MAX_PASTES: usize = 32;

pub enum FromClipboard {
    /// The user has copied something at the client.
    Copied(Vec<ClipboardFormat>),
    /// The client wants what an app has copied.
    Asked(ClipboardFormatId),
    /// What an app has asked the client for, if the client still has it.
    Answer(Option<Vec<u8>>),
}

#[derive(Default)]
enum Owner {
    #[default]
    Nobody,
    Wayland(Vec<String>),
    X11(Vec<String>),
    Client(Vec<(Kind, ClipboardFormatId)>),
}

impl Owner {
    fn types(&self) -> Vec<String> {
        match self {
            Self::Nobody => Vec::new(),
            Self::Wayland(types) | Self::X11(types) => types.clone(),
            Self::Client(formats) => {
                let kinds = formats.iter().flat_map(|(kind, _)| kind.types());
                kinds.map(|name| (*name).to_owned()).collect()
            }
        }
    }

    fn is_app(&self) -> bool {
        matches!(self, Self::Wayland(_) | Self::X11(_))
    }
}

/// An app waits for data from the client.
struct Paste {
    kind: Kind,
    format: ClipboardFormatId,
    name: String,
    fd: OwnedFd,
}

/// The client waits for data from an app.
struct Request {
    link: Link,
    source: Option<(Kind, OwnedFd)>,
}

pub struct Clipboard {
    clipboard: Owner,
    /// What is selected right now. The client has nothing like it.
    primary: Owner,
    pub primary_state: PrimarySelectionState,
    pub wlr_control: wlr_data_control::DataControlState,
    pub ext_control: ext_data_control::DataControlState,
    /// The client takes part.
    is_open: bool,
    /// The client has been asked for the first one only, because its answers
    /// do not say what they are for.
    pastes: VecDeque<Paste>,
    requests: mpsc::Sender<Request>,
}

impl Clipboard {
    pub fn new(display: &smithay::reexports::wayland_server::DisplayHandle) -> Self {
        let primary_state = PrimarySelectionState::new::<State>(display);
        let primary = Some(&primary_state);
        let (requests, receiver) = mpsc::channel();
        let spawned = thread::Builder::new()
            .name("clipboard".to_owned())
            .spawn(move || answer(&receiver));
        if let Err(error) = spawned {
            warn!(%error, "the client cannot paste");
        }
        Self {
            clipboard: Owner::Nobody,
            primary: Owner::Nobody,
            wlr_control: wlr_data_control::DataControlState::new::<State, _>(
                display,
                primary,
                |_| true,
            ),
            ext_control: ext_data_control::DataControlState::new::<State, _>(
                display,
                primary,
                |_| true,
            ),
            primary_state,
            is_open: false,
            pastes: VecDeque::new(),
            requests,
        }
    }

    fn owner(&mut self, target: SelectionTarget) -> &mut Owner {
        match target {
            SelectionTarget::Clipboard => &mut self.clipboard,
            SelectionTarget::Primary => &mut self.primary,
        }
    }
}

/// Reads from the apps, one after another, so that the client gets its answers
/// in the order of its requests.
fn answer(requests: &mpsc::Receiver<Request>) {
    for Request { link, source } in requests {
        let data = source.and_then(|(kind, fd)| {
            let data = transfer::read(&fd)
                .inspect_err(|error| warn!(%error, ?kind, "could not read what an app has copied"));
            convert::to_client(kind, &data.ok()?)
        });
        let response = data.map_or_else(
            OwnedFormatDataResponse::new_error,
            OwnedFormatDataResponse::new_data,
        );
        link.clipboard(ClipboardMessage::SendFormatData(response));
    }
}

impl State {
    pub fn clipboard_message(&mut self, message: FromClipboard) {
        match message {
            FromClipboard::Copied(formats) => self.client_copied(&formats),
            FromClipboard::Asked(format) => self.client_pastes(format),
            FromClipboard::Answer(data) => {
                if let Some(paste) = self.clipboard.pastes.pop_front()
                    && let Some(data) = data
                {
                    deliver(paste, data);
                }
                self.ask_client();
            }
        }
    }

    fn client_copied(&mut self, formats: &[ClipboardFormat]) {
        self.clipboard.is_open = true;
        // The others are for formats that no longer exist.
        self.clipboard.pastes.truncate(1);
        let mut known: Vec<(Kind, ClipboardFormatId)> = Vec::new();
        for format in formats {
            if let Some(kind) = Kind::of(format)
                && known.iter().all(|(other, _)| *other != kind)
            {
                known.push((kind, format.id()));
            }
        }
        debug!(?known, "the client has copied");
        if !known.is_empty() {
            self.owned(SelectionTarget::Clipboard, Owner::Client(known));
        } else if self.clipboard.clipboard.is_app() {
            self.announce_clipboard();
        } else {
            self.owned(SelectionTarget::Clipboard, Owner::Nobody);
        }
    }

    /// Tells everybody but the owner itself.
    fn owned(&mut self, target: SelectionTarget, owner: Owner) {
        let types = owner.types();
        let is_empty = types.is_empty();
        if !matches!(owner, Owner::X11(_)) {
            self.offer_to_x11(target, (!is_empty).then(|| types.clone()));
        }
        if !matches!(owner, Owner::Wayland(_)) {
            let (display, seat) = (&self.display, &self.seat);
            match target {
                SelectionTarget::Clipboard if is_empty => {
                    clear_data_device_selection(display, seat);
                }
                SelectionTarget::Clipboard => {
                    set_data_device_selection(display, seat, types, ());
                }
                SelectionTarget::Primary if is_empty => clear_primary_selection(display, seat),
                SelectionTarget::Primary => set_primary_selection(display, seat, types, ()),
            }
        }
        let is_client = matches!(owner, Owner::Client(_));
        *self.clipboard.owner(target) = owner;
        if target == SelectionTarget::Clipboard && !is_client {
            self.announce_clipboard();
        }
    }

    /// Tells the client what the apps have.
    fn announce_clipboard(&self) {
        let clipboard = &self.clipboard;
        if let Some(link) = self.link.as_ref().filter(|_| clipboard.is_open) {
            let types = clipboard.clipboard.types();
            let formats = Kind::all_in(&types).map(Kind::format).collect();
            link.clipboard(ClipboardMessage::SendInitiateCopy(formats));
        }
    }

    pub fn clipboard_joined(&self) {
        if self.clipboard.clipboard.is_app() {
            self.announce_clipboard();
        }
    }

    /// Xwayland takes some time to start.
    pub fn clipboard_for_x11(&mut self) {
        for target in [SelectionTarget::Clipboard, SelectionTarget::Primary] {
            let types = self.clipboard.owner(target).types();
            if !types.is_empty() {
                self.offer_to_x11(target, Some(types));
            }
        }
    }

    fn offer_to_x11(&mut self, target: SelectionTarget, types: Option<Vec<String>>) {
        let Some(xwm) = &mut self.xwm else { return };
        if let Err(error) = xwm.new_selection(target, types) {
            warn!(%error, "X11 apps cannot paste");
        }
        // The call above stays in a buffer until something flushes it, which
        // this does. There are no windows to order.
        let _ = xwm.update_stacking_order_upwards(std::iter::empty::<&X11Surface>());
    }

    pub fn clipboard_left(&mut self) {
        self.clipboard.is_open = false;
        self.clipboard.pastes.clear();
        if matches!(self.clipboard.clipboard, Owner::Client(_)) {
            self.owned(SelectionTarget::Clipboard, Owner::Nobody);
        }
    }

    pub fn x11_copied(&mut self, target: SelectionTarget, types: Vec<String>) {
        self.owned(target, Owner::X11(types));
    }

    pub fn x11_forgot(&mut self, target: SelectionTarget) {
        if matches!(self.clipboard.owner(target), Owner::X11(_)) {
            self.owned(target, Owner::Nobody);
        }
    }

    /// Writes what the owner has to `fd`.
    pub fn provide(&mut self, target: SelectionTarget, name: String, fd: OwnedFd) {
        let done = match self.clipboard.owner(target) {
            Owner::Nobody => Ok(()),
            Owner::Wayland(_) => match target {
                SelectionTarget::Clipboard => {
                    request_data_device_client_selection(&self.seat, name, fd)
                        .map_err(|error| error.to_string())
                }
                SelectionTarget::Primary => request_primary_client_selection(&self.seat, name, fd)
                    .map_err(|error| error.to_string()),
            },
            Owner::X11(_) => match &mut self.xwm {
                Some(xwm) => xwm
                    .send_selection(target, name, fd, self.handle.clone())
                    .map_err(|error| error.to_string()),
                None => Ok(()),
            },
            Owner::Client(formats) => {
                let format = formats
                    .iter()
                    .find(|(kind, _)| kind.types().contains(&name.as_str()));
                if let Some(&(kind, format)) = format
                    && self.clipboard.pastes.len() < MAX_PASTES
                {
                    self.clipboard.pastes.push_back(Paste {
                        kind,
                        format,
                        name,
                        fd,
                    });
                    if self.clipboard.pastes.len() == 1 {
                        self.ask_client();
                    }
                }
                Ok(())
            }
        };
        if let Err(error) = done {
            warn!(error, "could not paste");
        }
    }

    fn ask_client(&self) {
        if let (Some(link), Some(paste)) = (&self.link, self.clipboard.pastes.front()) {
            link.clipboard(ClipboardMessage::SendInitiatePaste(paste.format));
        }
    }

    fn client_pastes(&mut self, format: ClipboardFormatId) {
        let Some(link) = self.link.clone() else {
            return;
        };
        let kind = Kind::of(&ClipboardFormat::new(format)).or(Kind::of_id(format));
        let types = self.clipboard.clipboard.types();
        let wanted = kind.and_then(|kind| Some((kind, kind.best_of(&types)?)));
        let mut source = None;
        if self.clipboard.clipboard.is_app()
            && let Some((kind, name)) = wanted
        {
            match pipe_with(PipeFlags::CLOEXEC) {
                Ok((reader, writer)) => {
                    self.provide(SelectionTarget::Clipboard, name, writer);
                    source = Some((kind, reader));
                }
                Err(error) => warn!(%error, "could not make a pipe"),
            }
        }
        let _ = self.clipboard.requests.send(Request { link, source });
    }
}

fn deliver(paste: Paste, data: Vec<u8>) {
    let spawned = thread::Builder::new()
        .name("paste".to_owned())
        .spawn(move || {
            let Some(data) = convert::to_app(paste.kind, &paste.name, &data) else {
                return warn!(kind = ?paste.kind, "the client has sent something unreadable");
            };
            if let Err(error) = transfer::write(&paste.fd, &data) {
                debug!(%error, "an app did not take what it wanted to paste");
            }
        });
    if let Err(error) = spawned {
        warn!(%error, "could not paste");
    }
}

impl SelectionHandler for State {
    type SelectionUserData = ();

    fn new_selection(
        &mut self,
        target: SelectionTarget,
        source: Option<SelectionSource>,
        _: Seat<Self>,
    ) {
        let owner = source.map_or(Owner::Nobody, |source| Owner::Wayland(source.mime_types()));
        self.owned(target, owner);
    }

    fn send_selection(
        &mut self,
        target: SelectionTarget,
        name: String,
        fd: OwnedFd,
        _: Seat<Self>,
        (): &(),
    ) {
        self.provide(target, name, fd);
    }
}

impl PrimarySelectionHandler for State {
    fn primary_selection_state(&self) -> &PrimarySelectionState {
        &self.clipboard.primary_state
    }
}

impl wlr_data_control::DataControlHandler for State {
    fn data_control_state(&self) -> &wlr_data_control::DataControlState {
        &self.clipboard.wlr_control
    }
}

impl ext_data_control::DataControlHandler for State {
    fn data_control_state(&self) -> &ext_data_control::DataControlState {
        &self.clipboard.ext_control
    }
}

smithay::delegate_primary_selection!(State);
smithay::delegate_data_control!(State);
smithay::delegate_ext_data_control!(State);
