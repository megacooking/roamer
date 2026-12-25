//! What is in a window, made from the pictures of the host.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, MutexGuard},
};

use rayon::prelude::*;
use roamer_protocol::{
    stream::{self, Area, Picture},
    video::Codec,
};
use yuv::{
    YuvBiPlanarImage, YuvConversionMode, YuvPlanarImage, YuvRange, YuvStandardMatrix,
    yuv_nv12_to_bgra, yuv420_to_bgra,
};

use crate::{
    desktop::Decoder,
    video::{self, Colors, Plane},
};

pub const BYTES: usize = 4;
/// The largest width and height.
const LARGEST: u16 = 8192;
/// So many rows of a video go to one core at a time. It is even, because two rows share
/// their colors.
const BAND: usize = 64;
/// What a video changes an opacity by.
const NEARLY: u8 = 8;

/// BGRA with multiplied alpha.
#[derive(Default)]
pub struct Canvas {
    pub size: (usize, usize),
    pub pixels: Vec<u8>,
}

#[derive(Default)]
pub struct Contents {
    /// Also that of the canvas.
    pub size: (usize, usize),
    /// The thread that draws has it, too. It is never locked for long.
    pub canvas: Arc<Mutex<Canvas>>,
    /// Those of the colors, and then those of the opacity.
    videos: Vec<Video>,
}

#[derive(Default)]
struct Video {
    size: (u16, u16),
    decoder: Option<Decoder>,
    /// The areas of each picture that the decoder has got, but has not given yet.
    waiting: VecDeque<Vec<Area>>,
    /// How many pictures the decoder needs before it gives the first.
    late: usize,
}

/// Nobody leaves it half done.
pub fn lock(canvas: &Mutex<Canvas>) -> MutexGuard<'_, Canvas> {
    canvas.lock().unwrap_or_else(|broken| broken.into_inner())
}

impl Contents {
    /// Takes a picture. Returns the areas that are new now.
    pub fn take(&mut self, picture: &Picture, videos: &[stream::Video<&[u8]>]) -> Vec<Area> {
        if picture.size.0 > LARGEST || picture.size.1 > LARGEST {
            return Vec::new();
        }
        let size = (picture.size.0.into(), picture.size.1.into());
        // The window has to get its new size even if the video comes later. Otherwise it
        // looks as if the user wants the old one.
        let is_resized = self.size != size && self.size != (0, 0);
        self.resize(size);
        let parts = stream::parts(picture.size);
        self.videos.resize_with(2 * parts.len(), Video::default);
        let mut all = Vec::new();
        if is_resized {
            all.push([0, 0, picture.size.0, picture.size.1]);
        }
        let videos = videos.iter().enumerate();
        for (number, video) in videos.filter(|(_, it)| !it.data.is_empty()) {
            let (part, shows) = if number < parts.len() {
                (parts[number], Shows::Colors)
            } else {
                (parts[number - parts.len()], Shows::Opacity)
            };
            let new = self.take_video(number, part, shows, &picture.areas, video);
            for area in new.unwrap_or_default() {
                if !all.contains(&area) {
                    all.push(area);
                }
            }
        }
        all
    }

    /// What was there stays, because the first picture of the new size may have only
    /// some of it.
    fn resize(&mut self, size: (usize, usize)) {
        if self.size == size {
            return;
        }
        let mut canvas = lock(&self.canvas);
        let canvas = &mut *canvas;
        let old = std::mem::replace(&mut canvas.pixels, vec![0; size.0 * size.1 * BYTES]);
        let width = size.0.min(self.size.0) * BYTES;
        if width > 0 {
            let rows = canvas.pixels.chunks_exact_mut(size.0 * BYTES);
            for (new, old) in rows.zip(old.chunks_exact(self.size.0 * BYTES)) {
                new[..width].copy_from_slice(&old[..width]);
            }
        }
        (self.size, canvas.size) = (size, size);
        for video in &mut self.videos {
            for areas in &mut video.waiting {
                areas.retain_mut(|[x, y, width, height]| {
                    let rest = |length: usize, at: u16| length.saturating_sub(at.into()) as u16;
                    *width = rest(size.0, *x).min(*width);
                    *height = rest(size.1, *y).min(*height);
                    *width > 0 && *height > 0
                });
            }
        }
    }

