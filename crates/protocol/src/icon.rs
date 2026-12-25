//! The icons of windows. See [`ICON`](crate::stream::ICON).
//!
//! ```text
//! window u32, and 1 as u8 if its icon follows, or 0 if it is that of the message before
//! for each picture its side u16, and its pixels
//! ```
//!
//! Without a picture, the app has no icon, and the client shows one of its own. All
//! numbers are little-endian.

use std::{sync::Arc, time::Instant};

/// What clients need: for the title bar, the taskbar and larger places, also on a screen
/// that shows everything twice as large.
pub const SIDES: [u16; 4] = [16, 32, 48, LARGEST];
/// No side is longer, and no icon has more pictures than [`SIDES`].
pub const LARGEST: u16 = 96;

const HEADER: usize = 5;
const BYTES: usize = 4;
/// So many icons can come at once, and then so many more in each second. Hosts look for
/// changes less often, so only a broken or hostile one gets there.
const AT_ONCE: f64 = 256.0;
const EACH_SECOND: f64 = 16.0;

/// A square with blue, green, red and the opacity of each pixel, from the top to the
/// bottom. The colors are multiplied with the opacity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    side: u16,
    pixels: Vec<u8>,
}

/// The same picture in more than one size. Empty if the app has none.
pub type Icon = Arc<[Picture]>;

impl Picture {
    /// Puts pixels as above into the middle of a square. Nothing if the size is wrong, or
    /// if nobody could see the picture.
    pub fn new((width, height): (u32, u32), pixels: &[u8]) -> Option<Self> {
        let side = u16::try_from(width.max(height)).ok()?;
        let (width, height) = (usize::try_from(width).ok()?, usize::try_from(height).ok()?);
        let length = width.checked_mul(height)?.checked_mul(BYTES)?;
        let is_visible = |pixels: &[u8]| pixels.as_chunks::<BYTES>().0.iter().any(|it| it[3] > 0);
        if pixels.len() != length || !is_visible(pixels) {
            return None;
        }
        if width == height {
            let pixels = pixels.to_vec();
            return Some(Self { side, pixels });
        }
        let whole = usize::from(side);
        let mut square = vec![0; whole * whole * BYTES];
        let start = ((whole - height) / 2 * whole + (whole - width) / 2) * BYTES;
        let rows = square[start..].chunks_mut(whole * BYTES);
        for (row, from) in rows.zip(pixels.chunks_exact(width * BYTES)) {
            row[..from.len()].copy_from_slice(from);
        }
        let pixels = square;
        Some(Self { side, pixels })
    }

    pub fn side(&self) -> u16 {
        self.side
    }

    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    /// The pixels with colors that are not multiplied with the opacity.
    pub fn straight(&self) -> Vec<u8> {
        let mut pixels = self.pixels.clone();
        divide(&mut pixels);
        pixels
    }

    /// Each new pixel is the average of what it covers.
    fn shrunk(&self, side: u16) -> Self {
        let (from, to) = (usize::from(self.side), usize::from(side));
        // Both sides are `from * to` long here, so that all edges are whole numbers.
        let covered = |at: usize| {
            let (start, end) = (at * from, (at + 1) * from);
            (start / to..end.div_ceil(to)).map(move |source| {
                let length = end.min((source + 1) * to) - start.max(source * to);
                (source, length as u64)
            })
        };
        let all = (from * from) as u64;
        let mut pixels = Vec::with_capacity(to * to * BYTES);
        for y in 0..to {
            for x in 0..to {
                let mut sum = [all / 2; BYTES];
                for (row, height) in covered(y) {
                    for (column, width) in covered(x) {
                        let at = (row * from + column) * BYTES;
                        for (sum, value) in sum.iter_mut().zip(&self.pixels[at..at + BYTES]) {
                            *sum += u64::from(*value) * height * width;
                        }
                    }
                }
                pixels.extend(sum.map(|sum| (sum / all) as u8));
            }
        }
        Self { side, pixels }
    }
}

/// Multiplies the colors with the opacity.
pub fn multiply(pixels: &mut [u8]) {
    for pixel in pixels.as_chunks_mut::<BYTES>().0 {
        let opacity = u16::from(pixel[3]);
        for color in &mut pixel[..3] {
            *color = ((u16::from(*color) * opacity + 127) / 255) as u8;
        }
    }
}

/// The other way round.
pub fn divide(pixels: &mut [u8]) {
    for pixel in pixels.as_chunks_mut::<BYTES>().0 {
        let opacity = u16::from(pixel[3]).max(1);
        for color in &mut pixel[..3] {
            *color = (u16::from(*color) * 255 / opacity).min(255) as u8;
        }
    }
}

