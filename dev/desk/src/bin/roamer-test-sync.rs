//! An app that uses explicit sync in every way that ordinary ones hardly ever do. The part
//! `sync` of dev/e2e/client.py shows it and looks at its window.
//!
//!     roamer-test-sync late|never|release
//!
//! It draws with the CPU, but into buffers of the GPU, so that it alone decides when they
//! are finished. What it finds out goes to /share/sync-MODE.

use std::{
    fs::OpenOptions,
    os::fd::{AsFd, OwnedFd},
    path::Path,
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, bail, ensure};
use smithay::{
    backend::{
        allocator::{
            Allocator, Buffer as _, Fourcc, Modifier,
            dmabuf::{AsDmabuf, Dmabuf, DmabufMappingMode},
            gbm::{GbmAllocator, GbmBufferFlags, GbmDevice},
        },
        drm::DrmDeviceFd,
    },
    reexports::drm::control::{Device, syncobj},
    utils::DeviceFd,
};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop, event_created_child,
    globals::{GlobalList, GlobalListContents, registry_queue_init},
    protocol::{
        wl_buffer::WlBuffer, wl_callback::WlCallback, wl_compositor::WlCompositor, wl_registry,
        wl_surface::WlSurface,
    },
};
use wayland_protocols::{
    wp::{
        linux_dmabuf::zv1::client::{
            zwp_linux_buffer_params_v1::{self, Flags, ZwpLinuxBufferParamsV1},
            zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
        },
        linux_drm_syncobj::v1::client::{
            wp_linux_drm_syncobj_manager_v1::WpLinuxDrmSyncobjManagerV1,
            wp_linux_drm_syncobj_surface_v1::WpLinuxDrmSyncobjSurfaceV1,
            wp_linux_drm_syncobj_timeline_v1::WpLinuxDrmSyncobjTimelineV1,
        },
    },
    xdg::shell::client::{
        xdg_surface::{self, XdgSurface},
        xdg_toplevel::{self, XdgToplevel},
        xdg_wm_base::{self, XdgWmBase},
    },
};

const SIZE: (u32, u32) = (640, 480);
/// How long anything may take.
const PATIENCE: Duration = Duration::from_secs(5);

const GREEN: u32 = 0xff_10_c0_10;
const BLUE: u32 = 0xff_10_10_c0;
const YELLOW: u32 = 0xff_c0_c0_10;
/// Nobody may ever see it.
const RED: u32 = 0xff_ff_00_80;

#[derive(Default)]
struct State {
    configured: u32,
    frames: u32,
    is_closed: bool,
    made: Option<Option<WlBuffer>>,
}

struct App {
    queue: EventQueue<State>,
    handle: QueueHandle<State>,
    state: State,
    globals: GlobalList,
    compositor: WlCompositor,
    shell: XdgWmBase,
    sync: WpLinuxDrmSyncobjManagerV1,
    device: DrmDeviceFd,
}

struct Window {
    surface: WlSurface,
    xdg: (XdgSurface, XdgToplevel),
    sync: WpLinuxDrmSyncobjSurfaceV1,
}

struct Buffer {
    device: DrmDeviceFd,
    object: syncobj::Handle,
    timeline: WpLinuxDrmSyncobjTimelineV1,
    memory: Dmabuf,
    buffer: WlBuffer,
    /// The last point of the timeline, which is the one of its release.
    last: u64,
}

impl Buffer {
    fn paint(&self, color: u32) -> anyhow::Result<()> {
        let memory = self.memory.map_plane(0, DmabufMappingMode::WRITE)?;
        let start = memory.ptr().cast::<u32>();
        for at in 0..memory.length() / 4 {
            // SAFETY: `at` lies in the memory. The compositor may read it at the same
            // time, and whether it does is what we test.
            #[expect(unsafe_code)]
            unsafe {
                start.add(at).write_volatile(color);
            }
        }
        Ok(())
    }

    /// Says that the contents are there.
    fn finish(&self) -> anyhow::Result<()> {
        let point = [self.last - 1];
        Ok(self
            .device
            .syncobj_timeline_signal(&[self.object], &point)?)
    }

    fn reached(&self) -> anyhow::Result<u64> {
        let mut value = [0];
        self.device
            .syncobj_timeline_query(&[self.object], &mut value, false)?;
        Ok(value[0])
    }

    fn is_free(&self) -> anyhow::Result<bool> {
        Ok(self.reached()? >= self.last)
    }
}

