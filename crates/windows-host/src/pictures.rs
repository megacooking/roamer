//! Finds what has changed in a window, and packs it for the client.
//!
//! What changes now and then is sent without loss. If much of a window keeps changing,
//! that becomes H.264, and is sent again without loss once it stands still.

use std::time::{Duration, Instant};

use rayon::prelude::*;
use roamer_protocol::stream::{self, Area, Kind};
use roamer_windows_desktop::h264::Encoder;
use tracing::debug;
use yuv::{
    BufferStoreMut, YuvBiPlanarImageMut, YuvConversionMode, YuvRange, YuvStandardMatrix,
    bgra_to_yuv_nv12,
};

pub const BYTES: usize = 4;
/// The width and height of the parts that are compared.
const TILE: usize = 64;
/// So many rows go to one core at a time. The viewer unpacks them like that, too.
const BAND: usize = 2 * TILE;
/// Pictures per second.
pub const RATE: u32 = 60;
/// How long something that was video has to stand still.
const STILL: Duration = Duration::from_millis(300);
/// How many of the last 16 pictures have to change much to make it a video.
const BUSY: u32 = 6;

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
                    let is_next = above[1] + above[3] == area[1];
                    is_same && is_next && usize::from(above[3]) < BAND
                });
                match above {
                    Some(above) => above[3] += area[3],
                    None => areas.push(area),
                }
            }
        }
        areas
    }

    fn pack(&self, areas: &[Area]) -> Vec<u8> {
        let pack = |area: &Area| {
            let [x, y, width, height] = area.map(usize::from);
            let mut pixels = Vec::with_capacity(width * height * BYTES);
            for y in y..y + height {
                let start = y * self.stride() + x * BYTES;
                pixels.extend(&self.pixels[start..start + width * BYTES]);
            }
            stream::pack(&mut pixels, width);
            zstd::bulk::compress(&pixels, 1).expect("there is enough room")
        };
        let parts: Vec<_> = areas.par_iter().map(pack).collect();
        let mut data = Vec::with_capacity(parts.iter().map(|part| part.len() + 4).sum());
        for part in parts {
            data.extend((part.len() as u32).to_le_bytes());
            data.extend(part);
        }
        data
    }

    /// The brightness, and then the colors. An encoder wants even lengths.
    fn for_encoder(&self) -> Option<Vec<u8>> {
        let (width, height) = even(self);
        let mut picture = vec![0; width * height * 3 / 2];
        let (brightness, colors) = picture.split_at_mut(width * height);
        let mut image = YuvBiPlanarImageMut {
            y_plane: BufferStoreMut::Borrowed(brightness),
            y_stride: width as u32,
            uv_plane: BufferStoreMut::Borrowed(colors),
            uv_stride: width as u32,
            width: self.width as u32,
            height: self.height as u32,
        };
        bgra_to_yuv_nv12(
            &mut image,
            &self.pixels,
            self.stride() as u32,
            YuvRange::Full,
            YuvStandardMatrix::Bt709,
            YuvConversionMode::Balanced,
        )
        .ok()?;
        Some(picture)
    }
}

fn even(frame: &Frame) -> (usize, usize) {
    (
        frame.width.next_multiple_of(2),
        frame.height.next_multiple_of(2),
    )
}

/// What goes to the client.
pub struct Update {
    pub kind: Kind,
    pub size: (u16, u16),
    pub areas: Vec<Area>,
    pub data: Vec<u8>,
}

/// What the client has of one window.
#[derive(Default)]
pub struct Sent {
    last: Option<Frame>,
    /// The tiles that have come as video.
    blurred: Vec<bool>,
    /// One bit for each of the last pictures: whether much of it was new.
    busy: u16,
    busy_at: Option<Instant>,
    encoder: Option<Encoder>,
    /// It holds pictures back, or there is none.
    no_encoder: bool,
}