/// Makes the sizes that clients need from what there is. Nothing gets larger, because the
/// client can do that as well.
pub fn fit(pictures: &[Picture]) -> Icon {
    let largest = pictures.iter().map(Picture::side).max().unwrap_or(0);
    let mut sides: Vec<_> = SIDES.into_iter().filter(|side| *side <= largest).collect();
    if largest > 0 && largest < LARGEST && !sides.contains(&largest) {
        sides.push(largest);
    }
    let make = |side: u16| {
        let larger = pictures.iter().filter(|it| it.side >= side);
        let from = larger.min_by_key(|it| it.side)?;
        Some(if from.side == side {
            from.clone()
        } else {
            from.shrunk(side)
        })
    };
    sides.into_iter().filter_map(make).collect()
}

/// Writes the messages of one connection.
#[derive(Debug, Default)]
pub struct Writer {
    last: Option<Icon>,
}

impl Writer {
    pub fn write(&mut self, window: u32, icon: &Icon) -> Vec<u8> {
        let mut message = window.to_le_bytes().to_vec();
        let is_known = self.last.as_ref() == Some(icon);
        message.push(u8::from(!is_known));
        if !is_known {
            for picture in icon.iter() {
                message.extend(picture.side.to_le_bytes());
                message.extend(&picture.pixels);
            }
            self.last = Some(icon.clone());
        }
        message
    }
}

/// Reads the messages of one connection. The other side is not trusted.
#[derive(Debug)]
pub struct Reader {
    last: Icon,
    /// How many more may come, and when that was counted.
    left: (f64, Option<Instant>),
}

impl Default for Reader {
    fn default() -> Self {
        Self {
            last: Arc::default(),
            left: (AT_ONCE, None),
        }
    }
}

impl Reader {
    /// The window and its icon. Nothing if the message is broken or one too many.
    pub fn read(&mut self, message: &[u8], now: Instant) -> Option<(u32, Icon)> {
        let (left, counted) = self.left;
        let passed = counted.map_or(0.0, |counted| (now - counted).as_secs_f64());
        let left = (left + passed * EACH_SECOND).min(AT_ONCE);
        let is_allowed = left >= 1.0;
        self.left = (left - f64::from(u8::from(is_allowed)), Some(now));

        let ([a, b, c, d, has_icon], pictures) = message.split_first_chunk::<HEADER>()?;
        match has_icon {
            0 if pictures.is_empty() => {}
            // Later messages count on it, also if this one is too many.
            1 => self.last = read_pictures(pictures)?,
            _ => return None,
        }
        is_allowed.then(|| (u32::from_le_bytes([*a, *b, *c, *d]), self.last.clone()))
    }
}

