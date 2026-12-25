//! A Wayland desktop.

mod clipboard;
mod ffmpeg;
mod input;
mod sound;
mod window;

use std::{
    collections::BTreeMap,
    io::ErrorKind,
    os::fd::{AsFd, OwnedFd},
    sync::mpsc,
    thread,
};

use anyhow::Context;
use roamer_protocol::{
    icon::{self, Icon},
    pipe::{Gone, Out, Pipe},
    rate,
    stream::{self, Area, Content, Edge, Hello},
    video::Codec,
};
use rustix::{
    event::{EventfdFlags, PollFd, PollFlags, eventfd, poll},
    io::Errno,
};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum,
    backend::WaylandError,
    delegate_noop,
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
    toplevel_icon::v1::client::{
        xdg_toplevel_icon_manager_v1::XdgToplevelIconManagerV1,
        xdg_toplevel_icon_v1::XdgToplevelIconV1,
    },
    xdg_output::zv1::client::{
        zxdg_output_manager_v1::ZxdgOutputManagerV1,
        zxdg_output_v1::{self, ZxdgOutputV1},
    },
};

use self::{clipboard::Clipboard, input::Input, window::Window};
pub use self::{ffmpeg::Decoder, sound::Playing};
use crate::{
    decoders::{Place, decoders},
    decoding::Decoding,
    session::Desktop,
    speakers::Speakers,
};

pub struct App {
    pub handle: QueueHandle<Self>,
    pub compositor: WlCompositor,
    pub shm: WlShm,
    pub shell: XdgWmBase,
    /// Without it the host draws the title bars.
    pub decorations: Option<ZxdgDecorationManagerV1>,
    /// Without it the desktop only finds the icon if the app is installed here, too.
    pub icon_manager: Option<XdgToplevelIconManagerV1>,
    icons: icon::Reader,
    pub replies: Out,
    /// The desktop finds the icon with it.
    pub app: String,
    pub windows: BTreeMap<u32, Window>,
    pub input: Input,
    pub clipboard: Option<Clipboard>,
    /// By the numbers that the desktop gives them.
    screens: BTreeMap<u32, Screen>,
    speakers: Speakers,
    decoding: Decoding,
    /// Somebody waits to hear of the first window.
    pub announced: bool,
}

struct Screen {
    /// Its size, once in its own pixels and once as the windows see it.
    pixels: (i32, i32),
    scale: i32,
    logical: Option<(i32, i32)>,
    /// How often it shows a new picture, in thousandths of a Hz.
    refresh: u32,
}

impl Default for Screen {
    fn default() -> Self {
        Self {
            pixels: (0, 0),
            scale: 1,
            logical: None,
            refresh: rate::USUAL,
        }
    }
}

impl Screen {
    fn size(&self) -> (i32, i32) {
        let scale = self.scale.max(1);
        let scaled = (self.pixels.0 / scale, self.pixels.1 / scale);
        self.logical.unwrap_or(scaled)
    }
}

fn connect(
    replies: Out,
    decoding: Decoding,
    app: String,
) -> anyhow::Result<(Connection, EventQueue<App>, App)> {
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
        icon_manager: globals.bind(&handle, 1..=1, ()).ok(),
        icons: icon::Reader::default(),
        clipboard: Clipboard::new(&globals, &handle, input.seat()),
        input,
        replies,
        app,
        windows: BTreeMap::new(),
        screens: screens(&globals, &handle),
        speakers: Speakers::default(),
        decoding,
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
    let (nobody, _) = mpsc::channel();
    connect(Out::new(nobody), Decoding::new(|| {})?, String::new())?;
    let decoder = Decoder::new(Codec::H264, Place::Cpu, (64, 64)).map(drop);
    decoder.context("it shows apps as video, which needs FFmpeg 5 to 9 (libavcodec)")
}

/// Shows the windows until the host ends the connection.
pub fn show(app: String) -> anyhow::Result<()> {
    // The host will ask soon.
    thread::spawn(decoders);
    let from = std::io::stdin().as_fd().try_clone_to_owned()?;
    let to = std::io::stdout().as_fd().try_clone_to_owned()?;
    // Can be read when there is a message, or when there will be none.
    let flags = EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK;
    let woken = eventfd(0, flags).context("make an event")?;
    let (wake, wake_too) = (woken.try_clone()?, woken.try_clone()?);
    let mut host = Pipe::on(from.into(), to.into(), move || notify(&wake))?;
    let decoding = Decoding::new(move || notify(&wake_too))?;
    let (connection, mut queue, mut app) = connect(host.out.clone(), decoding, app)?;
    // The seat, then its keyboard, then the keymap.
    for _ in 0..3 {
        queue.roundtrip(&mut app)?;
    }
    let hello = app.introduce();
    let has_clipboard = app.clipboard.is_some();
    app.hello(hello, has_clipboard);
    loop {
        queue.dispatch_pending(&mut app)?;
        loop {
            match host.message() {
                Ok(Some((message, arrived))) => app.message(message, arrived),
                Ok(None) => break,
                Err(Gone) => return Ok(()),
            }
        }
        app.show_pictures();
        app.tell_focus();
        app.tell_refresh();
        let next = app.ask_for_sizes();
        connection.flush()?;
        let Some(guard) = queue.prepare_read() else {
            continue;
        };
        let mut both = [
            PollFd::from_borrowed_fd(guard.connection_fd(), PollFlags::IN),
            PollFd::from_borrowed_fd(woken.as_fd(), PollFlags::IN),
        ];
        let next = next.map(|time| time.try_into()).transpose()?;
        match poll(&mut both, next.as_ref()) {
            Ok(_) | Err(Errno::INTR) => {}
            Err(error) => return Err(error.into()),
        }
        let [desktop, from_host] = both.map(|it| !it.revents().is_empty());
        if desktop {
            match guard.read() {
                // There is nothing to read after all, so it waits again.
                Err(WaylandError::Io(error)) if error.kind() == ErrorKind::WouldBlock => {}
                read => drop(read.context("the desktop is gone")?),
            }
        } else {
            drop(guard);
        }
        if from_host {
            let _ = rustix::io::read(&woken, &mut [0; 8]);
        }
    }
}

