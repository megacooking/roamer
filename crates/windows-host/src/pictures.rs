//! Finds what has changed in a window, and encodes it for the client.

use std::{borrow::Cow, sync::OnceLock, time::Instant};

use rayon::prelude::*;
use roamer_protocol::{
    stream::{self, Area, Decodes, SMALLEST_FOR_GPU, Video},
    video::{Changes, Codec, Settings},
};
use roamer_windows_desktop::video::Encoder;
use tracing::{info, warn};
use yuv::{
    BufferStoreMut, YuvBiPlanarImageMut, YuvConversionMode, YuvRange, YuvStandardMatrix,
    bgra_to_yuv_nv12,
};

pub const BYTES: usize = 4;
/// The width and height of the parts that are compared.
const TILE: usize = 64;
/// BGRA, row by row.
#[derive(Clone, PartialEq, Eq)]
pub struct Frame {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
}

impl Frame {
    fn stride(&self) -> usize {
        self.width * BYTES
    }

    fn columns(&self) -> usize {
        self.width.div_ceil(TILE)
    }

    /// For each tile, whether it differs. Both have the same size.
    fn differs(&self, other: &Self) -> Vec<bool> {
        let bands = self.pixels.par_chunks(self.stride() * TILE);
        let bands = bands.zip(other.pixels.par_chunks(self.stride() * TILE));
        let differs = bands.flat_map_iter(|(new, old)| {
            let mut tiles = vec![false; self.columns()];
            let rows = new.chunks_exact(self.stride());
            for (new, old) in rows.zip(old.chunks_exact(self.stride())) {
                if new == old {
                    continue;
                }
                let new = new.chunks(TILE * BYTES);
                for (tile, (new, old)) in new.zip(old.chunks(TILE * BYTES)).enumerate() {
                    tiles[tile] |= new != old;
                }
            }
            tiles
        });
        differs.collect()
    }

    /// Puts tiles beside each other into one area.
    fn areas(&self, tiles: &[bool]) -> Vec<Area> {
        let mut areas: Vec<Area> = Vec::new();
        for (row, tiles) in tiles.chunks(self.columns()).enumerate() {
            let y = row * TILE;
            let height = TILE.min(self.height - y);
            let mut column = 0;
            for run in tiles.chunk_by(|a, b| a == b) {
                let (x, end) = (column * TILE, (column + run.len()) * TILE);
                column += run.len();
                if !run[0] {
                    continue;
                }
                let area = [x, y, end.min(self.width) - x, height];
                let area = area.map(|length| length as u16);
                // The same place in the row above makes one larger area with it.
                let above = areas.iter_mut().rev().find(|above| {
                    let is_same = (above[0], above[2]) == (area[0], area[2]);
                    is_same && above[1] + above[3] == area[1]
                });
                match above {
                    Some(above) => above[3] += area[3],
                    None => areas.push(area),
                }
            }
        }
        areas
    }

    /// A part of it in the size of its video: the brightness, and then the colors.
    fn for_encoder(&self, part: Area) -> Option<Vec<u8>> {
        let (width, height) = stream::video_size(part);
        let (width, height) = (usize::from(width), usize::from(height));
        let mut picture = vec![0; width * height * 3 / 2];
        let (brightness, colors) = picture.split_at_mut(width * height);
        // Beyond the part it stays black.
        colors.fill(128);
        let [x, y, part_width, part_height] = part;
        let start = usize::from(x) * BYTES;
        let rows = self.pixels.chunks_exact(self.stride());
        let rows = rows.skip(y.into()).take(part_height.into());
        // The converter leaves out a last row that does not begin at the left. If the height
        // is odd, it takes the last row from the end of all three, and panics if they have
        // more rows than the picture.
        let count = usize::from(part_height);
        let is_whole = usize::from(part_width) == self.width;
        let pixels = if is_whole {
            Cow::Borrowed(&self.pixels[usize::from(y) * self.stride()..][..count * self.stride()])
        } else {
            let of_part = |row: &[u8]| row[start..][..usize::from(part_width) * BYTES].to_vec();
            Cow::Owned(rows.flat_map(of_part).collect())
        };
        let mut image = YuvBiPlanarImageMut {
            y_plane: BufferStoreMut::Borrowed(&mut brightness[..count * width]),
            y_stride: width as u32,
            uv_plane: BufferStoreMut::Borrowed(&mut colors[..count.div_ceil(2) * width]),
            uv_stride: width as u32,
            width: part_width.into(),
            height: part_height.into(),
        };
        bgra_to_yuv_nv12(
            &mut image,
            &pixels,
            u32::from(part_width) * BYTES as u32,
            YuvRange::Full,
            YuvStandardMatrix::Bt709,
            YuvConversionMode::Balanced,
        )
        .ok()?;
        Some(picture)
    }
}