impl Window {
    /// Shows a buffer once it is finished.
    fn show(&self, buffer: &mut Buffer, rows: i32) {
        buffer.last += 2;
        let split = |value: u64| ((value >> 32) as u32, value as u32);
        let (high, low) = split(buffer.last - 1);
        self.sync.set_acquire_point(&buffer.timeline, high, low);
        let (high, low) = split(buffer.last);
        self.sync.set_release_point(&buffer.timeline, high, low);
        self.attach(buffer, rows);
    }

    /// `rows` says how much of it is new.
    fn attach(&self, buffer: &Buffer, rows: i32) {
        self.surface.attach(Some(&buffer.buffer), 0, 0);
        self.surface.damage_buffer(0, 0, i32::MAX, rows);
        self.surface.commit();
    }

    fn close(self) {
        self.sync.destroy();
        self.xdg.1.destroy();
        self.xdg.0.destroy();
        self.surface.destroy();
    }
}

impl App {
    fn start() -> anyhow::Result<Self> {
        let connection = Connection::connect_to_env()?;
        let (globals, queue) = registry_queue_init::<State>(&connection)?;
        let handle = queue.handle();
        let mut app = Self {
            compositor: globals.bind(&handle, 4..=4, ())?,
            shell: globals.bind(&handle, 1..=1, ())?,
            sync: globals
                .bind(&handle, 1..=1, ())
                .context("no explicit sync")?,
            device: open("/dev/dri/renderD128")?,
            handle,
            queue,
            state: State::default(),
            globals,
        };
        for number in 128..136 {
            let path = format!("/dev/dri/renderD{number}");
            if !Path::new(&path).exists() {
                continue;
            }
            app.device = open(&path)?;
            match app.buffer() {
                Ok(_) => return Ok(app),
                Err(error) => eprintln!("{path}: {error:#}"),
            }
        }
        bail!("no GPU has a buffer that the compositor takes")
    }

    fn wait(
        &mut self,
        what: &str,
        mut is_there: impl FnMut(&mut State) -> anyhow::Result<bool>,
    ) -> anyhow::Result<()> {
        let end = Instant::now() + PATIENCE;
        while !is_there(&mut self.state)? {
            ensure!(Instant::now() < end, "{what} takes too long");
            self.queue.roundtrip(&mut self.state)?;
            thread::sleep(Duration::from_micros(500));
        }
        Ok(())
    }

    fn pause(&mut self, time: Duration) -> anyhow::Result<()> {
        let end = Instant::now() + time;
        while Instant::now() < end {
            self.queue.roundtrip(&mut self.state)?;
            thread::sleep(Duration::from_millis(2));
        }
        Ok(())
    }

    fn buffer(&mut self) -> anyhow::Result<Buffer> {
        let device = GbmDevice::new(self.device.clone())?;
        let mut allocator = GbmAllocator::new(device, GbmBufferFlags::RENDERING);
        let (width, height) = SIZE;
        let memory = allocator
            .create_buffer(width, height, Fourcc::Xrgb8888, &[Modifier::Linear])?
            .export()?;
        let dmabuf: ZwpLinuxDmabufV1 = self.globals.bind(&self.handle, 3..=3, ())?;
        let params = dmabuf.create_params(&self.handle, ());
        let modifier = u64::from(memory.format().modifier);
        for (number, plane) in memory.handles().enumerate() {
            let offset = memory.offsets().nth(number).context("no offset")?;
            let stride = memory.strides().nth(number).context("no stride")?;
            let (high, low) = ((modifier >> 32) as u32, modifier as u32);
            params.add(plane, number as u32, offset, stride, high, low);
        }
        let format = Fourcc::Xrgb8888 as u32;
        params.create(width as i32, height as i32, format, Flags::empty());
        self.state.made = None;
        self.wait("a buffer", |state| Ok(state.made.is_some()))?;
        let buffer = self.state.made.take().flatten();
        let buffer = buffer.context("the compositor does not take the buffer")?;

        let object = self.device.create_syncobj(false)?;
        let file: OwnedFd = self.device.syncobj_to_fd(object, false)?;
        Ok(Buffer {
            device: self.device.clone(),
            object,
            timeline: self.sync.import_timeline(file.as_fd(), &self.handle, ()),
            memory,
            buffer,
            last: 0,
        })
    }

