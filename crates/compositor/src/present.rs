//! Turns the contents of windows into graphics for the client.
//!
//! This is the only thread that touches pixels, so that the thread that
//! handles input never waits for them.

use std::{
    collections::HashMap,
    sync::{
        Arc,
        mpsc::{self, Receiver},
    },
    thread,
    time::Instant,
};

use ironrdp_egfx::{pdu::PixelFormat, server::PlanarRegion};
use ironrdp_pdu::geometry::ExclusiveRectangle;
use rayon::iter::{IntoParallelIterator, ParallelIterator};
use smithay::{
    reexports::calloop::channel::Sender,
    utils::{Logical, Rectangle, Size},
};
use tracing::{debug, warn};

use crate::{
    pixels::{Canvas, Image, Layer, Pixels},
    planar,
    rdp::Link,
    title::{self, Painter, TitleBar},
};

const MAX_THREADS: usize = 8;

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

pub fn start(to_main: Sender<Done>) -> anyhow::Result<mpsc::Sender<ToPresenter>> {
    // More of them wait for memory rather than do more, and the apps need cores too.
    let cores = thread::available_parallelism()?.get();
    rayon::ThreadPoolBuilder::new()
        .num_threads(cores.div_ceil(2).min(MAX_THREADS))
        .thread_name(|number| format!("pixels-{number}"))
        .build_global()?;
    let (sender, receiver) = mpsc::channel();
    thread::Builder::new()
        .name("present".to_owned())
        .spawn(move || Presenter::new(to_main).run(&receiver))?;
    Ok(sender)
}

struct Presenter {
    to_main: Sender<Done>,
    link: Option<Link>,
    windows: HashMap<u32, Window>,
    painter: Painter,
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
}

impl Presenter {
    fn new(to_main: Sender<Done>) -> Self {
        Self {
            to_main,
            link: None,
            windows: HashMap::new(),
            painter: Painter::default(),
            started: Instant::now(),
        }
    }

    fn run(mut self, receiver: &Receiver<ToPresenter>) {
        while let Ok(message) = receiver.recv() {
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
        drop(frame);
        let tiles: Vec<_> = damage
            .iter()
            .flat_map(|area| planar::tiles(*area))
            .collect();
        let canvas = &window.canvas;
        let regions: Vec<_> = tiles
            .into_par_iter()
            .map(|area| PlanarRegion {
                destination: rectangle(area),
                bitmap_data: planar::encode(canvas, area),
                alpha: None,
            })
            .collect();
        if !regions.is_empty() {
            let time = u32::try_from(self.started.elapsed().as_millis() % 86_400_000)
                .expect("a day has fewer milliseconds");
            let sent =
                link.graphics(|server| server.try_send_planar_update(surface, None, regions, time));
            if let Err(error) = sent {
                warn!(?error, "could not send a frame");
            }
        }
        self.done(id);
    }
}

impl Window {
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