/// Whether apps can be shown at all, because everything that is sent is video.
pub fn can_encode() -> bool {
    static CAN_ENCODE: OnceLock<bool> = OnceLock::new();
    *CAN_ENCODE.get_or_init(|| {
        let (width, height) = stream::video_size([0; 4]);
        let size = (width.into(), height.into());
        let can = Encoder::new(Codec::H264, size, 60, &Settings::default()).is_some();
        if !can {
            warn!("this Windows cannot encode video, so apps are shown only over RDP");
        }
        can
    })
}

/// What a client gets. Nobody has measured the newer codecs on Windows, so somebody has to
/// choose them.
pub fn codec_for(settings: &Settings, decoders: &[Decodes]) -> Codec {
    let codec = settings.codec.codec().unwrap_or(Codec::H264);
    if codec == Codec::H264 || decoders.iter().any(|it| it.codec == codec) {
        return codec;
    }
    warn!("the client cannot decode {codec}, so it gets H.264");
    Codec::H264
}

/// What goes to the client.
pub struct Update {
    pub size: (u16, u16),
    pub areas: Vec<Area>,
    pub videos: Vec<Video<Vec<u8>>>,
}

/// What the client has of one window.
pub struct Sent {
    settings: Settings,
    /// Large parts get it, and small ones H.264. It becomes H.264 if it does not work.
    codec: Codec,
    /// The most pictures in a second. A bitrate counts for so many.
    rate: u32,
    last: Option<Frame>,
    repeat: Option<Repeat>,
    /// For each part of the window, with the size of its video.
    encoders: Vec<((u16, u16), Encoder)>,
    /// For each of them, whether its first picture has come out.
    have_begun: Vec<bool>,
    changes: Changes<Area>,
}

/// Sends the same again. [`stream::Picture`] says why.
struct Repeat {
    areas: Vec<Area>,
    at: Instant,
    /// How often it was sent again.
    done: usize,
}

impl Sent {
    pub fn new(settings: Settings, codec: Codec, rate: u32) -> Self {
        Self {
            settings,
            codec,
            rate,
            last: None,
            repeat: None,
            encoders: Vec::new(),
            have_begun: Vec::new(),
            changes: Changes::default(),
        }
    }

    pub fn set_rate(&mut self, rate: u32) {
        if std::mem::replace(&mut self.rate, rate) != rate && self.settings.bitrates().is_some() {
            // Otherwise it would take too many bits, or too few.
            self.encoders.clear();
            self.last = None;
        }
    }

    /// How many pictures the encoders have got and not given yet.
    fn held(&self) -> usize {
        let held = self.encoders.iter().map(|(_, encoder)| encoder.held());
        held.max().unwrap_or(0)
    }

