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
use tracing::{info, warn};
use yuv::{
    YuvBiPlanarImage, YuvConversionMode, YuvPlanarImage, YuvRange, YuvStandardMatrix,
    yuv_nv12_to_bgra, yuv420_to_bgra,
};

use crate::{
    decoders::{self, Place, decoders},
    video::{self, Broken, Colors, Decode, Plane},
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

pub struct Contents {
    /// Also that of the canvas.
    pub size: (usize, usize),
    /// The thread that draws has it, too. It is never locked for long.
    pub canvas: Arc<Mutex<Canvas>>,
    /// Those of the colors, and then those of the opacity.
    videos: Vec<Video>,
    /// The host has to begin its videos again. If there is a codec, it is not to use that
    /// any more. See [`stream::ToHost::Renew`].
    pub renew: Option<Option<Codec>>,
    /// How often that was because of the CPU.
    renewed: usize,
    /// The graphics card has stopped in the middle of a video.
    lost_gpu: bool,
    places: Places,
    open: Open,
}

type Places = fn(Codec, (u16, u16)) -> &'static [Place];
type Open = fn(Codec, Place, (u16, u16)) -> Option<Box<dyn Decode>>;

impl Default for Contents {
    fn default() -> Self {
        Self::new(|codec, size| decoders().places(codec, size), decoders::open)
    }
}

#[derive(Default)]
struct Video {
    size: (u16, u16),
    /// Nothing until the video begins, and after it was broken.
    decoder: Option<(Place, Box<dyn Decode>)>,
    /// The areas of each picture that the decoder has got, but has not given yet.
    waiting: VecDeque<Vec<Area>>,
    /// How many pictures the decoder needs before it gives the first.
    late: usize,
}

/// Nobody leaves it half done.
pub fn lock(canvas: &Mutex<Canvas>) -> MutexGuard<'_, Canvas> {
    canvas.lock().unwrap_or_else(|broken| broken.into_inner())
}

/// If the host cannot send what the CPU decodes, it does not help to ask more often.
const MOST_RENEWED: usize = 3;

/// A picture that has less than the part is broken, too.
fn whole<'a>(
    decoder: &'a mut dyn Decode,
    data: &[u8],
    [_, _, width, height]: Area,
) -> Result<Option<video::Picture<'a>>, Broken> {
    let picture = decoder.decode(data)?;
    let is_small =
        |it: &video::Picture<'_>| it.size.0 < usize::from(width) || it.size.1 < usize::from(height);
    if picture.as_ref().is_some_and(is_small) {
        return Err(Broken);
    }
    Ok(picture)
}

