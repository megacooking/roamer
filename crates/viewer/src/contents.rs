//! What is in a window, made from the pictures of the host.

use rayon::prelude::*;
use roamer_protocol::stream::{self, Area, Kind, Picture};
use yuv::{YuvPlanarImage, YuvRange, YuvStandardMatrix, yuv420_to_bgra};

use crate::h264::{self, Decoder};

pub const BYTES: usize = 4;
/// The largest width and height.
const LARGEST: u16 = 8192;
/// So many rows of a video go to one core at a time. It is even, because two rows share
/// their colors.
const BAND: usize = 64;

/// BGRA with multiplied alpha, as Wayland has it.
#[derive(Default)]
pub struct Contents {
    pub size: (usize, usize),
    pub pixels: Vec<u8>,
    decoder: Option<Decoder>,
}

impl Contents {
    /// Takes the areas of a picture. Returns whether that was possible.
    #[must_use]
    pub fn take(&mut self, picture: &Picture, data: &[u8]) -> bool {
        if picture.size.0 > LARGEST || picture.size.1 > LARGEST {
            return false;
        }
        self.resize((picture.size.0.into(), picture.size.1.into()));
        match picture.kind {
            Kind::Exact => self.take_exact(&picture.areas, data),
            Kind::Video => self.take_video(&picture.areas, data),
        }
        .is_some()
    }

    /// What was there stays, because the first picture of the new size may have only
    /// some of it.
    fn resize(&mut self, size: (usize, usize)) {
        if self.size == size {
            return;
        }
        let old = std::mem::replace(&mut self.pixels, vec![0; size.0 * size.1 * BYTES]);
        let width = size.0.min(self.size.0) * BYTES;
        if width > 0 {
            let rows = self.pixels.chunks_exact_mut(size.0 * BYTES);
            for (new, old) in rows.zip(old.chunks_exact(self.size.0 * BYTES)) {
                new[..width].copy_from_slice(&old[..width]);
            }
        }
        self.size = size;
        self.decoder = None;
    }

    fn take_exact(&mut self, areas: &[Area], mut data: &[u8]) -> Option<()> {
        let mut parts = Vec::with_capacity(areas.len());
        for area in areas {
            let (length, rest) = data.split_first_chunk()?;
            let length = usize::try_from(u32::from_le_bytes(*length)).ok()?;
            let (part, rest) = rest.split_at_checked(length)?;
            parts.push((area, part));
            data = rest;
        }
        let unpack = |(area, part): &(&Area, &[u8])| {
            let [_, _, width, height] = area.map(usize::from);
            let length = width * height * BYTES;
            let mut pixels = zstd::bulk::decompress(part, length).ok()?;
            (pixels.len() == length).then_some(())?;
            stream::unpack(&mut pixels, width);
            Some(pixels)
        };
        let unpacked: Option<Vec<_>> = match parts.as_slice() {
            // Most pictures are small, and not worth waking other cores for.
            [part] => unpack(part).map(|pixels| vec![pixels]),
            parts => parts.par_iter().map(unpack).collect(),
        };
        let stride = self.size.0 * BYTES;
        for (area, new) in areas.iter().zip(unpacked?) {
            let [x, y, width, _] = area.map(usize::from);
            for (row, new) in new.chunks_exact(width * BYTES).enumerate() {
                let start = (y + row) * stride + x * BYTES;
                self.pixels[start..start + new.len()].copy_from_slice(new);
            }
        }
        Some(())
    }

    fn take_video(&mut self, areas: &[Area], data: &[u8]) -> Option<()> {
        let (width, height) = self.size;
        let decoder = match &mut self.decoder {
            Some(decoder) => decoder,
            None => self.decoder.insert(Decoder::new()?),
        };
        let picture = decoder.decode(data)?;
        if picture.size.0 < width || picture.size.1 < height {
            return None;
        }
        let stride = width * BYTES;
        let bands = self.pixels.par_chunks_mut(stride * BAND).enumerate();
        bands.for_each(|(band, pixels)| {
            let top = band * BAND;
            let rows = top..top + pixels.len() / stride;
            let areas = areas.iter().map(|area| area.map(usize::from));
            let areas = areas.filter(|[_, y, _, height]| *y < rows.end && y + height > rows.start);
            let areas: Vec<_> = areas.collect();
            if areas.is_empty() {
                return;
            }
            let Some(new) = convert(&picture, width, top, rows.len()) else {
                return;
            };
            for [x, y, width, height] in areas {
                for row in y.max(rows.start)..(y + height).min(rows.end) {
                    let start = (row - top) * stride + x * BYTES;
                    let part = start..start + width * BYTES;
                    pixels[part.clone()].copy_from_slice(&new[part]);
                }
            }
        });
        Some(())
    }
}