    /// Returns nothing if there is nothing to send.
    pub fn next(&mut self, new: Frame, now: Instant) -> Option<Update> {
        let old = self.last.take();
        let old = old.filter(|old| (old.width, old.height) == (new.width, new.height));
        if old.is_none() {
            self.changes = Changes::default();
        }
        let changed = match &old {
            Some(old) => new.differs(old),
            None => vec![true; new.columns() * new.height.div_ceil(TILE)],
        };
        let size = (new.width as u16, new.height as u16);
        let (areas, done) = if changed.contains(&true) {
            (new.areas(&changed), 0)
        } else {
            let Some(repeat) = self.repeat.take_if(|repeat| repeat.at <= now) else {
                self.last = Some(new);
                return None;
            };
            (repeat.areas, repeat.done + 1)
        };
        let held = self.held();
        let whole = || vec![[0, 0, size.0, size.1]];
        let is_one = self.encoders.len() == 1;
        let mut all = self.changes.with(&areas, held);
        if held > 0 && !is_one {
            // Each part holds others.
            all = whole();
        }
        let mut videos = self.encode(&new, &all);
        if videos.is_none() && self.codec != Codec::H264 {
            warn!("could not encode {}, so it is H.264 now", self.codec);
            self.codec = Codec::H264;
            self.encoders.clear();
            all = whole();
            videos = self.encode(&new, &all);
        }
        let Some(videos) = videos else {
            // The next picture then begins from nothing.
            warn!("could not encode a window");
            self.encoders.clear();
            return None;
        };
        self.last = Some(new);
        // With several videos, another one may still owe something.
        let is_one = self.encoders.len() == 1;
        let (needed, pause) = stream::repeats(self.held());
        self.repeat = (done < needed).then(|| Repeat {
            areas: if is_one { areas } else { whole() },
            at: now + pause,
            done,
        });
        Some(Update {
            size,
            areas: all,
            videos,
        })
    }

    /// A part without a change gets nothing.
    fn encode(&mut self, frame: &Frame, areas: &[Area]) -> Option<Vec<Video<Vec<u8>>>> {
        let parts = stream::parts((frame.width as u16, frame.height as u16));
        let sizes = || parts.iter().map(|part| stream::video_size(*part));
        if !self.encoders.iter().map(|(size, _)| *size).eq(sizes()) {
            let make = |size: (u16, u16)| {
                let (width, height) = (size.0.into(), size.1.into());
                let is_small = i32::from(size.0) * i32::from(size.1) < SMALLEST_FOR_GPU;
                let codec = if is_small { Codec::H264 } else { self.codec };
                let encoder = Encoder::new(codec, (width, height), self.rate, &self.settings)?;
                info!(%codec, width, height, "encodes a window");
                Some((size, encoder))
            };
            self.encoders = sizes().map(make).collect::<Option<_>>()?;
            self.have_begun = vec![false; parts.len()];
        }
        let encoders = self.encoders.iter_mut().zip(&mut self.have_begun);
        let encode =
            |(part, ((_, encoder), has_begun)): (&Area, (&mut (_, Encoder), &mut bool))| {
                let data = if areas.iter().any(|area| overlap(area, part)) {
                    encoder.encode(&frame.for_encoder(*part)?)?
                } else {
                    Vec::new()
                };
                let begins = !*has_begun && !data.is_empty();
                *has_begun |= begins;
                Some(Video {
                    codec: encoder.codec(),
                    begins,
                    data,
                })
            };
        parts.iter().zip(encoders).map(encode).collect()
    }
}

fn overlap(one: &Area, other: &Area) -> bool {
    let meet = |at: usize| {
        let (first, second) = (u32::from(one[at]), u32::from(other[at]));
        first < second + u32::from(other[at + 2]) && second < first + u32::from(one[at + 2])
    };
    meet(0) && meet(1)
}

#[cfg(test)]
mod tests {
    use roamer_protocol::video::CodecChoice;

    use super::*;

    fn frame(width: usize, height: usize) -> Frame {
        Frame {
            width,
            height,
            pixels: vec![200; width * height * BYTES],
        }
    }

    fn paint(frame: &mut Frame, x: usize, y: usize) {
        let at = y * frame.stride() + x * BYTES;
        frame.pixels[at] ^= 1;
    }

    #[test]
    fn only_what_has_changed_is_sent() {
        let mut window = frame(150, 300);
        assert!(window.areas(&[true; 15]) == [[0, 0, 150, 300]]);
        let old = window.clone();
        paint(&mut window, 149, 299);
        paint(&mut window, 0, 63);
        paint(&mut window, 10, 64);
        let areas = window.areas(&window.differs(&old));
        assert_eq!(areas, [[0, 0, 64, 128], [128, 256, 22, 44]]);
    }

