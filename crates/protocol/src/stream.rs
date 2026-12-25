//! What a host and Roamer's own viewer say to each other, without RDP.
//!
//! [`lanes`](crate::lanes) carries it. Lane 0 has [`ToClient`] and [`ToHost`] as JSON.
//! The lanes [`SOUND`], [`CURSOR`], [`CLIPBOARD`] and [`ICON`] have plain bytes. Every other lane
//! has the pictures of the window with that number. See [`Picture`].

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{message::Connection, video::Codec};

/// The name in [`Connection::backend`].
pub const BACKEND: &str = "stream";

/// Changes when an older viewer would not understand something.
pub const VERSION: u32 = 5;

/// A viewer writes this line to its standard error output with its first picture.
pub const SHOWN: &str = "shown";

/// The first byte that a compositor gets. RDP begins with another one.
pub const HELLO: u8 = b'R';

pub const CONTROL: u32 = crate::lanes::FIRST_LANE;
/// Only from the host: signed 16 bits, two channels, [`SOUND_RATE`].
pub const SOUND: u32 = u32::MAX;
pub const SOUND_RATE: u32 = 44_100;
/// Only from the host: the width, the height, and the x and y of the tip as u16, and
/// the pixels as BGRA from the bottom up. A size of 0 hides the pointer, and an empty
/// message asks for the client's own arrow.
pub const CURSOR: u32 = u32::MAX - 1;
/// The answer to `Paste`: one byte that is 1 if there is something, and the data.
pub const CLIPBOARD: u32 = u32::MAX - 2;
/// Only from the host: the icon of a window, as in [`icon`](crate::icon). It can come before
/// its window.
pub const ICON: u32 = crate::lanes::LAST_LANE;

/// A GPU encodes and decodes only a few videos at a time, so the CPU does those with fewer
/// pixels. It decodes one in less than 2 ms.
pub const SMALLEST_FOR_GPU: i32 = 640 * 480;

/// How the frame looks that shows where a dragged window would go. Blue comes first.
pub const FRAME_COLOR: [u8; 4] = [0xE9, 0xAE, 0x3D, 0xFF];
pub const FRAME_WIDTH: i32 = 5;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Details {
    pub version: u32,
    /// The host has a better way, so this is only for users who ask for it.
    #[serde(default)]
    pub on_request: bool,
}

