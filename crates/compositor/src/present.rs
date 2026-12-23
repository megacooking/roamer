//! Turns the contents of windows into graphics for the client.
//!
//! This is the only thread that touches pixels, so that the thread that
//! handles input never waits for them.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc,
        mpsc::{self, Receiver, RecvTimeoutError},
    },
    thread,
    time::Instant,
};

use ironrdp_egfx::{
    pdu::{Avc420Region, PixelFormat},
    server::PlanarRegion,
};
use ironrdp_pdu::geometry::ExclusiveRectangle;
use rayon::iter::{IntoParallelIterator, IntoParallelRefIterator, ParallelIterator};
use smithay::{
    backend::{
        allocator::{Format, dmabuf::Dmabuf},
        renderer::sync::SyncPoint,
    },
    reexports::calloop::channel::Sender,
    utils::{Logical, Rectangle, Size},
    wayland::dmabuf::ImportNotifier,
};
use tracing::{debug, warn};

use crate::{
    gpu::{self, Gpu},
    lossy::{self, Lossy},
    pixels::{Canvas, Image, Layer, Pixels},
    planar,
    rdp::Link,
    state::State,
    title::{self, Painter, TitleBar},
    video::{self, Backend, Encoder},
};

const MAX_THREADS: usize = 8;
/// How many rough tiles are sent again at once. The client needs a few
/// milliseconds for them, so a new frame never has to wait for long.
const EXACT_TILES: usize = 64;

pub enum ToPresenter {
    /// Whom to send to from now on.
    Client(Option<Link>),
    Frame(Frame),
    Remove(u32),
    /// An app wants to use this buffer.
    Import(Dmabuf, ImportNotifier),
    /// The client has shown a frame, so there may be room for another one.
    Shown,
}

/// The new contents of a window. Its answer is [`Done`].
pub struct Frame {
    pub window: u32,
    pub size: Size<i32, Logical>,
    /// From the bottom to the top.
    pub layers: Vec<Layer>,
    /// Drawn at the top, over the layers.
    pub title_bar: Option<TitleBar>,
    /// The changed parts, in the window's coordinates.
    pub damage: Vec<Rectangle<i32, Logical>>,
}

/// The frame of this window is on its way and its buffers are free.
pub struct Done(pub u32);

/// `gpu` draws the windows of apps that use it too, and encodes video, if it can.
/// The formats are those of the buffers that apps can share with it.
pub fn start(
    to_main: Sender<Done>,
    gpu: Option<PathBuf>,
) -> anyhow::Result<(mpsc::Sender<ToPresenter>, Vec<Format>)> {
    // More of them wait for memory rather than do more, and the apps need cores too.
    let cores = thread::available_parallelism()?.get();
    rayon::ThreadPoolBuilder::new()
        .num_threads(cores.div_ceil(2).min(MAX_THREADS))
        .thread_name(|number| format!("pixels-{number}"))
        .build_global()?;
    let (sender, receiver) = mpsc::channel();
    let (found, formats) = mpsc::channel();
    thread::Builder::new()
        .name("present".to_owned())
        .spawn(move || {
            let backend = Backend::find(gpu.as_deref());
            // Its context belongs to this thread.
            let gpu = gpu.and_then(|path| {
                let gpu = Gpu::open(&path);
                gpu.inspect_err(|error| warn!(%error, "apps cannot use the GPU"))
                    .ok()
            });
            let _ = found.send(gpu.as_ref().map(Gpu::formats).unwrap_or_default());
            Presenter::new(to_main, backend, gpu).run(&receiver);
        })?;
    Ok((sender, formats.recv()?))
}

/// The new part of a window as video.
struct Video {
    encoded: Vec<u8>,
    areas: Areas,
    /// What video cannot show.
    rest: Areas,
}

type Areas = Vec<Rectangle<i32, Logical>>;

struct Presenter {
    to_main: Sender<Done>,
    link: Option<Link>,
    windows: HashMap<u32, Window>,
    painter: Painter,
    /// Nothing if this machine cannot encode video.
    backend: Option<Backend>,
    gpu: Option<Gpu>,
    started: Instant,
}