impl Sent {
    /// Returns nothing if the client has all of it.
    pub fn next(&mut self, new: Frame, takes_video: bool, now: Instant) -> Option<Update> {
        let old = self.last.take();
        let old = old.filter(|old| (old.width, old.height) == (new.width, new.height));
        let Some(old) = old else {
            // The viewer begins again as well.
            self.encoder = None;
            let all = vec![true; new.columns() * new.height.div_ceil(TILE)];
            self.blurred = vec![false; all.len()];
            return Some(self.exact(new, all));
        };
        let mut changed = new.differs(&old);
        let count = changed.iter().filter(|changed| **changed).count();
        // Typing changes a line, but a video a quarter or more.
        let is_much = count >= 8 && count * 4 >= changed.len();
        self.busy = self.busy << 1 | u16::from(is_much);
        if is_much {
            self.busy_at = Some(now);
        }
        if is_much && takes_video && !self.no_encoder && self.busy.count_ones() >= BUSY {
            if let Some(data) = self.encode(&new) {
                for (blurred, changed) in self.blurred.iter_mut().zip(&changed) {
                    *blurred |= changed;
                }
                let areas = new.areas(&changed);
                return Some(self.update(Kind::Video, new, areas, data));
            }
            debug!("there is no quick encoder for this window");
            (self.encoder, self.no_encoder) = (None, true);
        }
        let is_still = self.busy_at.is_none_or(|at| now - at >= STILL);
        if is_still && self.blurred.contains(&true) {
            for (changed, blurred) in changed.iter_mut().zip(&self.blurred) {
                *changed |= blurred;
            }
        }
        if !changed.contains(&true) {
            self.last = Some(new);
            return None;
        }
        Some(self.exact(new, changed))
    }

    fn encode(&mut self, frame: &Frame) -> Option<Vec<u8>> {
        if self.encoder.is_none() {
            let (width, height) = even(frame);
            self.encoder = Encoder::new((width as u32, height as u32), RATE);
        }
        self.encoder.as_mut()?.encode(&frame.for_encoder()?)
    }

    fn exact(&mut self, frame: Frame, tiles: Vec<bool>) -> Update {
        for (blurred, sent) in self.blurred.iter_mut().zip(&tiles) {
            *blurred &= !sent;
        }
        let areas = frame.areas(&tiles);
        let data = frame.pack(&areas);
        self.update(Kind::Exact, frame, areas, data)
    }

    fn update(&mut self, kind: Kind, frame: Frame, areas: Vec<Area>, data: Vec<u8>) -> Update {
        let size = (frame.width as u16, frame.height as u16);
        self.last = Some(frame);
        Update {
            kind,
            size,
            areas,
            data,
        }
    }
}

#[cfg(test)]
mod tests {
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
        let now = Instant::now();
        let mut sent = Sent::default();
        let mut window = frame(150, 300);
        let first = sent.next(window.clone(), false, now).unwrap();
        assert_eq!(first.size, (150, 300));
        // As large as the viewer unpacks at a time.
        let whole = [[0, 0, 150, 128], [0, 128, 150, 128], [0, 256, 150, 44]];
        assert_eq!(first.areas, whole);
        assert!(sent.next(window.clone(), false, now).is_none());

        paint(&mut window, 149, 299);
        paint(&mut window, 0, 63);
        paint(&mut window, 10, 64);
        let next = sent.next(window.clone(), false, now).unwrap();
        assert_eq!(next.areas, [[0, 0, 64, 128], [128, 256, 22, 44]]);
        assert!(sent.next(window, false, now).is_none());
        assert_eq!(sent.next(frame(10, 10), false, now).unwrap().areas.len(), 1);
    }

    #[test]
    fn the_client_can_unpack_it() {
        let mut window = frame(100, 70);
        paint(&mut window, 70, 66);
        let areas = [[64, 64, 36, 6]];
        let data = window.pack(&areas);
        let (length, part) = data.split_first_chunk::<4>().unwrap();
        assert_eq!(u32::from_le_bytes(*length) as usize, part.len());
        let mut pixels = zstd::bulk::decompress(part, 36 * 6 * BYTES).unwrap();
        stream::unpack(&mut pixels, 36);
        assert_eq!(pixels[(2 * 36 + 6) * BYTES], 201);
        assert_eq!(
            pixels.iter().filter(|byte| **byte == 200).count(),
            36 * 6 * 4 - 1
        );
    }

    #[test]
    fn what_was_video_is_sent_again_once_it_stands_still() {
        let start = Instant::now();
        let mut sent = Sent::default();
        let mut window = frame(640, 480);
        sent.next(window.clone(), true, start);
        let mut videos = 0;
        for _ in 0..20 {
            for pixel in &mut window.pixels[..640 * 320 * BYTES] {
                *pixel ^= 9;
            }
            let update = sent.next(window.clone(), true, start).unwrap();
            videos += u32::from(update.kind == Kind::Video);
        }
        if videos == 0 {
            // It is still sent, but without an encoder.
            return assert!(sent.no_encoder);
        }
        assert!(sent.next(window.clone(), true, start).is_none());
        let again = sent.next(window.clone(), true, start + STILL).unwrap();
        assert_eq!(again.kind, Kind::Exact);
        assert_eq!(again.areas.iter().map(|area| area[3]).sum::<u16>(), 320);
        assert!(sent.next(window, true, start + STILL).is_none());
    }
}