/// Some rows of a video as pixels. `top` must be even.
fn convert(video: &h264::Picture, width: usize, top: usize, rows: usize) -> Option<Vec<u8>> {
    let number = |value: usize| u32::try_from(value).ok();
    let [(y, y_stride), (u, u_stride), (v, v_stride)] = video.planes;
    let image = YuvPlanarImage {
        y_plane: y.get(top * y_stride..)?,
        y_stride: number(y_stride)?,
        u_plane: u.get(top / 2 * u_stride..)?,
        u_stride: number(u_stride)?,
        v_plane: v.get(top / 2 * v_stride..)?,
        v_stride: number(v_stride)?,
        width: number(width)?,
        height: number(rows)?,
    };
    let stride = width * BYTES;
    let mut pixels = vec![0; stride * rows];
    let (range, matrix) = (YuvRange::Full, YuvStandardMatrix::Bt709);
    yuv420_to_bgra(&image, &mut pixels, number(stride)?, range, matrix).ok()?;
    Some(pixels)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exact(size: (u16, u16), areas: &[(Area, u8)]) -> (Picture, Vec<u8>) {
        let mut data = Vec::new();
        for ([_, _, width, height], color) in areas {
            let mut pixels = vec![*color; usize::from(*width) * usize::from(*height) * BYTES];
            stream::pack(&mut pixels, usize::from(*width));
            let packed = zstd::bulk::compress(&pixels, 1).unwrap();
            data.extend(u32::try_from(packed.len()).unwrap().to_le_bytes());
            data.extend(packed);
        }
        let picture = Picture {
            kind: Kind::Exact,
            frame: 1,
            size,
            areas: areas.iter().map(|(area, _)| *area).collect(),
        };
        (picture, data)
    }

    fn pixel(contents: &Contents, x: usize, y: usize) -> u8 {
        contents.pixels[(y * contents.size.0 + x) * BYTES]
    }

    #[test]
    fn areas_go_where_they_belong() {
        let mut contents = Contents::default();
        let (picture, data) = exact((8, 4), &[([0, 0, 8, 4], 1)]);
        assert!(contents.take(&picture, &data));
        let (picture, data) = exact((8, 4), &[([1, 1, 2, 2], 2), ([7, 3, 1, 1], 3)]);
        assert!(contents.take(&picture, &data));
        let places = [(0, 0), (1, 1), (2, 2), (3, 2), (1, 3), (7, 3)];
        let found = places.map(|(x, y)| pixel(&contents, x, y));
        assert_eq!(found, [1, 2, 2, 1, 1, 3]);
    }

    #[test]
    fn a_new_size_keeps_what_was_there() {
        let mut contents = Contents::default();
        let (picture, data) = exact((4, 4), &[([0, 0, 4, 4], 1)]);
        assert!(contents.take(&picture, &data));
        let (picture, data) = exact((6, 2), &[([5, 0, 1, 2], 2)]);
        assert!(contents.take(&picture, &data));
        assert_eq!(contents.pixels.len(), 6 * 2 * BYTES);
        let found = [(3, 1), (4, 1), (5, 1)].map(|(x, y)| pixel(&contents, x, y));
        assert_eq!(found, [1, 0, 2]);
    }

    #[test]
    fn broken_pictures_are_refused() {
        let mut contents = Contents::default();
        let (picture, data) = exact((4, 4), &[([0, 0, 4, 4], 1)]);
        assert!(!contents.take(&picture, &data[..data.len() - 1]));
        assert!(!contents.take(&picture, &[9; 40]));
        let (_, small) = exact((4, 4), &[([0, 0, 2, 2], 1)]);
        assert!(!contents.take(&picture, &small));
        let video = Picture {
            kind: Kind::Video,
            ..picture
        };
        assert!(!contents.take(&video, b"no video"));
        let huge = Picture {
            size: (u16::MAX, u16::MAX),
            ..video
        };
        assert!(!contents.take(&huge, b""));
    }
}