#[derive(Default)]
struct Window {
    /// If the contents are on the GPU, only some of them are here.
    canvas: Canvas,
    on_gpu: Option<gpu::Canvas>,
    /// The client's surface, which has the size of the canvas.
    surface: Option<u16>,
    title_bar: Option<(TitleBar, Arc<Image>)>,
    /// Waits until the client has shown earlier frames.
    waiting: Option<Frame>,
    encoder: Option<Encoder>,
    lossy: Lossy,
}

impl Presenter {
    fn new(to_main: Sender<Done>, backend: Option<Backend>, gpu: Option<Gpu>) -> Self {
        Self {
            to_main,
            link: None,
            windows: HashMap::new(),
            painter: Painter::default(),
            backend,
            gpu,
            started: Instant::now(),
        }
    }

    fn run(mut self, receiver: &Receiver<ToPresenter>) {
        loop {
            let message = match self.refine() {
                None => receiver.recv().map_err(RecvTimeoutError::from),
                Some(at) => receiver.recv_timeout(at.saturating_duration_since(Instant::now())),
            };
            let message = match message {
                Ok(message) => message,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return,
            };
            match message {
                ToPresenter::Client(link) => {
                    self.link = link;
                    let waiting: Vec<_> = self.windows.drain().collect();
                    for (id, window) in waiting {
                        if window.waiting.is_some() {
                            self.done(id);
                        }
                    }
                }
                ToPresenter::Frame(frame) => {
                    let id = frame.window;
                    self.windows.entry(id).or_default().waiting = Some(frame);
                    self.present(id);
                }
                ToPresenter::Import(buffer, notifier) => {
                    let gpu = self.gpu.as_mut();
                    if gpu.is_some_and(|gpu| gpu.can_show(&buffer)) {
                        // It fails if the app is gone.
                        let _ = notifier.successful::<State>();
                    } else {
                        notifier.failed();
                    }
                }
                ToPresenter::Remove(id) => {
                    let surface = self.windows.remove(&id).and_then(|window| window.surface);
                    if let (Some(surface), Some(link)) = (surface, &self.link) {
                        link.graphics(|server| server.delete_surface(surface));
                    }
                }
                ToPresenter::Shown => {
                    let waiting =
                        |(id, window): (&u32, &Window)| window.waiting.is_some().then_some(*id);
                    let ids: Vec<_> = self.windows.iter().filter_map(waiting).collect();
                    for id in ids {
                        self.present(id);
                    }
                }
            }
        }
    }

    /// Sends some of what the client has only roughly and has not changed for a
    /// while. Returns when there is more to do.
    fn refine(&mut self) -> Option<Instant> {
        let link = self.link.as_ref()?;
        let next = self
            .windows
            .values()
            .filter_map(|it| it.lossy.next())
            .min()?;
        let now = Instant::now();
        if next > now {
            return Some(next);
        }
        if link.graphics(|server| server.should_backpressure()) {
            // `Shown` comes when there is room.
            return None;
        }
        let time = timestamp(self.started);
        for window in self.windows.values_mut() {
            let Some(surface) = window.surface else {
                continue;
            };
            let calm = window.lossy.take_calm(now, EXACT_TILES);
            if !calm.is_empty() {
                window.send_exactly(link, self.gpu.as_mut(), surface, &calm, time);
                break;
            }
        }
        self.windows.values().filter_map(|it| it.lossy.next()).min()
    }

    fn done(&self, id: u32) {
        let _ = self.to_main.send(Done(id));
    }