    fn window(&mut self, title: &str) -> anyhow::Result<Window> {
        let surface = self.compositor.create_surface(&self.handle, ());
        let xdg = self.shell.get_xdg_surface(&surface, &self.handle, ());
        let toplevel = xdg.get_toplevel(&self.handle, ());
        toplevel.set_title(title.to_owned());
        toplevel.set_min_size(SIZE.0 as i32, SIZE.1 as i32);
        toplevel.set_max_size(SIZE.0 as i32, SIZE.1 as i32);
        surface.commit();
        let before = self.state.configured;
        self.wait("a new window", |state| Ok(state.configured > before))?;
        Ok(Window {
            sync: self.sync.get_surface(&surface, &self.handle, ()),
            xdg: (xdg, toplevel),
            surface,
        })
    }

    /// Shows a finished picture and waits until the compositor wants the next one.
    fn show(&mut self, window: &Window, buffer: &mut Buffer, color: u32) -> anyhow::Result<()> {
        buffer.paint(color)?;
        let before = self.state.frames;
        window.surface.frame(&self.handle, ());
        window.show(buffer, i32::MAX);
        buffer.finish()?;
        self.wait("the next frame", |state| Ok(state.frames > before))
    }

    /// The buffer is finished only some time after the commit.
    fn late(&mut self) -> anyhow::Result<()> {
        let window = self.window("Sync late")?;
        let (mut first, mut second, third) = (self.buffer()?, self.buffer()?, self.buffer()?);
        self.show(&window, &mut first, GREEN)?;
        second.paint(RED)?;
        window.show(&mut second, i32::MAX);
        self.queue.roundtrip(&mut self.state)?;
        say("waiting", "ok")?;
        self.pause(Duration::from_secs(2))?;
        ensure!(!first.is_free()?, "the picture that shows was given back");
        second.paint(BLUE)?;
        second.finish()?;
        self.wait("the first buffer", |_| first.is_free())?;
        say("finished", "ok")?;
        self.pause(Duration::from_secs(2))?;

        // From now on without explicit sync.
        third.paint(YELLOW)?;
        window.sync.destroy();
        window.attach(&third, i32::MAX);
        self.wait("the second buffer", |_| second.is_free())?;
        say("implicit", "ok")?;
        self.wait_for_close()
    }

    /// The buffer is never finished. That is bad for its window, and for nothing else.
    fn never(&mut self) -> anyhow::Result<()> {
        let stuck = self.window("Sync stuck")?;
        let (mut shown, mut broken) = (self.buffer()?, self.buffer()?);
        self.show(&stuck, &mut shown, GREEN)?;
        broken.paint(RED)?;
        stuck.show(&mut broken, i32::MAX);
        // Even a finished one has to wait for its turn.
        let mut later = self.buffer()?;
        later.paint(RED)?;
        stuck.show(&mut later, i32::MAX);
        later.finish()?;

        let other = self.window("Sync other")?;
        let mut buffers = [self.buffer()?, self.buffer()?, self.buffer()?];
        for number in 0..60 {
            let color = if number % 2 == 0 { YELLOW } else { BLUE };
            let free = buffers
                .iter()
                .position(|buffer| buffer.is_free().unwrap_or(false));
            let free = free.context("the compositor keeps all buffers")?;
            self.show(&other, &mut buffers[free], color)?;
        }
        ensure!(
            broken.reached()? == 0,
            "something else has finished the buffer"
        );
        ensure!(!later.is_free()?, "a commit has overtaken another");
        say("stuck", "ok")?;
        self.wait("the test", |_| Ok(Path::new("/share/sync-go").exists()))?;
        stuck.close();
        self.wait("the buffers of the closed window", |_| {
            Ok(shown.is_free()? && broken.is_free()? && later.is_free()?)
        })?;
        say("closed", "ok")?;

        // None of these may leave anything behind.
        for _ in 0..50 {
            let window = self.window("Sync again")?;
            window.show(&mut broken, i32::MAX);
            self.queue.roundtrip(&mut self.state)?;
            window.close();
            self.wait("a buffer that was never shown", |_| broken.is_free())?;
        }
        say("again", "ok")?;
        self.wait_for_close()
    }