impl Contents {
    fn new(places: Places, open: Open) -> Self {
        Self {
            size: (0, 0),
            canvas: Arc::default(),
            videos: Vec::new(),
            renew: None,
            renewed: 0,
            lost_gpu: false,
            places,
            open,
        }
    }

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
        let size = stream::video_size(part);
        if new.begins {
            self.videos[number] = Video {
                size,
                ..Video::default()
            };
        }
        // Until it begins again, there is nothing to do with it.
        let mut video = std::mem::take(&mut self.videos[number]);
        if video.size != size {
            return None;
        }
        let shown = if new.begins {
            self.begin(&mut video, part, shows, areas, new)
        } else {
            self.go_on(&mut video, part, shows, areas, new)
        };
        self.videos[number] = video;
        shown
    }

    /// Finds a decoder that takes the first picture. A driver may refuse the size, or
    /// have too many videos already.
    fn begin(
        &mut self,
        video: &mut Video,
        part: Area,
        shows: Shows,
        areas: &[Area],
        new: &stream::Video<&[u8]>,
    ) -> Option<Vec<Area>> {
        let places = (self.places)(new.codec, video.size);
        for place in places {
            if *place == Place::Gpu && self.lost_gpu {
                continue;
            }
            let Some(mut decoder) = (self.open)(new.codec, *place, video.size) else {
                continue;
            };
            video.waiting = [areas.to_vec()].into();
            let Ok(decoded) = whole(&mut *decoder, new.data, part) else {
                info!(size = ?video.size, "this could not decode it: {}", decoder.name());
                continue;
            };
            let shown = match decoded {
                Some(picture) => Some(self.show(&picture, part, shows, video)),
                None => {
                    video.late = 1;
                    None
                }
            };
            info!(size = ?video.size, "decodes {}", decoder.name());
            video.decoder = Some((*place, decoder));
            if places.first() != Some(place) && new.codec != Codec::H264 {
                // The host has chosen it because of the graphics card.
                self.renew = Some(Some(new.codec));
            }
            return shown;
        }
        warn!(codec = %new.codec, "nothing could decode a video");
        if new.codec != Codec::H264 {
            self.renew = Some(Some(new.codec));
        }
        None
    }

    fn go_on(
        &mut self,
        video: &mut Video,
        part: Area,
        shows: Shows,
        areas: &[Area],
        new: &stream::Video<&[u8]>,
    ) -> Option<Vec<Area>> {
        let (place, mut decoder) = video.decoder.take()?;
        video.waiting.push_back(areas.to_vec());
        let most = stream::REPEATS as usize;
        let shown = match whole(&mut *decoder, new.data, part) {
            Ok(Some(picture)) => Some(self.show(&picture, part, shows, video)),
            Ok(None) if video.waiting.len() <= most => {
                video.late = (video.late + 1).min(most);
                None
            }
            Ok(None) | Err(Broken) => {
                warn!("could not go on with {}", decoder.name());
                if place == Place::Gpu {
                    self.lost_gpu = true;
                    // The CPU may be too slow for the others.
                    self.renew = Some(Some(new.codec).filter(|it| *it != Codec::H264));
                } else if self.renewed < MOST_RENEWED {
                    self.renewed += 1;
                    self.renew = Some(None);
                } else {
                    // If it goes on after all, everything in it is new.
                    video.waiting = [vec![part]].into();
                    video.decoder = Some((place, decoder));
                }
                return None;
            }
        };
        video.decoder = Some((place, decoder));
        shown
    }

    /// Puts a picture on the canvas. Returns the areas that it has.
    fn show(
        &self,
        picture: &video::Picture<'_>,
        part: Area,
        shows: Shows,
        Video { waiting, late, .. }: &mut Video,
    ) -> Vec<Area> {
        let [left, top, width, height] = part.map(usize::from);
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
                Shows::Colors => convert(picture, width, first, last - first),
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
                            let (brightness, stride) = picture.brightness;
                            let start = row * stride;
                            let from = start + columns.start..start + columns.end;
                            shine_through(to, &brightness[from]);
                        }
                    }
                }
            }
        });
        new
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

    /// Works, or fails from the picture with this number on.
    struct Fake {
        place: Place,
        fails_at: u8,
        plane: Vec<u8>,
    }

    impl Decode for Fake {
        fn name(&self) -> String {
            format!("{:?}", self.place)
        }

        fn decode(&mut self, data: &[u8]) -> Result<Option<video::Picture<'_>>, Broken> {
            if data[0] >= self.fails_at {
                return Err(Broken);
            }
            Ok(Some(video::Picture {
                size: (192, 192),
                brightness: (&self.plane, 192),
                colors: Colors::Mixed((&self.plane, 192)),
            }))
        }
    }

    fn fake(place: Place, fails_at: u8) -> Option<Box<dyn Decode>> {
        Some(Box::new(Fake {
            place,
            fails_at,
            plane: vec![128; 192 * 192],
        }))
    }

    /// A decoder with a graphics card begins, and then breaks with picture 2.
    fn that_breaks() -> Contents {
        Contents::new(
            |_, _| &[Place::Gpu, Place::Cpu],
            |_, place, _| fake(place, if place == Place::Gpu { 2 } else { 9 }),
        )
    }

    fn take(contents: &mut Contents, codec: Codec, number: u8, begins: bool) -> bool {
        let picture = Picture {
            frame: number.into(),
            size: (100, 100),
            areas: vec![[0, 0, 100, 100]],
        };
        let data = &[number][..];
        let video = stream::Video {
            codec,
            begins,
            data,
        };
        !contents.take(&picture, &[video]).is_empty()
    }

    #[test]
    fn a_graphics_card_that_is_lost_leaves_the_cpu() {
        for (codec, renew) in [(Codec::H264, None), (Codec::Hevc, Some(Codec::Hevc))] {
            let mut contents = that_breaks();
            assert!(take(&mut contents, codec, 0, true));
            assert!(take(&mut contents, codec, 1, false));
            assert_eq!(contents.renew, None);
            assert!(!take(&mut contents, codec, 2, false));
            assert_eq!(contents.renew.take(), Some(renew));
            // These were on the way.
            assert!(!take(&mut contents, codec, 3, false));
            assert_eq!(contents.renew, None, "it asks only once");
            assert!(take(&mut contents, Codec::H264, 4, true));
            assert!(take(&mut contents, Codec::H264, 5, false));
            assert_eq!(contents.renew, None);
        }
    }

    #[test]
    fn a_graphics_card_that_refuses_a_video_leaves_the_cpu() {
        for (codec, renew) in [(Codec::H264, None), (Codec::Av1, Some(Some(Codec::Av1)))] {
            let mut contents = that_breaks();
            // The CPU shows it at once, but may be too slow for a newer codec.
            assert!(take(&mut contents, codec, 3, true));
            assert_eq!(contents.renew.take(), renew);
        }
    }

    #[test]
    fn a_codec_that_nothing_decodes_is_given_up() {
        let mut contents = Contents::new(|_, _| &[Place::Cpu], |_, _, _| None);
        assert!(!take(&mut contents, Codec::Hevc, 0, true));
        assert_eq!(contents.renew.take(), Some(Some(Codec::Hevc)));
        // There is nothing else to ask for.
        assert!(!take(&mut contents, Codec::H264, 0, true));
        assert_eq!(contents.renew, None);
    }

    #[test]
    fn a_broken_video_begins_again_but_not_for_ever() {
        let mut contents = Contents::new(|_, _| &[Place::Cpu], |_, place, _| fake(place, 1));
        for round in 0..5 {
            assert!(take(&mut contents, Codec::H264, 0, true));
            assert!(!take(&mut contents, Codec::H264, 1, false));
            let asks = contents.renew.take() == Some(None);
            assert_eq!(asks, round < MOST_RENEWED);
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
        let mut contents = Contents::new(|_, _| &[Place::Cpu], decoders::open);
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