impl Details {
    pub fn into_connection(self) -> Connection {
        Connection {
            backend: BACKEND.to_owned(),
            details: serde_json::to_value(self).unwrap_or(Value::Null),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Normal,
    Maximized,
    Fullscreen,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Edge {
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

/// What can be on the clipboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Content {
    /// UTF-8.
    Text,
    /// UTF-8.
    Html,
    /// PNG. From the client also BMP.
    Image,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Window {
    pub id: u32,
    pub owner: Option<u32>,
    /// A menu or a tooltip.
    pub popup: bool,
    /// The app wants a title bar.
    pub framed: bool,
    /// Where its contents are for the host. Only the way from a popup to its owner
    /// matters, unless the host has said [`ToClient::Places`].
    pub place: (i32, i32),
    pub title: String,
    pub mode: Mode,
    pub minimized: bool,
    /// 0 for no limit.
    pub min: (i32, i32),
    pub max: (i32, i32),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToClient {
    /// A window is new or has changed.
    Window(Window),
    Gone(u32),
    /// The app wants the desktop to drag the window.
    Move(u32),
    Resize(u32, Edge),
    /// A game in this window has taken the pointer. Without a window, none has it.
    Lock(Option<u32>),
    /// An app has copied something.
    Copied(Vec<Content>),
    /// An app pastes what the client has.
    Paste(Content),
    /// From here on the host decides where all windows are, and moves and snaps them. It
    /// says so before the first window, and only to a viewer with [`Hello::screens`].
    /// All places count from the top left of these screens. Without this, a viewer never
    /// sends `Grab`, `Pointer`, `Placed`, `Frame` or `Screens`.
    Places,
    /// The user drags this window, and here in it is the pointer. The viewer lets it
    /// follow the pointer while the left button is down, because that is faster than to
    /// wait for the host. The host says where it is once this is over.
    Held(Option<(u32, i32, i32)>),
    /// The dragged window would go to this area: x, y, width and height.
    Preview(Option<[i32; 4]>),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToHost {
    /// The first message.
    Hello(Hello),
    /// The numbers of `linux/input-event-codes.h`.
    Key(u32, bool),
    Locks {
        caps: bool,
        num: bool,
        /// Which of the layouts in the keymap is in use.
        layout: u32,
    },
    /// The user has changed the layout. See [`Hello::keyboard_layout`].
    KeyboardLayout(u32),
    /// Where the pointer is in a window.
    Point(u32, f64, f64),
    /// How far the mouse has moved, while a game has the pointer.
    Push(f64, f64),
    /// Also with the numbers of `linux/input-event-codes.h`.
    Button(u32, bool),
    /// 120 for one step of a wheel.
    Wheel {
        down: i32,
        right: i32,
    },
    Focus(Option<u32>),
    Size(Size),
    Minimized(u32, bool),
    Close(u32),
    Shown(Shown),
    /// So many bytes of sound have come. Without this, they would pile up on a slow way.
    Heard(u32),
    /// The user has copied something, or the viewer has lost what it had.
    Copied(Vec<Content>),
    /// The client pastes what an app has.
    Paste(Content),
    /// The left button went down on the title bar that the client's desktop draws, here in
    /// the window.
    Grab(u32, f64, f64),
    /// Where the pointer is on the screens. Instead of `Point`, for a window that is held.
    Pointer(i32, i32),
    /// The client's desktop has moved a window. The host had it at `from`.
    Placed {
        window: u32,
        from: (i32, i32),
        at: (i32, i32),
    },
    /// How far the frame that the client's desktop draws reaches beyond the contents of a
    /// window: left, top, right and bottom.
    Frame(u32, [i32; 4]),
    /// They have changed. See [`Hello::screens`].
    Screens(Vec<Screen>),
    /// The viewer cannot go on with a video of this window, so all of them have to begin
    /// again. If it could not even begin, `cannot` is a codec that it never wants again.
    Renew {
        window: u32,
        cannot: Option<Codec>,
    },
    /// The window is now on a screen with another rate than [`Hello::refresh`], or than the
    /// last one. The number is as there.
    Refresh(u32, u32),
    /// A picture of this window was not shown, because newer ones had come already.
    LeftOut(u32),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub desktop: (u16, u16),
    /// How often the fastest screen shows a new picture, in thousandths of a Hz. It counts for
    /// each window until there is a [`ToHost::Refresh`]. See [`crate::rate`].
    pub refresh: u32,
    /// The keymap of the client's desktop, as XKB writes it.
    pub keymap: Option<String>,
    /// The number that Windows has for the layout of the keyboard, for a client without
    /// a keymap. 0 if it is not known.
    #[serde(default)]
    pub keyboard_layout: u32,
    /// The client's desktop draws title bars.
    pub frames: bool,
    /// The monitors, the main one first. Empty if the viewer cannot put its windows where
    /// it wants.
    #[serde(default)]
    pub screens: Vec<Screen>,
    /// What the viewer has decoded as a test. H.264 always works, so it may be missing.
    #[serde(default)]
    pub decoders: Vec<Decodes>,
}

/// The viewer can decode this codec.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decodes {
    pub codec: Codec,
    /// The graphics card does it, and not the CPU.
    pub on_gpu: bool,
    /// It is known to be as smooth as H.264 there. Otherwise the host takes it only if its
    /// owner has chosen it.
    pub is_smooth: bool,
}

/// A monitor of the client. The areas are x, y, width and height.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Screen {
    pub area: [i32; 4],
    /// What the panels leave free.
    pub room: [i32; 4],
}

/// The client's desktop wants a window like this.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Size {
    pub window: u32,
    pub size: (i32, i32),
    pub mode: Mode,
    /// It is snapped to an edge of the screen, and gets its own size back later.
    pub snapped: bool,
}

/// The client has shown a picture. With the times the host knows how long the way is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shown {
    pub frame: u32,
    /// How long it lay there, and how long it then took, in microseconds.
    pub waited: u32,
    pub took: u32,
}

/// A part of a window: x, y, width and height.
pub type Area = [u16; 4];

/// Decoders take no larger pictures. A larger window is more than one video.
const LARGEST_VIDEO: (u16, u16) = (4096, 2304);
/// Encoders of GPUs take no smaller pictures.
const SMALLEST_VIDEO: u16 = 192;
/// Within such a step, a window can change its size and keep its videos.
const STEP: u16 = 64;

/// See [`Picture`].
pub const CALM: Duration = Duration::from_millis(50);
/// Longer than a picture of a game takes.
const HURRY: Duration = Duration::from_millis(20);
/// See [`Picture`].
pub const REPEATS: u32 = 2;

/// How often the host sends the last areas again if its encoders hold back so many
/// pictures, and how long it waits before the next time.
#[must_use]
pub fn repeats(held: usize) -> (usize, Duration) {
    // Each one brings out a picture that is waited for.
    let pause = if held == 0 { CALM } else { HURRY };
    (REPEATS as usize + held, pause)
}

/// The part of a window that each of its videos shows.
pub fn parts((width, height): (u16, u16)) -> Vec<Area> {
    let split = |length: u16, most: u16| {
        let starts = (0..length).step_by(most.into());
        starts.map(move |start| (start, most.min(length - start)))
    };
    let rows = split(height, LARGEST_VIDEO.1);
    rows.flat_map(|(y, height)| {
        split(width, LARGEST_VIDEO.0).map(move |(x, width)| [x, y, width, height])
    })
    .collect()
}

/// The size of the video that shows such a part. What is beyond the part means nothing.
pub fn video_size([_, _, width, height]: Area) -> (u16, u16) {
    let length = |it: u16| it.next_multiple_of(STEP).max(SMALLEST_VIDEO);
    (length(width), length(height))
}

/// The header of a message with a picture.
///
/// ```text
/// frame u32, width u16, height u16, number of areas u16, areas, and for each video its
/// codec u8, 1 as u8 if it begins, the length of its data as u32, and the data
/// ```
///
/// There is one [`Video`] for each of the [`parts`] of the window. If something shines
/// through in one of the areas, as many follow whose brightness is the opacity. Otherwise
/// all areas are opaque. The colors are multiplied with the opacity. Without data, a video
/// has no new picture, because none of the areas is in its part.
///
/// Some decoders give a picture only when they get the next one or two. So whenever a
/// window has stood still for [`CALM`], the host sends its last areas again, but not more
/// than [`REPEATS`] times.
///
/// With B-frames, the encoder of the host also gives a picture later. Until then the
/// videos have no data, and then the areas are those of all pictures that are on the way.
/// See [`repeats`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    pub frame: u32,
    pub size: (u16, u16),
    /// What is new. The rest of each video does not count.
    pub areas: Vec<Area>,
}

/// One picture of a video. See [`Picture`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Video<D> {
    /// Each video has its own. The CPU of the host may make small ones, and only H.264.
    pub codec: Codec,
    /// It is the first of a new encoder, so a new decoder has to begin with it.
    pub begins: bool,
    /// Empty if there is no new picture.
    pub data: D,
}

