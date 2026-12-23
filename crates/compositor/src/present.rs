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
    reexports::calloop::channel::Sender,
    utils::{Logical, Rectangle, Size},
};
use tracing::{debug, warn};

use crate::{
    lossy::{self, Lossy},
    pixels::{Canvas, Image, Layer, Pixels},
    planar,
    rdp::Link,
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

/// `gpu` encodes video, if it can.
pub fn start(
    to_main: Sender<Done>,
    gpu: Option<PathBuf>,
) -> anyhow::Result<mpsc::Sender<ToPresenter>> {
    // More of them wait for memory rather than do more, and the apps need cores too.
    let cores = thread::available_parallelism()?.get();
    rayon::ThreadPoolBuilder::new()
        .num_threads(cores.div_ceil(2).min(MAX_THREADS))
        .thread_name(|number| format!("pixels-{number}"))
        .build_global()?;
    let (sender, receiver) = mpsc::channel();
    thread::Builder::new()
        .name("present".to_owned())
        .spawn(move || {
            let backend = Backend::find(gpu.as_deref());
            Presenter::new(to_main, backend).run(&receiver);
        })?;
    Ok(sender)
}

type Areas = Vec<Rectangle<i32, Logical>>;

struct Presenter {
    to_main: Sender<Done>,
    link: Option<Link>,
    windows: HashMap<u32, Window>,
    painter: Painter,
    /// Nothing if this machine cannot encode video.
    backend: Option<Backend>,
    started: Instant,
}

#[derive(Default)]
struct Window {
    canvas: Canvas,
    /// The client's surface, which has the size of the canvas.
    surface: Option<u16>,
    title_bar: Option<(TitleBar, Arc<Image>)>,
    /// Waits until the client has shown earlier frames.
    waiting: Option<Frame>,
    encoder: Option<Encoder>,
    lossy: Lossy,
}

impl Presenter {
    fn new(to_main: Sender<Done>, backend: Option<Backend>) -> Self {
        Self {
            to_main,
            link: None,
            windows: HashMap::new(),
            painter: Painter::default(),
            backend,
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
                window.send_exactly(link, surface, &calm, time);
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
            frame.damage = vec![whole];
        }
        let Some(surface) = window.surface else {
            debug!(id, "the client takes no graphics now");
            return self.done(id);
        };
        let damage: Vec<_> = frame
            .damage
            .iter()
            .filter_map(|area| area.intersection(whole))
            .collect();
        if let Some(title_bar) = frame.title_bar.take() {
            let layer = window.title_layer(title_bar, &mut self.painter);
            frame.layers.push(layer);
        }
        for area in &damage {
            window.canvas.draw(&frame.layers, *area);
        }
        let frame_size = frame.size;
        drop(frame);
        let time = timestamp(self.started);
        let now = Instant::now();
        let mut exact = damage;
        if let Some(backend) = &self.backend
            && window.lossy.is_video(&exact, now)
            && video::fits(frame_size)
            && link.graphics(|server| server.supports_avc420())
        {
            let (video, rest) = window.split(&exact);
            match window.encode(backend, &video) {
                Ok(encoded) => {
                    let regions: Vec<_> = video.iter().map(|area| region(*area)).collect();
                    let sent = link.graphics(|server| {
                        server.try_send_avc420_frame(surface, &encoded, &regions, time)
                    });
                    match sent {
                        Ok(_) => {
                            for area in video {
                                window.lossy.sent_roughly(area, now);
                            }
                            exact = rest;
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
        window.send_exactly(link, surface, &exact, time);
        self.done(id);
    }
}

impl Window {
    /// Video has no opacity. The second areas are those that need it.
    fn split(&self, damage: &[Rectangle<i32, Logical>]) -> (Areas, Areas) {
        let tiles: Vec<_> = damage.iter().flat_map(|area| lossy::tiles(*area)).collect();
        let canvas = &self.canvas;
        let opaque: Vec<_> = tiles
            .par_iter()
            .map(|area| canvas.is_opaque(*area))
            .collect();
        let pick = |wanted| {
            let tiles = tiles.iter().zip(&opaque);
            let tiles = tiles.filter(|(_, opaque)| **opaque == wanted);
            lossy::join(tiles.map(|(area, _)| *area))
        };
        (pick(true), pick(false))
    }

    fn encode(&mut self, backend: &Backend, damage: &Areas) -> anyhow::Result<Vec<u8>> {
        if let Some(encoder) = &mut self.encoder {
            return encoder.encode(&self.canvas, damage);
        }
        let size = self.canvas.size();
        let encoder = self.encoder.insert(Encoder::new(backend, size)?);
        encoder.encode(&self.canvas, &[Rectangle::from_size(size)])
    }

    /// Without any loss.
    fn send_exactly(&self, link: &Link, surface: u16, areas: &Areas, time: u32) {
        let canvas = &self.canvas;
        let whole = Rectangle::from_size(canvas.size());
        let tiles: Vec<_> = areas
            .iter()
            .filter_map(|area| area.intersection(whole))
            .flat_map(planar::tiles)
            .collect();
        if tiles.is_empty() {
            return;
        }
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