    #[test]
    fn every_change_becomes_video() {
        if Encoder::new(Codec::H264, (192, 192), 60, &Settings::default()).is_none() {
            return eprintln!("there is no H.264 here");
        }
        let mut now = Instant::now();
        let mut sent = Sent::new(Settings::default(), Codec::H264, 60);
        let mut window = frame(150, 300);
        let first = sent.next(window.clone(), now).expect("a picture");
        assert_eq!((first.size, first.areas.len()), ((150, 300), 1));
        assert!(first.videos[0].begins);
        assert!(sent.next(window.clone(), now).is_none());
        for _ in 0..stream::REPEATS {
            now += stream::CALM;
            let again = sent.next(window.clone(), now).expect("the same again");
            assert_eq!(again.areas, first.areas);
        }
        now += stream::CALM;
        assert!(sent.next(window.clone(), now).is_none(), "it is enough");
        for y in 0..20 {
            paint(&mut window, 10, y);
            let next = sent.next(window.clone(), now).expect("a picture");
            assert_eq!(next.areas, [[0, 0, 64, 64]]);
            assert!(!next.videos[0].begins && !next.videos[0].data.is_empty());
        }
        assert_eq!(sent.next(frame(10, 10), now).unwrap().size, (10, 10));
    }

    #[test]
    fn a_window_shows_even_if_its_codec_does_not_work() {
        if !can_encode() {
            return eprintln!("there is no H.264 here");
        }
        let mut settings = Settings::default();
        assert_eq!(codec_for(&settings, &[]), Codec::H264);
        settings.codec = CodecChoice::Av1;
        assert_eq!(codec_for(&settings, &[]), Codec::H264);
        let decodes = Decodes {
            codec: Codec::Av1,
            on_gpu: true,
            is_smooth: false,
        };
        let codec = codec_for(&settings, &[decodes]);
        assert_eq!(codec, Codec::Av1);
        let mut sent = Sent::new(settings, codec, 60);
        let mut window = frame(1280, 720);
        let first = sent
            .next(window.clone(), Instant::now())
            .expect("a picture");
        assert!(first.videos[0].begins);
        paint(&mut window, 0, 0);
        let next = sent.next(window, Instant::now()).expect("a picture");
        assert!(!next.videos[0].begins && !next.videos[0].data.is_empty());
        println!("it is {}", next.videos[0].codec);
    }

    #[test]
    fn a_window_of_any_size_can_be_encoded() {
        let some = [1, 2, 3, 4, 7, 8, 15, 16, 17, 31, 33, 63, 64, 65, 97, 129];
        let small = some
            .into_iter()
            .flat_map(|width| some.map(|height| (width, height)));
        let large = [
            (977, 480),
            (1177, 480),
            (1920, 1009),
            (1919, 1080),
            (1920, 1080),
        ];
        for (width, height) in small.chain(large) {
            let size = (width as u16, height as u16);
            let picture = frame(width, height).for_encoder([0, 0, size.0, size.1]);
            let picture = picture.expect("a picture");
            let (stride, rows) = stream::video_size([0, 0, size.0, size.1]);
            let (stride, rows) = (usize::from(stride), usize::from(rows));
            let row = |at: usize| &picture[at * stride..][..width];
            let is_right = |row: &[u8]| row.iter().all(|it| it.abs_diff(200) < 3);
            assert!(
                is_right(row(height - 1)),
                "the last row of {width}x{height}"
            );
            assert!(row(height).iter().all(|it| *it == 0), "{width}x{height}");
            assert!(
                picture[rows * stride..]
                    .iter()
                    .all(|it| it.abs_diff(128) < 3)
            );
        }
    }

    #[test]
    fn a_part_has_only_its_own_pixels() {
        let mut window = frame(5000, 10);
        for y in 0..10 {
            for x in 4096..5000 {
                window.pixels[(y * 5000 + x) * BYTES..][..BYTES].fill(100);
            }
        }
        let parts = stream::parts((5000, 10));
        for (part, expected) in [(parts[0], 200), (parts[1], 100)] {
            let picture = window.for_encoder(part).unwrap();
            let rows = picture.chunks(stream::video_size(part).0.into());
            for row in rows.take(10) {
                assert!(row[0].abs_diff(expected) < 3, "{} of {expected}", row[0]);
            }
        }
    }

    #[test]
    fn areas_that_only_touch_do_not_overlap() {
        assert!(overlap(&[0, 0, 10, 10], &[9, 9, 5, 5]));
        assert!(!overlap(&[0, 0, 10, 10], &[10, 0, 5, 5]));
    }
}