    /// Returns what it has shown, if there is a picture.
    fn take_video(
        &mut self,
        number: usize,
        part: Area,
        shows: Shows,
        areas: &[Area],
        new: &stream::Video<&[u8]>,
    ) -> Option<Vec<Area>> {
        if new.codec != Codec::H264 {
            return None;
        }
        let video = &mut self.videos[number];
        let size = stream::video_size(part);
        if video.size != size || new.begins {
            *video = Video {
                size,
                ..Video::default()
            };
        }
        let Video {
            decoder,
            waiting,
            late,
            ..
        } = video;
        let decoder = match decoder {
            Some(decoder) => decoder,
            None => decoder.insert(Decoder::new()?),
        };
        waiting.push_back(areas.to_vec());
        let Some(video) = decoder.decode(new.data) else {
            *late = (*late + 1).min(stream::REPEATS as usize);
            if waiting.len() > stream::REPEATS as usize {
                // The video is broken. If it goes on, all of it is new.
                *waiting = [vec![part]].into();
            }
            return None;
        };
        let [left, top, width, height] = part.map(usize::from);
        if video.size.0 < width || video.size.1 < height {
            return None;
        }
        // It is not known which of them this is. The last ones are drawn again later.
        let mut new = Vec::new();
        for area in waiting.iter().flatten() {
            if !new.contains(area) {
                new.push(*area);
            }
        }
        waiting.drain(..waiting.len().saturating_sub(*late));
        let stride = self.size.0 * BYTES;
        let mut canvas = lock(&self.canvas);
        let rows = &mut canvas.pixels[top * stride..(top + height) * stride];
        let bands = rows.par_chunks_mut(stride * BAND).enumerate();
        bands.for_each(|(band, pixels)| {
            // From here on all places are those in the video.
            let first = band * BAND;
            let last = first + pixels.len() / stride;
            let inside = |area: &Area| {
                let [x, y, area_width, area_height] = area.map(usize::from);
                let columns = x.max(left)..(x + area_width).min(left + width);
                let rows = y.max(top + first)..(y + area_height).min(top + last);
                let is_there = !columns.is_empty() && !rows.is_empty();
                is_there.then(|| {
                    let columns = columns.start - left..columns.end - left;
                    (columns, rows.start - top..rows.end - top)
                })
            };
            let areas: Vec<_> = new.iter().filter_map(inside).collect();
            if areas.is_empty() {
                return;
            }
            let converted = match shows {
                Shows::Colors => convert(&video, width, first, last - first),
                Shows::Opacity => Some(Vec::new()),
            };
            let Some(converted) = converted else {
                return;
            };
            for (columns, rows) in areas {
                for row in rows {
                    let start = (row - first) * stride + left * BYTES;
                    let row_of_window = &mut pixels[start..start + width * BYTES];
                    let to = &mut row_of_window[columns.start * BYTES..columns.end * BYTES];
                    match shows {
                        Shows::Colors => {
                            let start = (row - first) * width * BYTES;
                            let from = start + columns.start * BYTES..start + columns.end * BYTES;
                            to.copy_from_slice(&converted[from]);
                        }
                        Shows::Opacity => {
                            let (brightness, stride) = video.brightness;
                            let start = row * stride;
                            let from = start + columns.start..start + columns.end;
                            shine_through(to, &brightness[from]);
                        }
                    }
                }
            }
        });
        Some(new)
    }
}

#[derive(Clone, Copy)]
enum Shows {
    Colors,
    Opacity,
}

/// Video is never quite exact, but what is opaque or cannot be seen has to stay so. A
/// color that is multiplied with the opacity cannot be brighter than that.
fn shine_through(pixels: &mut [u8], opacity: &[u8]) {
    for (pixel, opacity) in pixels.as_chunks_mut::<BYTES>().0.iter_mut().zip(opacity) {
        let opacity = match *opacity {
            0..NEARLY => 0,
            opacity if opacity > u8::MAX - NEARLY => u8::MAX,
            opacity => opacity,
        };
        *pixel = pixel.map(|part| part.min(opacity));
    }
}

/// Some rows of a plane, and their length.
///
/// With an odd height, the converter takes the last row of a plane as the last one of the
/// picture. So the plane must not have more.
fn part((bytes, stride): Plane<'_>, first: usize, rows: usize) -> Option<(&[u8], u32)> {
    let part = bytes.get(first * stride..(first + rows) * stride)?;
    Some((part, u32::try_from(stride).ok()?))
}