    fn present(&mut self, id: u32) {
        let Some(window) = self.windows.get_mut(&id) else {
            return;
        };
        let Some(link) = &self.link else {
            window.waiting = None;
            return self.done(id);
        };
        if link.graphics(|server| server.should_backpressure()) {
            return;
        }
        let Some(mut frame) = window.waiting.take() else {
            return;
        };
        let whole = Rectangle::from_size(frame.size);
        if window.surface.is_none() || window.canvas.size() != frame.size {
            let (Ok(width), Ok(height)) =
                (u16::try_from(frame.size.w), u16::try_from(frame.size.h))
            else {
                warn!(size = ?frame.size, "a window is too large to show");
                return self.done(id);
            };
            let old = window.surface.take();
            window.surface = link.graphics(|server| {
                let surface =
                    server.create_surface_with_format(width, height, PixelFormat::ARgb)?;
                server.map_surface_to_window(surface, id.into(), width.into(), height.into());
                if let Some(old) = old {
                    server.delete_surface(old);
                }
                Some(surface)
            });
            window.canvas.resize(frame.size);
            window.lossy.resize(frame.size);
            window.encoder = None;
            window.on_gpu = None;
            frame.damage = vec![whole];
        }
        let Some(surface) = window.surface else {
            debug!(id, "the client takes no graphics now");
            return self.done(id);
        };
        let mut damage: Vec<_> = frame
            .damage
            .iter()
            .filter_map(|area| area.intersection(whole))
            .collect();
        if let Some(title_bar) = frame.title_bar.take() {
            let layer = window.title_layer(title_bar, &mut self.painter);
            frame.layers.push(layer);
        }
        let mut in_use = None;
        if frame.layers.iter().any(Layer::is_on_gpu)
            && let Some(gpu) = &mut self.gpu
        {
            match window.draw_on_gpu(gpu, &frame.layers, &mut damage) {
                Ok(done) => in_use = Some((done, frame.layers)),
                Err(error) => {
                    warn!(%error, "could not show a window");
                    return self.done(id);
                }
            }
        } else {
            if window.on_gpu.take().is_some() {
                damage = vec![whole];
            }
            for area in &damage {
                window.canvas.draw(&frame.layers, *area);
            }
            // The app gets its buffers back before the rest is done.
            drop(frame.layers);
        }
        let time = timestamp(self.started);
        let now = Instant::now();
        let mut exact = damage;
        if let Some(backend) = &self.backend
            && window.lossy.is_video(&exact, now)
            && video::fits(frame.size)
            && link.graphics(|server| server.supports_avc420())
        {
            match window.encode(backend, self.gpu.as_mut(), &exact) {
                Ok(video) => {
                    let regions: Vec<_> = video.areas.iter().map(|area| region(*area)).collect();
                    let sent = link.graphics(|server| {
                        server.try_send_avc420_frame(surface, &video.encoded, &regions, time)
                    });
                    match sent {
                        Ok(_) => {
                            for area in video.areas {
                                window.lossy.sent_roughly(area, now);
                            }
                            exact = video.rest;
                        }
                        Err(error) => {
                            warn!(?error, "could not send video");
                            // The client misses a picture that others build on.
                            window.encoder = None;
                        }
                    }
                }
                Err(error) => {
                    warn!(%error, "no more video, because it could not be encoded");
                    window.encoder = None;
                    self.backend = None;
                }
            }
        }
        window.send_exactly(link, self.gpu.as_mut(), surface, &exact, time);
        if let Some((done, layers)) = in_use {
            // It has only read them for a moment, most likely long ago.
            let _ = done.wait();
            drop(layers);
            if let Some(gpu) = &mut self.gpu {
                gpu.tidy();
            }
        }
        self.done(id);
    }
}

impl Window {
    /// The damage grows if there is nothing on the GPU yet.
    fn draw_on_gpu(
        &mut self,
        gpu: &mut Gpu,
        layers: &[Layer],
        damage: &mut Areas,
    ) -> anyhow::Result<SyncPoint> {
        let size = self.canvas.size();
        let canvas = match &mut self.on_gpu {
            Some(canvas) => canvas,
            None => {
                *damage = vec![Rectangle::from_size(size)];
                self.on_gpu.insert(gpu.canvas(size)?)
            }
        };
        gpu.draw(canvas, layers, damage)
    }