fn read_pictures(mut message: &[u8]) -> Option<Icon> {
    let mut pictures = Vec::new();
    while !message.is_empty() {
        let (side, rest) = message.split_first_chunk()?;
        let side = u16::from_le_bytes(*side);
        if !(1..=LARGEST).contains(&side) || pictures.len() == SIDES.len() {
            return None;
        }
        let length = usize::from(side) * usize::from(side) * BYTES;
        let (pixels, rest) = rest.split_at_checked(length)?;
        let pixels = pixels.to_vec();
        pictures.push(Picture { side, pixels });
        message = rest;
    }
    Some(pictures.into())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn plain(side: u16, color: [u8; 4]) -> Picture {
        let pixels = color.repeat(usize::from(side) * usize::from(side));
        Picture::new((side.into(), side.into()), &pixels).unwrap()
    }

    fn sides(icon: &Icon) -> Vec<u16> {
        icon.iter().map(Picture::side).collect()
    }

    #[test]
    fn an_icon_comes_back_as_it_was_and_is_sent_once() {
        let (mut writer, mut reader) = (Writer::default(), Reader::default());
        let now = Instant::now();
        let icon = fit(&[plain(16, [1, 2, 3, 255]), plain(96, [9, 9, 9, 200])]);
        let other = fit(&[plain(24, [7; 4])]);
        let none = Icon::default();
        let all = [
            (1, &icon, true),
            (2, &icon, false),
            (1, &other, true),
            (70_000, &none, true),
            (3, &none, false),
            (4, &icon, true),
        ];
        for (window, icon, has_pictures) in all {
            let message = writer.write(window, icon);
            assert_eq!(message.len() > HEADER, has_pictures && !icon.is_empty());
            assert_eq!(reader.read(&message, now), Some((window, icon.clone())));
        }
    }

    #[test]
    fn broken_and_large_icons_are_refused() {
        let icon = fit(&[plain(96, [9, 9, 9, 200])]);
        assert_eq!(sides(&icon), SIDES);
        let good = Writer::default().write(5, &icon);
        let now = Instant::now();
        let read = |message: &[u8]| Reader::default().read(message, now);
        assert!(read(&good).is_some());
        for length in [0, 4, 6, 7, 8, good.len() - 1] {
            assert_eq!(read(&good[..length]), None, "{length}");
        }
        let picture = |side: u16| {
            let length = usize::from(side) * usize::from(side) * BYTES;
            [&side.to_le_bytes()[..], &vec![255; length]].concat()
        };
        let message = |rest: &[u8]| [&[5, 0, 0, 0, 1], rest].concat();
        assert!(read(&message(&picture(LARGEST))).is_some());
        assert_eq!(read(&message(&picture(0))), None);
        assert_eq!(read(&message(&picture(LARGEST + 1))), None);
        // It says that it is large, and nothing follows.
        assert_eq!(read(&message(&u16::MAX.to_le_bytes())), None);
        assert!(read(&message(&picture(1).repeat(SIDES.len()))).is_some());
        assert_eq!(read(&message(&picture(1).repeat(SIDES.len() + 1))), None);
        // It is neither new nor that of the message before.
        assert_eq!(read(&[5, 0, 0, 0, 2]), None);
        assert_eq!(read(&[5, 0, 0, 0, 0, 1]), None);
    }

    #[test]
    fn too_many_icons_are_left_out() {
        let (mut writer, mut reader) = (Writer::default(), Reader::default());
        let start = Instant::now();
        let icons = [[1; 4], [2; 4]].map(|color| fit(&[plain(16, color)]));
        let mut send = |number: usize, at: Instant| {
            let message = writer.write(1, &icons[number % 2]);
            reader.read(&message, at).map(|(_, icon)| icon)
        };
        let taken = (0..1000).filter(|number| send(*number, start).is_some());
        assert_eq!(taken.count(), AT_ONCE as usize);
        // After a while it goes on, and an icon that was left out is still known.
        let later = start + Duration::from_secs(1);
        assert_eq!(send(999, later), Some(icons[1].clone()));
    }

    #[test]
    fn only_smaller_sizes_are_made() {
        let from = |sides: &[u16]| {
            let pictures: Vec<_> = sides.iter().map(|side| plain(*side, [8; 4])).collect();
            fit(&pictures)
        };
        assert_eq!(sides(&from(&[256])), [16, 32, 48, 96]);
        assert_eq!(sides(&from(&[64])), [16, 32, 48, 64]);
        assert_eq!(sides(&from(&[24])), [16, 24]);
        assert_eq!(sides(&from(&[8])), [8]);
        assert!(from(&[]).is_empty());
        // One that is as large as it has to be stays as the app has drawn it.
        let icon = fit(&[plain(256, [8; 4]), plain(32, [5; 4])]);
        assert_eq!(icon[1], plain(32, [5; 4]));
        assert_eq!(icon[2], plain(48, [8; 4]));
    }

    #[test]
    fn a_smaller_picture_has_the_average_and_no_dark_edge() {
        let (red, clear) = ([0, 0, 255, 255], [0; 4]);
        let half = [red, clear].concat().repeat(2);
        let picture = Picture::new((2, 2), &half).unwrap().shrunk(1);
        assert_eq!(picture.pixels, [0, 0, 128, 128]);
        assert_eq!(picture.straight(), [0, 0, 255, 128]);
        // Three pixels become two, so the middle one belongs to both.
        let row = [[0, 0, 0, 255], [90, 90, 90, 255], [255; 4]].concat();
        let picture = Picture::new((3, 3), &row.repeat(3)).unwrap().shrunk(2);
        let blue: Vec<_> = picture.pixels.iter().step_by(4).copied().collect();
        assert_eq!(blue, [30, 200, 30, 200]);
    }

    #[test]
    fn colors_are_multiplied_with_the_opacity_and_back() {
        let mut pixels = [255, 100, 0, 128, 9, 9, 9, 0, 1, 2, 3, 255];
        multiply(&mut pixels);
        assert_eq!(pixels, [128, 50, 0, 128, 0, 0, 0, 0, 1, 2, 3, 255]);
        let picture = Picture::new((3, 1), &pixels).unwrap();
        // The other side may say that more shines than there is.
        let wrong = Picture::new((1, 1), &[255, 0, 0, 5]).unwrap();
        assert_eq!(wrong.straight(), [255, 0, 0, 5]);
        assert_eq!(picture.side(), 3);
        assert_eq!(picture.straight()[12..16], [255, 99, 0, 128]);
    }

    #[test]
    fn a_picture_that_is_no_square_goes_into_the_middle() {
        let wide = Picture::new((3, 1), &[7; 12]).unwrap();
        assert_eq!(wide.pixels, [[0; 12], [7; 12], [0; 12]].concat());
        let high = Picture::new((1, 3), &[7; 12]).unwrap();
        assert_eq!(high.pixels, [[0; 4], [7; 4], [0; 4]].concat().repeat(3));
        for (size, length) in [((0, 0), 0), ((2, 2), 12), ((70_000, 1), 280_000)] {
            assert_eq!(Picture::new(size, &vec![7; length]), None, "{size:?}");
        }
        assert_eq!(Picture::new((u32::MAX, u32::MAX), &[]), None);
        assert_eq!(Picture::new((1, 1), &[0; 4]), None, "nobody sees it");
    }
}