/// Some rows of a video as pixels. `top` must be even.
fn convert(video: &video::Picture<'_>, width: usize, top: usize, rows: usize) -> Option<Vec<u8>> {
    let number = |value: usize| u32::try_from(value).ok();
    let color = |plane| part(plane, top / 2, rows.div_ceil(2));
    let (y_plane, y_stride) = part(video.brightness, top, rows)?;
    let height = number(rows)?;
    let stride = width * BYTES;
    let mut pixels = vec![0; stride * rows];
    let (width, stride) = (number(width)?, number(stride)?);
    let (range, matrix) = (YuvRange::Full, YuvStandardMatrix::Bt709);
    let converted = match video.colors {
        Colors::Apart(blue, red) => {
            let ((u_plane, u_stride), (v_plane, v_stride)) = (color(blue)?, color(red)?);
            let image = YuvPlanarImage {
                y_plane,
                y_stride,
                u_plane,
                u_stride,
                v_plane,
                v_stride,
                width,
                height,
            };
            yuv420_to_bgra(&image, &mut pixels, stride, range, matrix)
        }
        Colors::Mixed(colors) => {
            let (uv_plane, uv_stride) = color(colors)?;
            let image = YuvBiPlanarImage {
                y_plane,
                y_stride,
                uv_plane,
                uv_stride,
                width,
                height,
            };
            let mode = YuvConversionMode::Balanced;
            yuv_nv12_to_bgra(&image, &mut pixels, stride, range, matrix, mode)
        }
    };
    converted.ok()?;
    Some(pixels)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Decoders often give more rows than the picture has.
    #[test]
    fn a_video_with_an_odd_height_keeps_its_last_row() {
        let (width, height, stride) = (6, 5, 16);
        let mut brightness = vec![0; stride * 8];
        for (row, bytes) in brightness.chunks_exact_mut(stride).enumerate() {
            bytes.fill(row as u8 * 30);
        }
        let gray = vec![128; stride * 4];
        for colors in [
            Colors::Mixed((&gray, stride)),
            Colors::Apart((&gray, stride), (&gray, stride)),
        ] {
            let video = video::Picture {
                size: (width, 8),
                brightness: (&brightness, stride),
                colors,
            };
            let pixels = convert(&video, width, 0, height).unwrap();
            for (row, bytes) in pixels.chunks_exact(width * BYTES).enumerate() {
                assert!(
                    bytes[0].abs_diff(row as u8 * 30) < 3,
                    "row {row}: {bytes:?}"
                );
            }
        }
    }

    #[test]
    fn a_new_size_keeps_what_was_there() {
        let mut contents = Contents::default();
        contents.resize((4, 4));
        lock(&contents.canvas).pixels.fill(1);
        contents.resize((6, 2));
        let canvas = lock(&contents.canvas);
        assert_eq!(canvas.pixels.len(), 6 * 2 * BYTES);
        let found = [3, 4, 9, 10].map(|pixel| canvas.pixels[pixel * BYTES]);
        assert_eq!(found, [1, 0, 1, 0]);
    }

    #[test]
    fn what_is_opaque_or_invisible_stays_so() {
        let mut pixels = [[200, 100, 90, 255]; 4].concat();
        shine_through(&mut pixels, &[252, 3, 95, 200]);
        let expected = [
            [200, 100, 90, 255],
            [0; 4],
            [95, 95, 90, 95],
            [200, 100, 90, 200],
        ];
        assert_eq!(pixels, expected.concat());
    }

    #[test]
    fn broken_pictures_are_refused() {
        let mut contents = Contents::default();
        let picture = Picture {
            frame: 1,
            size: (4, 4),
            areas: vec![[0, 0, 4, 4]],
        };
        let video = stream::Video {
            codec: Codec::H264,
            begins: true,
            data: &b"no video"[..],
        };
        assert!(contents.take(&picture, &[video]).is_empty());
        let wider = Picture {
            size: (8, 4),
            ..picture.clone()
        };
        let new = contents.take(&wider, &[video]);
        assert_eq!(new, [[0, 0, 8, 4]], "the window has a new size anyway");
        let huge = Picture {
            size: (u16::MAX, u16::MAX),
            ..picture
        };
        assert!(contents.take(&huge, &[]).is_empty());
    }
}
