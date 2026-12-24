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
    time::{Duration, Instant},
};

use rayon::iter::{IntoParallelRefIterator, ParallelIterator};
use smithay::{
    backend::{
        allocator::{Format, dmabuf::Dmabuf},
        renderer::sync::SyncPoint,
    },
    reexports::calloop::channel::Sender,
    utils::{Logical, Point, Rectangle, Size},
    wayland::dmabuf::ImportNotifier,
};
use tracing::{debug, warn};

use crate::{
    flow::{Flow, Work},
    gpu::{self, Gpu},
    link::{Link, Surface},
    lossy::{self, Lossy},
    pixels::{Canvas, Image, Layer, Pixels},
    rdp::Shown,
    state::State,
    title::{self, Painter, TitleBar},
    video::{self, Backend, Choice, Encoder},
};

const MAX_THREADS: usize = 8;
/// How many rough tiles are sent again at once. The client needs a few
/// milliseconds for them, so a new frame never has to wait for long.
const EXACT_TILES: usize = 64;
/// Only for a client that is very far away or does not answer.
const MAX_IN_FLIGHT: u32 = 32;

pub enum ToPresenter {
    /// Whom to send to from now on.
    Client(Option<Link>),
    Frame(Frame),
    Remove(u32),
    /// An app wants to use this buffer.
    Import(Dmabuf, ImportNotifier),
    Shown(Shown),
}

pub enum FromPresenter {
    Done(Done),
    /// The client has shown the first frame of this window.
    Seen(u32),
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
    /// Where it is if the client shows a desktop and no windows.
    pub on_screen: Option<Point<i32, Logical>>,
}

/// The frame of this window is on its way and its buffers are free.
pub struct Done {
    pub window: u32,
    /// How long the frame waited for the client.
    pub held: Duration,
}

/// `gpu` draws the windows of apps that use it too, and encodes video, if it can.
/// `encoder` is the one that the owner has chosen for that.
/// The formats are those of the buffers that apps can share with it.
pub fn start(
    to_main: Sender<FromPresenter>,
    gpu: Option<PathBuf>,
    encoder: Option<Choice>,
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
            let backend = Backend::find(gpu.as_deref(), encoder);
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
    to_main: Sender<FromPresenter>,
    link: Option<Link>,
    flow: Flow,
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
    surface: Option<Surface>,
    on_screen: Option<Point<i32, Logical>>,
    title_bar: Option<(TitleBar, Arc<Image>)>,
    /// Waits until the client is ready, since that time.
    waiting: Option<(Frame, Instant)>,
    encoder: Option<Encoder>,
    lossy: Lossy,
    /// The number of its first frame, until the client has shown it.
    first: Option<u32>,
    was_sent: bool,
}

impl Presenter {
    fn new(to_main: Sender<FromPresenter>, backend: Option<Backend>, gpu: Option<Gpu>) -> Self {
        Self {
            to_main,
            link: None,
            flow: Flow::default(),
            windows: HashMap::new(),
            painter: Painter::default(),
            backend,
            gpu,
            started: Instant::now(),
        }
    }

