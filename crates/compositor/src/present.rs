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

use anyhow::bail;
use rayon::iter::{IntoParallelRefIterator, ParallelIterator};
use roamer_protocol::{
    stream,
    video::{Changes, Codec, Settings},
};
use smithay::{
    backend::{
        allocator::{Format, dmabuf::Dmabuf},
        renderer::sync::SyncPoint,
    },
    reexports::calloop::channel::Sender,
    utils::{Logical, Point, Rectangle, Size},
    wayland::dmabuf::ImportNotifier,
};
use tracing::{debug, trace, warn};

use crate::{
    flow::{Flow, Work},
    gpu::{self, Gpu},
    link::{Link, Surface},
    lossy::{self, Lossy},
    pixels::{Canvas, Image, Layer, Pixels},
    rdp::Shown,
    state::State,
    stream::Out,
    title::{self, Painter, TitleBar},
    video::{self, Choice, Encoder, Encoding, Shows},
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
    /// The client cannot go on with the videos of this window. See
    /// [`stream::ToHost::Renew`].
    Renew(u32, Option<Codec>),
    /// An app wants to use this buffer.
    Import(Dmabuf, ImportNotifier),
    Shown(Shown),
}

pub enum FromPresenter {
    /// It draws and encodes the frame of this window now. The time is how long the frame
    /// has waited until the client was ready for it.
    Begun(u32, Duration),
    /// That frame is on its way and its buffers are free, so it takes another one.
    Done(u32),
    /// The client has shown the first frame of this window.
    Seen(u32),
}

/// The new contents of a window. Its answer is [`FromPresenter::Done`].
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
    /// How many of them there are in a second. A bitrate counts for so many.
    pub rate: u32,
}

pub struct Started {
    pub presenter: mpsc::Sender<ToPresenter>,
    /// The formats of the buffers that apps can share with the GPU.
    pub formats: Vec<Format>,
    pub can_encode: bool,
}

/// `gpu` draws the windows of apps that use it too, and encodes video, if it can.
/// `encoder` is the one that the owner has chosen for that, and `settings` say how.
pub fn start(
    to_main: Sender<FromPresenter>,
    gpu: Option<PathBuf>,
    encoder: Option<Choice>,
    settings: Settings,
) -> anyhow::Result<Started> {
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
            let encoding = Encoding::find(gpu.as_deref(), encoder, &settings);
            // Its context belongs to this thread.
            let gpu = gpu.and_then(|path| {
                let gpu = Gpu::open(&path);
                gpu.inspect_err(|error| warn!(%error, "apps cannot use the GPU"))
                    .ok()
            });
            let formats = gpu.as_ref().map(Gpu::formats).unwrap_or_default();
            let _ = found.send((formats, encoding.is_some()));
            Presenter::new(to_main, encoding, gpu).run(&receiver);
        })?;
    let (formats, can_encode) = formats.recv()?;
    Ok(Started {
        presenter: sender,
        formats,
        can_encode,
    })
}

type Video = stream::Video<Vec<u8>>;

/// The new part of a window as video.
struct ForRdp {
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
    encoding: Option<Encoding>,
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
    /// For each video of the window: which part it shows, and the size of its pictures.
    parts: Vec<(Rectangle<i32, Logical>, Size<i32, Logical>)>,
    /// For each of the parts, once there is video.
    colors: Vec<Encoder>,
    /// For each of the parts, once something shines through. RDP has no such videos.
    opacity: Vec<Encoder>,
    lossy: Lossy,
    /// See [`Frame::rate`].
    rate: u32,
    repeat: Option<Repeat>,
    /// Goes to Roamer's own viewer.
    changes: Changes<Rectangle<i32, Logical>>,
    /// The number of its first frame, until the client has shown it.
    first: Option<u32>,
    was_sent: bool,
}

/// Sends the same as video again. [`stream::Picture`] says why.
struct Repeat {
    damage: Areas,
    opaque: Areas,
    at: Instant,
    /// How often it was sent again.
    done: usize,
}