/// It fails only if it was told more than often enough.
fn notify(event: &OwnedFd) {
    let _ = rustix::io::write(event, &1_u64.to_ne_bytes());
}

impl App {
    fn introduce(&mut self) -> Hello {
        let sizes = self.screens.values().map(Screen::size);
        let largest = sizes.max_by_key(|(width, height)| i64::from(*width) * i64::from(*height));
        let (width, height) = largest
            .filter(|size| size.0 > 0 && size.1 > 0)
            .unwrap_or((1920, 1080));
        let short = |length: i32| u16::try_from(length).unwrap_or(u16::MAX);
        let refresh = self.screens.values().map(|screen| screen.refresh).max();
        let refresh = refresh.unwrap_or(rate::USUAL);
        Hello {
            desktop: (short(width), short(height)),
            refresh,
            keymap: self.input.keymap.take(),
            keyboard_layout: 0,
            frames: self.decorations.is_some(),
            // In Wayland a program cannot place its windows.
            screens: Vec::new(),
            decoders: decoders().told(refresh),
        }
    }
}

impl Desktop for App {
    type Window = Window;

    fn replies(&self) -> &Out {
        &self.replies
    }

    fn speakers(&mut self) -> &mut Speakers {
        &mut self.speakers
    }

    fn decoding(&self) -> &Decoding {
        &self.decoding
    }

    fn windows(&mut self) -> &mut BTreeMap<u32, Window> {
        &mut self.windows
    }

    fn icons(&mut self) -> &mut icon::Reader {
        &mut self.icons
    }

    fn know(&mut self, window: stream::Window) {
        self.know_window(window);
    }

    fn hide(&mut self, id: u32) {
        self.hide_window(id);
    }

    fn show(&mut self, id: u32) {
        self.show_window(id);
    }

    fn draw(&mut self, id: u32, areas: &[Area]) {
        self.draw_window(id, areas);
    }

    fn start_move(&mut self, id: u32) {
        self.move_window(id);
    }

    fn start_resize(&mut self, id: u32, edge: Edge) {
        self.resize_window(id, edge);
    }

    fn lock(&mut self, window: Option<u32>) {
        self.input.unlock();
        self.input.locked = window;
        self.lock_pointer();
    }

    fn give_icon(&mut self, id: u32, icon: Icon) {
        self.change_icon(id, icon);
    }

    fn take_cursor(&mut self, message: &[u8]) {
        self.draw_cursor(message);
    }

    fn copied_there(&mut self, contents: Vec<Content>) {
        let serial = self.input.serial();
        if let Some(clipboard) = &mut self.clipboard {
            clipboard.copied_there(contents, serial, &self.handle);
        }
    }

    fn paste_there(&mut self, content: Content) {
        match &self.clipboard {
            Some(clipboard) => clipboard.paste_there(content, &self.replies),
            None => self.replies.clipboard(None),
        }
    }

    fn pasted_here(&mut self, answer: Vec<u8>) {
        if let Some(clipboard) = &mut self.clipboard {
            clipboard.answered(answer);
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for App {
    fn event(
        app: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        handle: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } if interface == WlOutput::interface().name => {
                let _: WlOutput = registry.bind(name, version.min(3), handle, name);
                app.screens.insert(name, Screen::default());
            }
            wl_registry::Event::GlobalRemove { name } => {
                app.screens.remove(&name);
            }
            _ => {}
        }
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
                refresh,
            } if flags.contains(wl_output::Mode::Current) => {
                screen.pixels = (width, height);
                // 0 if the desktop does not know it.
                let refresh = u32::try_from(refresh).ok().filter(|refresh| *refresh > 0);
                screen.refresh = refresh.unwrap_or(rate::USUAL);
            }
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
        app: &mut Self,
        _: &WlSurface,
        event: wl_surface::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(window) = app.windows.get_mut(id) else {
            return;
        };
        match event {
            wl_surface::Event::Enter { output } => window.screens.extend(output.data::<u32>()),
            wl_surface::Event::Leave { output } => {
                window.screens.retain(|it| Some(it) != output.data::<u32>());
            }
            _ => {}
        }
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
// It says which sizes it likes. The host does not know the desktop, and sends some of all.
delegate_noop!(App: ignore XdgToplevelIconManagerV1);
delegate_noop!(App: XdgToplevelIconV1);
delegate_noop!(App: ZxdgOutputManagerV1);
