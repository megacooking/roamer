//! The connection to the desktop, and what is done with the messages of the host.

use std::{
    collections::BTreeMap,
    io::Write,
    os::fd::AsFd,
    sync::mpsc::TryRecvError,
    time::{Duration, Instant},
};

use anyhow::Context;
use roamer_protocol::{
    lanes::Message,
    stream::{self, Hello, Picture, Shown, ToClient, ToHost},
};
use rustix::event::{PollFd, PollFlags, poll};
use tracing::{debug, trace, warn};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop,
    globals::{GlobalList, GlobalListContents, registry_queue_init},
    protocol::{
        wl_compositor::WlCompositor,
        wl_output::{self, WlOutput},
        wl_registry::{self, WlRegistry},
        wl_shm::WlShm,
        wl_shm_pool::WlShmPool,
        wl_surface::{self, WlSurface},
    },
};
use wayland_protocols::xdg::{
    decoration::zv1::client::zxdg_decoration_manager_v1::ZxdgDecorationManagerV1,
    shell::client::{
        xdg_positioner::XdgPositioner,
        xdg_wm_base::{self, XdgWmBase},
    },
    xdg_output::zv1::client::{
        zxdg_output_manager_v1::ZxdgOutputManagerV1,
        zxdg_output_v1::{self, ZxdgOutputV1},
    },
};

use crate::{
    clipboard::Clipboard,
    h264,
    host::{Host, Replies},
    input::Input,
    speakers::Speakers,
    window::Window,
};

/// Pictures may come before their window, but not this much.
const ORPHANED: Duration = Duration::from_secs(30);

pub struct App {
    pub handle: QueueHandle<Self>,
    pub compositor: WlCompositor,
    pub shm: WlShm,
    pub shell: XdgWmBase,
    /// Without it the host draws the title bars.
    pub decorations: Option<ZxdgDecorationManagerV1>,
    pub replies: Replies,
    /// The desktop finds the icon with it.
    pub app: String,
    pub windows: BTreeMap<u32, Window>,
    pub input: Input,
    pub clipboard: Option<Clipboard>,
    screens: BTreeMap<u32, Screen>,
    speakers: Option<Speakers>,
    /// Somebody waits to hear of the first window.
    pub announced: bool,
}

/// Its size, once in its own pixels and once as the windows see it.
#[derive(Default)]
struct Screen {
    pixels: (i32, i32),
    scale: i32,
    logical: Option<(i32, i32)>,
}

impl Screen {
    fn size(&self) -> (i32, i32) {
        let scale = self.scale.max(1);
        let scaled = (self.pixels.0 / scale, self.pixels.1 / scale);
        self.logical.unwrap_or(scaled)
    }
}

fn connect(replies: Replies, app: String) -> anyhow::Result<(Connection, EventQueue<App>, App)> {
    let connection = Connection::connect_to_env().context("there is no Wayland desktop")?;
    let (globals, queue) = registry_queue_init::<App>(&connection)?;
    let handle = queue.handle();
    let missing = "the desktop lacks a part of Wayland";
    let input = Input::new(&globals, &handle).context(missing)?;
    let app = App {
        compositor: globals.bind(&handle, 4..=6, ()).context(missing)?,
        shm: globals.bind(&handle, 1..=1, ()).context(missing)?,
        shell: globals.bind(&handle, 1..=6, ()).context(missing)?,
        decorations: globals.bind(&handle, 1..=1, ()).ok(),
        clipboard: Clipboard::new(&globals, &handle, input.seat()),
        input,
        replies,
        app,
        windows: BTreeMap::new(),
        screens: screens(&globals, &handle),
        speakers: None,
        announced: false,
        handle,
    };
    Ok((connection, queue, app))
}