impl Presenter {
    fn new(to_main: Sender<FromPresenter>, encoding: Option<Encoding>, gpu: Option<Gpu>) -> Self {
        Self {
            to_main,
            link: None,
            flow: Flow::default(),
            windows: HashMap::new(),
            painter: Painter::default(),
            encoding,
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
                        let decoders = link.stream().map(Out::decoders);
                        if let Some((encoding, decoders)) = self.encoding.as_mut().zip(decoders) {
                            encoding.meet(decoders);
                        }
                    }
                    let waiting: Vec<_> = self.windows.drain().collect();
                    for (id, window) in waiting {
                        if window.waiting.is_some() {
                            self.done(id);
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
                ToPresenter::Renew(id, cannot) => {
                    if let Some((codec, encoding)) = cannot.zip(self.encoding.as_mut()) {
                        encoding.give_up(codec);
                    }
                    if let Some(window) = self.windows.get_mut(&id) {
                        window.renew();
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
                    let windows = self.windows.values();
                    let again = |it: &Window| {
                        let repeat = it.repeat.as_ref().map(|repeat| repeat.at);
                        repeat.into_iter().chain(it.lossy.next()).min()
                    };
                    windows.filter_map(again).min()?
                }
            };
            if let Some(link) = &self.link {
                if link.is_full(MAX_IN_FLIGHT) {
                    // `Shown` comes when there is room.
                    return None;
                }
                if let Some(end) = self.flow.is_behind(now) {
                    return Some(end);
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

    /// Sends again what the client may not have yet, or has only roughly.
    fn refine(&mut self) {
        let now = Instant::now();
        let time = timestamp(self.started);
        for (id, window) in &mut self.windows {
            let (Some(link), Some(surface)) = (&self.link, window.surface) else {
                continue;
            };
            let gpu = self.gpu.as_mut();
            let sent = if let Some(out) = link.stream() {
                let Some(it) = window.repeat.take_if(|repeat| repeat.at <= now) else {
                    continue;
                };
                let encoding = &mut self.encoding;
                let sent = window.send_video(*id, out, encoding, gpu, &it.damage, &it.opaque);
                let done = it.done + 1;
                let (needed, pause) = stream::repeats(window.held());
                window.repeat = (done < needed).then(|| Repeat {
                    at: now + pause,
                    done,
                    ..it
                });
                sent
            } else {
                let calm = window.lossy.take_calm(now, EXACT_TILES);
                if calm.is_empty() {
                    continue;
                }
                window.send_exactly(link, gpu, surface, &calm, time)
            };
            if let Some((frame, work)) = sent {
                self.flow.sent(frame, work, now, Instant::now());
            }
            break;
        }
    }

    fn done(&self, window: u32) {
        let _ = self.to_main.send(FromPresenter::Done(window));
    }

    fn present(&mut self, id: u32) {
        let Some(window) = self.windows.get_mut(&id) else {
            return;
        };
        let Some((mut frame, since)) = window.waiting.take() else {
            return;
        };
        let now = Instant::now();
        let Some(link) = &self.link else {
            return self.done(id);
        };
        let _ = self.to_main.send(FromPresenter::Begun(id, now - since));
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
            window.split(link.stream().is_some());
            window.on_gpu = None;
            window.changes = Changes::default();
            frame.damage = vec![whole];
        }
        if std::mem::replace(&mut window.rate, frame.rate) != frame.rate
            && window.colors.iter().any(Encoder::has_bitrate)
        {
            // Otherwise it would take too many bits, or too few.
            window.colors.clear();
            window.changes = Changes::default();
            frame.damage = vec![whole];
        }
        if window.surface.is_none() {
            debug!(id, "the client takes no graphics now");
            return self.done(id);
        }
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
        if let Some(out) = link.stream() {
            let (encoding, gpu) = (&mut self.encoding, self.gpu.as_mut());
            if let Some(sent) = window.send_video(id, out, encoding, gpu, &damage, &opaque) {
                window.sent(sent.0);
                self.flow.sent(sent.0, sent.1, now, Instant::now());
                // With several videos, another one may still owe something.
                let is_one = window.parts.len() == 1;
                window.repeat = Some(Repeat {
                    damage: if is_one { damage } else { vec![whole] },
                    opaque,
                    at: now + stream::repeats(window.held()).1,
                    done: 0,
                });
            }
        } else {
            self.present_over_rdp(id, damage, &opaque, now);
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
        self.done(id);
    }

    /// What moves goes as video, and the rest without loss.
    fn present_over_rdp(&mut self, id: u32, mut exact: Areas, opaque: &Areas, now: Instant) {
        let time = timestamp(self.started);
        let Some(window) = self.windows.get_mut(&id) else {
            return;
        };
        let (Some(link), Some(surface)) = (&self.link, window.surface) else {
            return;
        };
        let size = window.canvas.size();
        if let Some(encoding) = &mut self.encoding
            && window.lossy.is_video(&exact, now)
            && video::fits(size)
            && link.takes_video()
        {
            match window.encode(encoding, self.gpu.as_mut(), &exact, opaque) {
                Ok(video) => {
                    let sent = link.video(surface, &video.areas, &video.encoded, time);
                    if let Some(sent) = sent {
                        window.sent(sent);
                        let work = Work::Video(size.w * size.h);
                        self.flow.sent(sent, work, now, Instant::now());
                        for area in video.areas {
                            window.lossy.sent_roughly(area, now);
                        }
                        exact = video.rest;
                    } else {
                        // The client misses a picture that others build on.
                        window.colors.clear();
                    }
                }
                Err(error) => {
                    warn!(%error, "could not encode a window");
                    window.colors.clear();
                    if !encoding.simplify() {
                        warn!("so there is no more video");
                        self.encoding = None;
                    }
                }
            }
        }
        let started = Instant::now();
        let sent = window.send_exactly(link, self.gpu.as_mut(), surface, &exact, time);
        if let Some((frame, work)) = sent {
            window.sent(frame);
            self.flow.sent(frame, work, started, Instant::now());
        }
    }
}

impl Window {
    fn sent(&mut self, frame: u32) {
        if !self.was_sent {
            self.first = Some(frame);
            self.was_sent = true;
        }
    }

    /// Lets all videos begin again, and sends the window with them.
    fn renew(&mut self) {
        self.colors.clear();
        self.opacity.clear();
        self.changes = Changes::default();
        self.repeat = Some(Repeat {
            damage: vec![Rectangle::from_size(self.canvas.size())],
            opaque: Vec::new(),
            at: Instant::now(),
            done: 0,
        });
    }

    /// How many pictures the encoders have got and not given yet.
    fn held(&self) -> usize {
        let all = self.colors.iter().chain(&self.opacity);
        all.map(Encoder::held).max().unwrap_or(0)
    }

    /// Decides which videos show the window, now that it has another size.
    fn split(&mut self, is_stream: bool) {
        let size = self.canvas.size();
        if !is_stream {
            // Two rows or columns share their colors.
            let even = (size.w + size.w % 2, size.h + size.h % 2);
            self.parts = vec![(Rectangle::from_size(size), even.into())];
            self.colors.clear();
            return;
        }
        // Nothing larger gets a surface.
        let short = |length: i32| u16::try_from(length).unwrap_or(u16::MAX);
        let parts = stream::parts((short(size.w), short(size.h)));
        let both = |part: stream::Area| {
            let [x, y, width, height] = part.map(i32::from);
            let (video_width, video_height) = stream::video_size(part);
            let video = (video_width.into(), video_height.into());
            let part = Rectangle::new((x, y).into(), (width, height).into());
            (part, video.into())
        };
        self.parts = parts.into_iter().map(both).collect();
        for encoders in [&mut self.colors, &mut self.opacity] {
            let mut pairs = encoders.iter_mut().zip(&self.parts);
            let all_fit = pairs.all(|(encoder, (part, size))| encoder.takes(*part, *size));
            if !all_fit || encoders.len() != self.parts.len() {
                encoders.clear();
            }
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
                // The encoder can read it there only if there is one.
                let video = match self.parts[..] {
                    [(_, video)] => video,
                    _ => size,
                };
                self.on_gpu.insert(gpu.canvas(size, video)?)
            }
        };
        gpu.draw(canvas, layers, damage)
    }

    /// Which of the tiles are opaque.
    fn find_opaque(
        &mut self,
        gpu: Option<&mut Gpu>,
        tiles: &Areas,
        opaque: &Areas,
    ) -> anyhow::Result<Vec<bool>> {
        let known: Vec<_> = tiles
            .iter()
            .map(|tile| opaque.iter().any(|area| area.contains_rect(*tile)))
            .collect();
        if known.iter().all(|known| *known) {
            return Ok(known);
        }
        if let Some((gpu, contents)) = gpu.zip(self.on_gpu.as_mut()) {
            let opaque = gpu.opaque_tiles(contents)?;
            let columns = lossy::grid(self.canvas.size()).0;
            let is_opaque = |area: &Rectangle<i32, Logical>| {
                let tile = area.loc.y / lossy::TILE * columns + area.loc.x / lossy::TILE;
                usize::try_from(tile).is_ok_and(|tile| opaque.get(tile) == Some(&true))
            };
            return Ok(tiles.iter().map(is_opaque).collect());
        }
        let canvas = &self.canvas;
        let is_opaque = |area: &Rectangle<i32, Logical>| canvas.is_opaque(*area);
        Ok(tiles.par_iter().map(is_opaque).collect())
    }

    /// The colors of the window, for each of its parts. Returns also whether the canvas
    /// has them.
    fn encode_colors(
        &mut self,
        gpu: Option<&mut Gpu>,
        damage: &Areas,
    ) -> anyhow::Result<(Vec<Video>, bool)> {
        if let Some((gpu, contents)) = gpu.zip(self.on_gpu.as_mut()) {
            if let [encoder] = &mut self.colors[..] {
                // Otherwise anything could be beyond the window.
                let all = vec![Rectangle::from_size(self.parts[0].1)];
                let is_new = !encoder.is_shared();
                if let Ok(planes) = encoder.shared() {
                    gpu.convert(contents, planes, if is_new { &all } else { damage })?;
                    return Ok((vec![encoder.encode_shared()?], false));
                }
                if contents.has_planes() {
                    let damage = if encoder.is_new() { &all } else { damage };
                    let video = encoder.encode_with(|luma, colors, strides| {
                        gpu.read_planes(contents, damage, (luma, colors, strides))
                    })?;
                    return Ok((vec![video], false));
                }
            }
            gpu.read(contents, damage, &mut self.canvas)?;
        }
        let videos = encode_parts(&mut self.colors, &self.canvas, damage)?;
        Ok((videos, true))
    }

    /// Sends the damage to Roamer's own viewer. Returns the frame, if there is one.
    fn send_video(
        &mut self,
        id: u32,
        out: &Out,
        encoding: &mut Option<Encoding>,
        gpu: Option<&mut Gpu>,
        damage: &Areas,
        opaque: &Areas,
    ) -> Option<(u32, Work)> {
        if damage.is_empty() {
            return None;
        }
        let held = self.held();
        let mut damage = &self.changes.with(damage, held);
        let whole = vec![Rectangle::from_size(self.canvas.size())];
        if held > 0 && self.parts.len() > 1 {
            // Each part holds others.
            damage = &whole;
        }
        let started = Instant::now();
        let videos = self.videos(encoding, gpu, damage, opaque);
        let took = started.elapsed();
        let videos = videos.inspect_err(|error| {
            warn!(%error, "could not encode a window");
            // The next frame begins from nothing.
            self.surface = None;
        });
        let size = self.canvas.size();
        let videos = videos.ok()?;
        let frame = out.picture(id, size, damage, &videos);
        let bytes: usize = videos.iter().map(|it| it.data.len()).sum();
        let codec = videos.first().map(|it| it.codec);
        trace!(
            id,
            frame,
            ?codec,
            bytes,
            encoding = took.as_micros(),
            "sent"
        );
        Some((frame, Work::Video(size.w * size.h)))
    }

    /// Makes all videos of a window for Roamer's own viewer.
    fn videos(
        &mut self,
        encoding: &mut Option<Encoding>,
        mut gpu: Option<&mut Gpu>,
        damage: &Areas,
        opaque: &Areas,
    ) -> anyhow::Result<Vec<Video>> {
        let encoding = encoding.get_or_insert_with(Encoding::on_cpu);
        let whole = vec![Rectangle::from_size(self.canvas.size())];
        let mut damage = damage;
        loop {
            let encoded = self.try_videos(encoding, gpu.as_deref_mut(), damage, opaque);
            let Err(error) = encoded else {
                return encoded;
            };
            self.colors.clear();
            self.opacity.clear();
            // The next encoder knows nothing yet.
            damage = &whole;
            warn!(%error, "could not encode a window");
            if !encoding.simplify() {
                return Err(error);
            }
        }
    }

    fn try_videos(
        &mut self,
        encoding: &Encoding,
        mut gpu: Option<&mut Gpu>,
        damage: &Areas,
        opaque: &Areas,
    ) -> anyhow::Result<Vec<Video>> {
        let tiles: Vec<_> = damage.iter().flat_map(|area| lossy::tiles(*area)).collect();
        let is_opaque = self.find_opaque(gpu.as_deref_mut(), &tiles, opaque)?;
        let make = |shows| {
            let parts = self.parts.iter();
            let encoders = parts
                .map(|(part, size)| Encoder::suitable(encoding, self.rate, *part, *size, shows));
            encoders.collect::<anyhow::Result<Vec<_>>>()
        };
        if self.colors.is_empty() {
            self.colors = make(Shows::Colors)?;
        }
        let shines_through = is_opaque.contains(&false);
        if shines_through && self.opacity.is_empty() {
            self.opacity = make(Shows::Opacity)?;
        }
        let (mut videos, is_here) = self.encode_colors(gpu.as_deref_mut(), damage)?;
        if shines_through {
            if let Some((gpu, contents)) = gpu.zip(self.on_gpu.as_mut())
                && !is_here
            {
                gpu.read(contents, damage, &mut self.canvas)?;
            }
            let opacity = encode_parts(&mut self.opacity, &self.canvas, damage)?;
            videos.extend(opacity);
        }
        Ok(videos)
    }

    /// Makes video of the damage for RDP, but not where a window is translucent.
    fn encode(
        &mut self,
        encoding: &Encoding,
        mut gpu: Option<&mut Gpu>,
        damage: &Areas,
        opaque: &Areas,
    ) -> anyhow::Result<ForRdp> {
        let tiles: Vec<_> = damage.iter().flat_map(|area| lossy::tiles(*area)).collect();
        let opaque = self.find_opaque(gpu.as_deref_mut(), &tiles, opaque)?;
        let pick = |wanted| {
            let tiles = tiles.iter().zip(&opaque);
            let tiles = tiles.filter(|(_, opaque)| **opaque == wanted);
            lossy::join(tiles.map(|(area, _)| *area))
        };
        let (areas, rest) = (pick(true), pick(false));
        let whole = vec![Rectangle::from_size(self.canvas.size())];
        let new = if self.colors.is_empty() {
            let (part, size) = self.parts[0];
            let settings = encoding.settings.without_delay();
            let encoder = Encoder::new(
                (&encoding.backend, Codec::H264),
                &settings,
                self.rate,
                part,
                size,
                Shows::Colors,
            )?;
            self.colors = vec![encoder];
            &whole
        } else {
            &areas
        };
        let (videos, _) = self.encode_colors(gpu, new)?;
        let encoded = videos.into_iter().map(|it| it.data).collect::<Vec<_>>();
        let encoded = encoded.concat();
        if encoded.is_empty() {
            // The own options of the owner can do that.
            bail!("the encoder holds pictures back, which FreeRDP cannot take");
        }
        Ok(ForRdp {
            encoded,
            areas,
            rest,
        })
    }

    /// Without any loss. Returns the frame, if there is one.
    fn send_exactly(
        &mut self,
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
        let frame = link.exact(surface, &self.canvas, areas, time)?;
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

/// A part without damage gets nothing.
fn encode_parts(
    encoders: &mut [Encoder],
    canvas: &Canvas,
    damage: &Areas,
) -> anyhow::Result<Vec<Video>> {
    let encode = |encoder: &mut Encoder| {
        let part = encoder.part();
        if damage.iter().any(|area| area.overlaps(part)) {
            encoder.encode(canvas, damage)
        } else {
            Ok(encoder.nothing())
        }
    };
    encoders.iter_mut().map(encode).collect()
}

fn timestamp(started: Instant) -> u32 {
    u32::try_from(started.elapsed().as_millis() % 86_400_000).expect("a day has fewer milliseconds")
}