    /// Ruins every buffer as soon as the compositor gives it back.
    fn release(&mut self) -> anyhow::Result<()> {
        let window = self.window("Sync release")?;
        let mut pairs = [
            [self.buffer()?, self.buffer()?],
            [self.buffer()?, self.buffer()?],
        ];
        let mut third = self.buffer()?;
        say("running", "ok")?;
        for number in 0..300_u32 {
            let color = if number % 40 < 20 { GREEN } else { BLUE };
            // The other pair may still show.
            let [first, second] = &mut pairs[number as usize % 2];
            for buffer in [&*first, second] {
                self.wait("a free buffer", |_| buffer.is_free())?;
                buffer.paint(color)?;
            }
            let before = self.state.frames;
            window.surface.frame(&self.handle, ());
            window.show(first, i32::MAX);
            first.finish()?;
            self.queue.flush()?;
            // The second one comes at any time while the first one is read. It says that
            // nearly nothing in it is new, so what is read too late stays to be seen.
            thread::sleep(Duration::from_micros(u64::from(number % 25) * 100));
            window.show(second, 1);
            second.finish()?;
            self.queue.flush()?;
            let end = Instant::now() + Duration::from_millis(8);
            while Instant::now() < end {
                if first.is_free()? {
                    first.paint(RED)?;
                    break;
                }
            }
            self.wait("the next frame", |state| Ok(state.frames > before))?;

            // The same buffer twice. It is free again after the second time.
            if number % 10 == 0 {
                self.wait("a free buffer", |_| third.is_free())?;
                third.paint(color)?;
                window.show(&mut third, i32::MAX);
                third.finish()?;
                let once = third.last;
                self.queue.roundtrip(&mut self.state)?;
                window.show(&mut third, 1);
                third.finish()?;
                self.wait("the same buffer", |_| Ok(third.reached()? >= once))?;
            }
        }
        window.close();
        for buffer in pairs.iter().flatten().chain([&third]) {
            self.wait("the last buffers", |_| buffer.is_free())?;
        }
        Ok(())
    }

    fn wait_for_close(&mut self) -> anyhow::Result<()> {
        while !self.state.is_closed {
            self.pause(Duration::from_millis(50))?;
        }
        Ok(())
    }
}

fn open(path: &str) -> anyhow::Result<DrmDeviceFd> {
    let file = OpenOptions::new().read(true).write(true).open(path);
    let file = file.with_context(|| path.to_owned())?;
    Ok(DrmDeviceFd::new(DeviceFd::from(OwnedFd::from(file))))
}

fn say(name: &str, text: &str) -> anyhow::Result<()> {
    let path = format!("/share/sync-{name}");
    std::fs::write(format!("{path}.new"), text)?;
    Ok(std::fs::rename(format!("{path}.new"), path)?)
}

fn main() -> anyhow::Result<()> {
    let mode = std::env::args().nth(1).context("late, never or release")?;
    let run = || {
        let mut app = App::start()?;
        match &*mode {
            "late" => app.late(),
            "never" => app.never(),
            _ => app.release(),
        }
    };
    let result = run();
    say(
        &mode,
        &result.map_or_else(|error| format!("{error:#}"), |()| "ok".to_owned()),
    )
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlCallback, ()> for State {
    fn event(
        state: &mut Self,
        _: &WlCallback,
        _: <WlCallback as Proxy>::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.frames += 1;
    }
}

impl Dispatch<XdgWmBase, ()> for State {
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

impl Dispatch<XdgSurface, ()> for State {
    fn event(
        state: &mut Self,
        surface: &XdgSurface,
        event: xdg_surface::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            surface.ack_configure(serial);
            state.configured += 1;
        }
    }
}

impl Dispatch<XdgToplevel, ()> for State {
    fn event(
        state: &mut Self,
        _: &XdgToplevel,
        event: xdg_toplevel::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, xdg_toplevel::Event::Close) {
            state.is_closed = true;
        }
    }
}

impl Dispatch<ZwpLinuxBufferParamsV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ZwpLinuxBufferParamsV1,
        event: zwp_linux_buffer_params_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.made = Some(match event {
            zwp_linux_buffer_params_v1::Event::Created { buffer } => Some(buffer),
            _ => None,
        });
    }

    event_created_child!(State, ZwpLinuxBufferParamsV1, [
        zwp_linux_buffer_params_v1::EVT_CREATED_OPCODE => (WlBuffer, ()),
    ]);
}

delegate_noop!(State: WlCompositor);
delegate_noop!(State: WpLinuxDrmSyncobjManagerV1);
delegate_noop!(State: WpLinuxDrmSyncobjSurfaceV1);
delegate_noop!(State: WpLinuxDrmSyncobjTimelineV1);
delegate_noop!(State: ignore WlBuffer);
delegate_noop!(State: ignore WlSurface);
delegate_noop!(State: ignore ZwpLinuxDmabufV1);