fn screens(globals: &GlobalList, handle: &QueueHandle<App>) -> BTreeMap<u32, Screen> {
    let manager: Option<ZxdgOutputManagerV1> = globals.bind(handle, 2..=3, ()).ok();
    let outputs = globals.contents().clone_list();
    let outputs = outputs
        .into_iter()
        .filter(|global| global.interface == WlOutput::interface().name);
    let bind = |global: wayland_client::globals::Global| {
        let (name, version) = (global.name, global.version.min(3));
        let output: WlOutput = globals.registry().bind(name, version, handle, name);
        if let Some(manager) = &manager {
            manager.get_xdg_output(&output, handle, name);
        }
        (name, Screen::default())
    };
    outputs.map(bind).collect()
}

/// Whether this desktop can show the windows.
pub fn check() -> anyhow::Result<()> {
    let (nobody, _) = tokio::sync::mpsc::unbounded_channel();
    connect(Replies::new(nobody), String::new()).map(drop)
}

/// Shows the windows until the host ends the connection.
pub fn show(app: String) -> anyhow::Result<()> {
    let pipe = std::io::stdin().as_fd().try_clone_to_owned()?;
    let host = Host::on(pipe)?;
    let (connection, mut queue, mut app) = connect(host.replies.clone(), app)?;
    // The seat, then its keyboard, then the keymap.
    for _ in 0..3 {
        queue.roundtrip(&mut app)?;
    }
    app.hello();
    loop {
        queue.dispatch_pending(&mut app)?;
        loop {
            match host.messages.try_recv() {
                Ok((message, arrived)) => app.message(message, arrived),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Ok(()),
            }
        }
        app.tell_focus();
        let next = app.ask_for_sizes();
        connection.flush()?;
        let Some(guard) = queue.prepare_read() else {
            continue;
        };
        let mut both = [
            PollFd::from_borrowed_fd(guard.connection_fd(), PollFlags::IN),
            PollFd::from_borrowed_fd(host.woken.as_fd(), PollFlags::IN),
        ];
        let next = next.map(|time| time.try_into()).transpose()?;
        match poll(&mut both, next.as_ref()) {
            Ok(_) | Err(rustix::io::Errno::INTR) => {}
            Err(error) => return Err(error.into()),
        }
        let [desktop, from_host] = both.map(|it| !it.revents().is_empty());
        if desktop {
            guard.read().context("the desktop is gone")?;
        } else {
            drop(guard);
        }
        if from_host {
            host.rest();
        }
    }
}

impl App {
    fn hello(&mut self) {
        let sizes = self.screens.values().map(Screen::size);
        let largest = sizes.max_by_key(|(width, height)| i64::from(*width) * i64::from(*height));
        let (width, height) = largest
            .filter(|size| size.0 > 0 && size.1 > 0)
            .unwrap_or((1920, 1080));
        let short = |length: i32| u16::try_from(length).unwrap_or(u16::MAX);
        let hello = Hello {
            desktop: (short(width), short(height)),
            keymap: self.input.keymap.take(),
            frames: self.decorations.is_some(),
            video: h264::is_there(),
        };
        debug!(desktop = ?hello.desktop, hello.frames, hello.video, "hello");
        self.replies.tell(&ToHost::Hello(hello));
        // From here on the host says what its apps copy.
        if self.clipboard.is_some() {
            self.replies.tell(&ToHost::Copied(Vec::new()));
        }
    }

    fn message(&mut self, (lane, message): Message, arrived: Instant) {
        match lane {
            stream::CONTROL => match serde_json::from_slice(&message) {
                Ok(message) => self.follow(message),
                // A newer host may say more.
                Err(error) => warn!(%error, "ignored a message"),
            },
            stream::SOUND => {
                let length = u32::try_from(message.len()).unwrap_or(u32::MAX);
                self.replies.tell(&ToHost::Heard(length));
                let speakers = self.speakers.get_or_insert_with(Speakers::new);
                speakers.play(message);
            }
            stream::CURSOR => self.take_cursor(&message),
            stream::CLIPBOARD => {
                if let Some(clipboard) = &mut self.clipboard {
                    clipboard.answered(message);
                }
            }
            window => self.picture(window, &message, arrived),
        }
    }