    /// Makes video of the damage, but not where a window is translucent.
    fn encode(
        &mut self,
        backend: &Backend,
        gpu: Option<&mut Gpu>,
        damage: &Areas,
    ) -> anyhow::Result<Video> {
        let size = self.canvas.size();
        let tiles: Vec<_> = damage.iter().flat_map(|area| lossy::tiles(*area)).collect();
        let mut on_gpu = gpu.zip(self.on_gpu.as_mut());
        let opaque: Vec<_> = if let Some((gpu, contents)) = &mut on_gpu {
            let opaque = gpu.opaque_tiles(contents)?;
            let columns = lossy::grid(size).0;
            let is_opaque = |area: &Rectangle<i32, Logical>| {
                let tile = area.loc.y / lossy::TILE * columns + area.loc.x / lossy::TILE;
                usize::try_from(tile).is_ok_and(|tile| opaque.get(tile) == Some(&true))
            };
            tiles.iter().map(is_opaque).collect()
        } else {
            let canvas = &self.canvas;
            let is_opaque = |area: &Rectangle<i32, Logical>| canvas.is_opaque(*area);
            tiles.par_iter().map(is_opaque).collect()
        };
        let pick = |wanted| {
            let tiles = tiles.iter().zip(&opaque);
            let tiles = tiles.filter(|(_, opaque)| **opaque == wanted);
            lossy::join(tiles.map(|(area, _)| *area))
        };
        let (areas, rest) = (pick(true), pick(false));

        let whole = vec![Rectangle::from_size(size)];
        let (encoder, new) = match &mut self.encoder {
            Some(encoder) => (encoder, &areas),
            None => (self.encoder.insert(Encoder::new(backend, size)?), &whole),
        };
        let encoded = if let Some((gpu, contents)) = &mut on_gpu {
            if let Ok(planes) = encoder.shared() {
                gpu.convert(contents, planes, new)?;
                encoder.encode_shared()?
            } else {
                gpu.read(contents, new, &mut self.canvas)?;
                encoder.encode(&self.canvas, new)?
            }
        } else {
            encoder.encode(&self.canvas, new)?
        };
        Ok(Video {
            encoded,
            areas,
            rest,
        })
    }

    /// Without any loss.
    fn send_exactly(
        &mut self,
        link: &Link,
        gpu: Option<&mut Gpu>,
        surface: u16,
        areas: &Areas,
        time: u32,
    ) {
        let whole = Rectangle::from_size(self.canvas.size());
        let areas: Vec<_> = areas
            .iter()
            .filter_map(|area| area.intersection(whole))
            .collect();
        if areas.is_empty() {
            return;
        }
        if let Some((gpu, contents)) = gpu.zip(self.on_gpu.as_mut())
            && let Err(error) = gpu.read(contents, &areas, &mut self.canvas)
        {
            warn!(%error, "could not read a window from the GPU");
            return;
        }
        let canvas = &self.canvas;
        let tiles: Vec<_> = areas.into_iter().flat_map(planar::tiles).collect();
        let regions: Vec<_> = tiles
            .into_par_iter()
            .map(|area| PlanarRegion {
                destination: rectangle(area),
                bitmap_data: planar::encode(canvas, area),
                alpha: None,
            })
            .collect();
        let sent =
            link.graphics(|server| server.try_send_planar_update(surface, None, regions, time));
        if let Err(error) = sent {
            warn!(?error, "could not send a frame");
        }
    }

    fn title_layer(&mut self, bar: TitleBar, painter: &mut Painter) -> Layer {
        let width = bar.width;
        let image = match &self.title_bar {
            Some((old, image)) if *old == bar => image.clone(),
            _ => {
                let image = Arc::new(painter.paint(&bar));
                self.title_bar = Some((bar, image.clone()));
                image
            }
        };
        let area = Rectangle::from_size((width, title::HEIGHT).into());
        Layer {
            pixels: Pixels::Image(image),
            source: area.to_f64(),
            area,
        }
    }
}

fn timestamp(started: Instant) -> u32 {
    u32::try_from(started.elapsed().as_millis() % 86_400_000).expect("a day has fewer milliseconds")
}

fn region(area: Rectangle<i32, Logical>) -> Avc420Region {
    let area = rectangle(area);
    let (quantizer, quality) = (video::QUALITY, 100);
    Avc420Region::new(
        area.left,
        area.top,
        area.right,
        area.bottom,
        quantizer,
        quality,
    )
}

/// Everything here lies in a window, whose size has been checked.
fn rectangle(area: Rectangle<i32, Logical>) -> ExclusiveRectangle {
    let edge = |value: i32| u16::try_from(value).expect("inside a window");
    ExclusiveRectangle {
        left: edge(area.loc.x),
        top: edge(area.loc.y),
        right: edge(area.loc.x + area.size.w),
        bottom: edge(area.loc.y + area.size.h),
    }
}