const HEADER: usize = 10;
const VIDEO_HEADER: usize = 6;

/// The number of a codec in a message.
const CODECS: [(u8, Codec); 3] = [(1, Codec::H264), (2, Codec::Hevc), (3, Codec::Av1)];

impl Video<Vec<u8>> {
    fn write(&self, message: &mut Vec<u8>) {
        let number = CODECS.iter().find(|(_, codec)| *codec == self.codec);
        message.push(number.expect("each has one").0);
        message.push(self.begins.into());
        let length = u32::try_from(self.data.len()).expect("a picture is not that large");
        message.extend(length.to_le_bytes());
        message.extend(&self.data);
    }
}

impl<'a> Video<&'a [u8]> {
    /// Returns also what follows.
    fn read(message: &'a [u8]) -> Option<(Self, &'a [u8])> {
        let ([codec, begins, length @ ..], rest) = message.split_first_chunk::<VIDEO_HEADER>()?;
        let codec = CODECS.iter().find(|(number, _)| number == codec)?.1;
        let begins = match begins {
            0 => false,
            1 => true,
            _ => return None,
        };
        let length = usize::try_from(u32::from_le_bytes(*length)).ok()?;
        let (data, rest) = rest.split_at_checked(length)?;
        let video = Self {
            codec,
            begins,
            data,
        };
        Some((video, rest))
    }
}

impl Picture {
    pub fn write(&self, videos: &[Video<Vec<u8>>]) -> Vec<u8> {
        let data = videos.iter().map(|video| VIDEO_HEADER + video.data.len());
        let data: usize = data.sum();
        let mut message = Vec::with_capacity(HEADER + 8 * self.areas.len() + data);
        message.extend(self.frame.to_le_bytes());
        let count = u16::try_from(self.areas.len()).unwrap_or(u16::MAX);
        for number in [self.size.0, self.size.1, count] {
            message.extend(number.to_le_bytes());
        }
        for number in self.areas.iter().take(count.into()).flatten() {
            message.extend(number.to_le_bytes());
        }
        for video in videos {
            video.write(&mut message);
        }
        message
    }