    fn run(mut self, receiver: &Receiver<ToPresenter>) {
        loop {
            let message = match self.work() {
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
                    self.flow = Flow::default();
                    if let Some(link) = &self.link {
                        link.begin_pictures(MAX_IN_FLIGHT);
                    }
                    let waiting: Vec<_> = self.windows.drain().collect();
                    for (id, window) in waiting {
                        if window.waiting.is_some() {
                            self.done(id, Duration::ZERO);
                        }
                    }
                }
                ToPresenter::Frame(frame) => {
                    let id = frame.window;
                    let window = self.windows.entry(id).or_default();
                    window.waiting = Some((frame, Instant::now()));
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
                        link.delete_surface(surface);
                    }
                }
                ToPresenter::Shown(shown) if shown.is_last => self.flow.no_answers(),
                ToPresenter::Shown(shown) => {
                    match shown.times {
                        None => self.flow.shown(shown.frame, shown.at),
                        Some((waited, took)) => {
                            self.flow.told(shown.frame, shown.at, waited, took);
                        }
                    }
                    for (id, window) in &mut self.windows {
                        if window
                            .first
                            .take_if(|first| *first <= shown.frame)
                            .is_some()
                        {
                            let _ = self.to_main.send(FromPresenter::Seen(*id));
                        }
                    }
                }
            }
        }
    }

    /// Sends what there is to send. Returns when to go on.
    fn work(&mut self) -> Option<Instant> {
        loop {
            let now = Instant::now();
            let waiting = self.windows.iter().filter_map(|(id, window)| {
                let (_, since) = window.waiting.as_ref()?;
                Some((*since, *id))
            });
            let waiting = waiting.min().map(|(_, id)| id);
            let start = match waiting {
                Some(_) => now,
                None => {
                    let rough = self.windows.values().filter_map(|it| it.lossy.next());
                    rough.min()?
                }
            };
            if let Some(link) = &self.link {
                if link.is_full(MAX_IN_FLIGHT) {
                    // `Shown` comes when there is room.
                    return None;
                }
                let start = self.flow.next().map_or(start, |ready| ready.max(start));
                if start > now {
                    return Some(start);
                }
            }
            match waiting {
                Some(id) => self.present(id),
                None => self.refine(),
            }
        }
    }

    /// Sends some of what the client has only roughly and has not changed for a
    /// while.
    fn refine(&mut self) {
        let now = Instant::now();
        let time = timestamp(self.started);
        for (id, window) in &mut self.windows {
            let calm = window.lossy.take_calm(now, EXACT_TILES);
            if let (Some(link), Some(surface), false) =
                (&self.link, window.surface, calm.is_empty())
            {
                let sent = window.send_exactly(*id, link, self.gpu.as_mut(), surface, &calm, time);
                if let Some((frame, work)) = sent {
                    self.flow.sent(frame, work, now, Instant::now());
                }
                break;
            }
        }
    }

    fn done(&self, window: u32, held: Duration) {
        let done = Done { window, held };
        let _ = self.to_main.send(FromPresenter::Done(done));
    }

    fn present(&mut self, id: u32) {
        let Some(window) = self.windows.get_mut(&id) else {
            return;
        };
        let Some((mut frame, since)) = window.waiting.take() else {
            return;
        };
        let now = Instant::now();
        let held = now - since;
        let Some(link) = &self.link else {
            return self.done(id, Duration::ZERO);
        };
        let whole = Rectangle::from_size(frame.size);
        if window.surface.is_none()
            || window.canvas.size() != frame.size
            || window.on_screen != frame.on_screen
        {
            let old = window.surface.take();
            window.surface = link.surface(id, frame.size, frame.on_screen, old);
            window.on_screen = frame.on_screen;
            window.canvas.resize(frame.size);
            window.lossy.resize(frame.size);
            window.encoder = None;
            window.on_gpu = None;
            frame.damage = vec![whole];
        }
        let Some(surface) = window.surface else {
            debug!(id, "the client takes no graphics now");
            return self.done(id, held);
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
        let opaque: Vec<_> = frame
            .layers
            .iter()
            .flat_map(|it| it.opaque.clone())
            .collect();
        let mut in_use = None;
        if frame.layers.iter().any(Layer::is_on_gpu)
            && let Some(gpu) = &mut self.gpu
        {
            match window.draw_on_gpu(gpu, &frame.layers, &mut damage) {
                Ok(done) => in_use = Some((done, frame.layers)),
                Err(error) => {
                    warn!(%error, "could not show a window");
                    // It may still read some of the layers.
                    gpu.finish();
                    return self.done(id, held);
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
        let mut exact = damage;
        if let Some(backend) = &self.backend
            && window.lossy.is_video(&exact, now)
            && video::fits(frame.size)
            && link.takes_video()
        {
            match window.encode(backend, self.gpu.as_mut(), &exact, &opaque) {
                Ok(video) => {
                    let to = (id, surface);
                    let sent = link.video(to, frame.size, &video.areas, &video.encoded, time);
                    if let Some(sent) = sent {
                        window.sent(sent);
                        let work = Work::Video(frame.size.w * frame.size.h);
                        self.flow.sent(sent, work, now, Instant::now());
                        for area in video.areas {
                            window.lossy.sent_roughly(area, now);
                        }
                        exact = video.rest;
                    } else {
                        // The client misses a picture that others build on.
                        window.encoder = None;
                    }
                }
                Err(error) => {
                    warn!(%error, "no more video, because it could not be encoded");
                    window.encoder = None;
                    self.backend = None;
                }
            }
        }
        let started = Instant::now();
        let sent = window.send_exactly(id, link, self.gpu.as_mut(), surface, &exact, time);
        if let Some((frame, work)) = sent {
            window.sent(frame);
            self.flow.sent(frame, work, started, Instant::now());
        }
        if let Some((done, layers)) = in_use {
            // It has only read them for a moment, most likely long ago.
            let done = done.wait();
            if let Some(gpu) = &mut self.gpu {
                if done.is_err() {
                    gpu.finish();
                }
                drop(layers);
                gpu.tidy();
            }
        }
        self.done(id, held);
    }
}

impl Window {
    fn sent(&mut self, frame: u32) {
        if !self.was_sent {
            self.first = Some(frame);
            self.was_sent = true;
        }
    }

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
        opaque: &Areas,
    ) -> anyhow::Result<Video> {
        let size = self.canvas.size();
        let tiles: Vec<_> = damage.iter().flat_map(|area| lossy::tiles(*area)).collect();
        let mut on_gpu = gpu.zip(self.on_gpu.as_mut());
        let known: Vec<_> = tiles
            .iter()
            .map(|tile| opaque.iter().any(|area| area.contains_rect(*tile)))
            .collect();
        let opaque = if known.iter().all(|known| *known) {
            known
        } else if let Some((gpu, contents)) = &mut on_gpu {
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

    /// Without any loss. Returns the frame, if there is one.
    fn send_exactly(
        &mut self,
        id: u32,
        link: &Link,
        gpu: Option<&mut Gpu>,
        surface: Surface,
        areas: &Areas,
        time: u32,
    ) -> Option<(u32, Work)> {
        let whole = Rectangle::from_size(self.canvas.size());
        let areas: Vec<_> = areas
            .iter()
            .filter_map(|area| area.intersection(whole))
            .collect();
        if areas.is_empty() {
            return None;
        }
        let work = Work::Exact(areas.iter().map(|area| area.size.w * area.size.h).sum());
        if let Some((gpu, contents)) = gpu.zip(self.on_gpu.as_mut())
            && let Err(error) = gpu.read(contents, &areas, &mut self.canvas)
        {
            warn!(%error, "could not read a window from the GPU");
            return None;
        }
        let frame = link.exact((id, surface), &self.canvas, areas, time)?;
        Some((frame, work))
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
            opaque: vec![area],
        }
    }
}

fn timestamp(started: Instant) -> u32 {
    u32::try_from(started.elapsed().as_millis() % 86_400_000).expect("a day has fewer milliseconds")
}