    fn follow(&mut self, message: ToClient) {
        match message {
            ToClient::Window(window) => self.know(window),
            ToClient::Gone(id) => {
                debug!(id, "a window is gone");
                self.hide(id);
                self.windows.remove(&id);
            }
            ToClient::Move(id) => self.start_move(id),
            ToClient::Resize(id, edge) => self.start_resize(id, edge),
            ToClient::Lock(window) => {
                self.input.unlock();
                self.input.locked = window;
                self.lock();
            }
            ToClient::Copied(contents) => {
                let serial = self.input.serial();
                if let Some(clipboard) = &mut self.clipboard {
                    clipboard.copied_there(contents, serial, &self.handle);
                }
            }
            ToClient::Paste(content) => match &self.clipboard {
                Some(clipboard) => clipboard.paste_there(content, &self.replies),
                None => self.replies.clipboard(None),
            },
        }
    }

    fn picture(&mut self, id: u32, message: &[u8], arrived: Instant) {
        let Some((picture, data)) = Picture::read(message) else {
            return warn!(id, "a picture is broken");
        };
        let began = Instant::now();
        let window = self
            .windows
            .entry(id)
            .or_insert_with(|| Window::new(arrived));
        if window.take(&picture, data) {
            self.show(id);
            self.draw(id, &picture.areas);
        } else {
            // The host soon sends the same place again, without loss.
            debug!(id, kind = ?picture.kind, "could not use a picture");
        }
        let micros = |time: Duration| u32::try_from(time.as_micros()).unwrap_or(u32::MAX);
        let shown = Shown {
            frame: picture.frame,
            waited: micros(began - arrived),
            took: micros(began.elapsed()),
        };
        trace!(id, bytes = message.len(), kind = ?picture.kind, ?shown);
        self.replies.tell(&ToHost::Shown(shown));
        self.windows.retain(|_, it| !it.is_orphan(ORPHANED));
    }

    /// Tells who has started this that there is something to see.
    pub fn announce(&mut self) {
        if !std::mem::replace(&mut self.announced, true) {
            let mut out = std::io::stdout();
            // Nobody may be listening.
            let _ = writeln!(out, "shown").and_then(|()| out.flush());
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for App {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlOutput, u32> for App {
    fn event(
        app: &mut Self,
        _: &WlOutput,
        event: wl_output::Event,
        name: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(screen) = app.screens.get_mut(name) else {
            return;
        };
        match event {
            wl_output::Event::Mode {
                flags: WEnum::Value(flags),
                width,
                height,
                ..
            } if flags.contains(wl_output::Mode::Current) => screen.pixels = (width, height),
            wl_output::Event::Scale { factor } => screen.scale = factor,
            _ => {}
        }
    }
}

impl Dispatch<ZxdgOutputV1, u32> for App {
    fn event(
        app: &mut Self,
        _: &ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        name: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zxdg_output_v1::Event::LogicalSize { width, height } = event
            && let Some(screen) = app.screens.get_mut(name)
        {
            screen.logical = Some((width, height));
        }
    }
}

/// It has the number of its window.
impl Dispatch<WlSurface, u32> for App {
    fn event(
        _: &mut Self,
        _: &WlSurface,
        _: wl_surface::Event,
        _: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<XdgWmBase, ()> for App {
    fn event(
        _: &mut Self,
        shell: &XdgWmBase,
        event: xdg_wm_base::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            shell.pong(serial);
        }
    }
}

delegate_noop!(App: WlCompositor);
delegate_noop!(App: ignore WlShm);
delegate_noop!(App: WlShmPool);
delegate_noop!(App: XdgPositioner);
delegate_noop!(App: ZxdgDecorationManagerV1);
delegate_noop!(App: ZxdgOutputManagerV1);