    /// Returns also the videos. Nothing if the message is broken.
    pub fn read(message: &[u8]) -> Option<(Self, Vec<Video<&[u8]>>)> {
        let (header, rest) = message.split_at_checked(HEADER)?;
        let short = |at: usize| u16::from_le_bytes([header[at], header[at + 1]]);
        let size = (short(4), short(6));
        let (areas, mut data) = rest.split_at_checked(usize::from(short(8)) * 8)?;
        let area = |it: &[u8; 8]| -> Area {
            [0, 2, 4, 6].map(|at| u16::from_le_bytes([it[at], it[at + 1]]))
        };
        let areas: Vec<_> = areas.as_chunks().0.iter().map(area).collect();
        let is_inside = |[x, y, width, height]: &Area| {
            let fits = |at: u16, length: u16, all: u16| {
                length > 0 && u32::from(at) + u32::from(length) <= u32::from(all)
            };
            fits(*x, *width, size.0) && fits(*y, *height, size.1)
        };
        let mut videos = Vec::new();
        while !data.is_empty() {
            let (video, rest) = Video::read(data)?;
            videos.push(video);
            data = rest;
        }
        let parts = parts(size).len();
        let is_whole = [parts, 2 * parts].contains(&videos.len());
        let picture = Self {
            frame: u32::from_le_bytes([header[0], header[1], header[2], header[3]]),
            size,
            areas,
        };
        (is_whole && picture.areas.iter().all(is_inside)).then_some((picture, videos))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_old_viewer_has_no_screens() {
        let old = r#"{"hello":{"desktop":[1,2],"refresh":60000,"keymap":null,"frames":true,"video":false}}"#;
        let ToHost::Hello(hello) = serde_json::from_str(old).unwrap() else {
            panic!("another message");
        };
        assert_eq!((hello.screens, hello.decoders), (Vec::new(), Vec::new()));
    }

    fn video(codec: Codec, begins: bool, data: &[u8]) -> Video<Vec<u8>> {
        let data = data.to_vec();
        Video {
            codec,
            begins,
            data,
        }
    }

    #[test]
    fn a_picture_comes_back_as_it_was() {
        let picture = Picture {
            frame: 70_000,
            size: (640, 480),
            areas: vec![[0, 0, 640, 128], [600, 470, 40, 10]],
        };
        for codec in Codec::ALL {
            let videos = [
                video(codec, true, b"colors"),
                video(Codec::H264, false, b"opacity"),
            ];
            let message = picture.write(&videos);
            let (read, of_message) = Picture::read(&message).unwrap();
            assert_eq!(read, picture);
            let of_message = of_message
                .iter()
                .map(|it| video(it.codec, it.begins, it.data));
            assert!(of_message.eq(videos));
            for broken in [&message[..20], &message[..message.len() - 1]] {
                assert_eq!(Picture::read(broken), None);
            }
            // An unknown codec, and something else than yes or no.
            for (at, wrong) in [(26, 9), (27, 2)] {
                let mut message = message.clone();
                message[at] = wrong;
                assert_eq!(Picture::read(&message), None, "{at}");
            }
        }
        for count in [0, 3] {
            let videos = vec![video(Codec::H264, false, b""); count];
            assert_eq!(Picture::read(&picture.write(&videos)), None, "{count}");
        }
    }

    #[test]
    fn an_area_outside_of_the_window_is_refused() {
        for area in [[1, 0, 640, 10], [0, 471, 10, 10], [0, 0, 0, 1], [65_535; 4]] {
            let picture = Picture {
                frame: 1,
                size: (640, 480),
                areas: vec![area],
            };
            let videos = [video(Codec::H264, true, &[1])];
            assert_eq!(Picture::read(&picture.write(&videos)), None, "{area:?}");
        }
    }

    #[test]
    fn every_window_fits_into_videos() {
        assert_eq!(parts((1920, 1080)), [[0, 0, 1920, 1080]]);
        assert_eq!(video_size([0, 0, 1920, 1080]), (1920, 1088));
        assert_eq!(video_size([0, 0, 1, 1]), (192, 192));
        let large = parts((5120, 2880));
        let sizes = [
            [0, 0, 4096, 2304],
            [4096, 0, 1024, 2304],
            [0, 2304, 4096, 576],
            [4096, 2304, 1024, 576],
        ];
        assert_eq!(large, sizes);
        assert_eq!(video_size(large[0]), (4096, 2304));
    }
}
