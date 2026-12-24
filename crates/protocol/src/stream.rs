//! What a host and Roamer's own viewer say to each other, without RDP.
//!
//! [`lanes`](crate::lanes) carries it. Lane 0 has [`ToClient`] and [`ToHost`] as JSON.
//! The lanes [`SOUND`], [`CURSOR`] and [`CLIPBOARD`] have plain bytes. Every other lane
//! has the pictures of the window with that number. See [`Picture`].

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::message::Connection;

/// The name in [`Connection::backend`].
pub const BACKEND: &str = "stream";

/// Changes when an older viewer would not understand something.
pub const VERSION: u32 = 1;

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
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub desktop: (u16, u16),
    /// The keymap of the client's desktop, as XKB writes it.
    pub keymap: Option<String>,
    /// The number that Windows has for the layout of the keyboard, for a client without
    /// a keymap. 0 if it is not known.
    #[serde(default)]
    pub keyboard_layout: u32,
    /// The client's desktop draws title bars.
    pub frames: bool,
    /// The client can show H.264.
    pub video: bool,
    /// The monitors, the main one first. Empty if the viewer cannot put its windows where
    /// it wants.
    #[serde(default)]
    pub screens: Vec<Screen>,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// For each area the length of its data as u32, and the data: BGRA with multiplied
    /// alpha, after [`pack`], compressed with Zstandard.
    Exact = 0,
    /// H.264 of the whole window, of which only the areas count.
    Video = 1,
}

/// The header of a message with a picture. The data follows it.
///
/// ```text
/// kind u8, frame u32, width u16, height u16, number of areas u16, areas
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    pub kind: Kind,
    pub frame: u32,
    pub size: (u16, u16),
    pub areas: Vec<Area>,
}

const HEADER: usize = 11;

impl Picture {
    pub fn write(&self, data: &[u8]) -> Vec<u8> {
        let mut message = Vec::with_capacity(HEADER + 8 * self.areas.len() + data.len());
        message.push(self.kind as u8);
        message.extend(self.frame.to_le_bytes());
        let count = u16::try_from(self.areas.len()).unwrap_or(u16::MAX);
        for number in [self.size.0, self.size.1, count] {
            message.extend(number.to_le_bytes());
        }
        for number in self.areas.iter().take(count.into()).flatten() {
            message.extend(number.to_le_bytes());
        }
        message.extend(data);
        message
    }

    /// Returns also the data. Nothing if the message is broken.
    pub fn read(message: &[u8]) -> Option<(Self, &[u8])> {
        let (header, rest) = message.split_at_checked(HEADER)?;
        let short = |at: usize| u16::from_le_bytes([header[at], header[at + 1]]);
        let kind = match header[0] {
            0 => Kind::Exact,
            1 => Kind::Video,
            _ => return None,
        };
        let size = (short(5), short(7));
        let (areas, data) = rest.split_at_checked(usize::from(short(9)) * 8)?;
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
        let picture = Self {
            kind,
            frame: u32::from_le_bytes([header[1], header[2], header[3], header[4]]),
            size,
            areas,
        };
        picture
            .areas
            .iter()
            .all(is_inside)
            .then_some((picture, data))
    }
}

/// Neighbours are often alike, so this leaves mostly zeros. `width` is in pixels.
pub fn pack(pixels: &mut [u8], width: usize) {
    let stride = width * 4;
    for at in (stride..pixels.len()).rev() {
        pixels[at] ^= pixels[at - stride];
    }
}

pub fn unpack(pixels: &mut [u8], width: usize) {
    let stride = width * 4;
    for at in stride..pixels.len() {
        pixels[at] ^= pixels[at - stride];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_old_viewer_has_no_screens() {
        let old = r#"{"hello":{"desktop":[1,2],"keymap":null,"frames":true,"video":false}}"#;
        let ToHost::Hello(hello) = serde_json::from_str(old).unwrap() else {
            panic!("another message");
        };
        assert_eq!(hello.screens, []);
    }

    #[test]
    fn a_picture_comes_back_as_it_was() {
        let picture = Picture {
            kind: Kind::Video,
            frame: 70_000,
            size: (640, 480),
            areas: vec![[0, 0, 640, 128], [600, 470, 40, 10]],
        };
        let message = picture.write(b"data");
        assert_eq!(Picture::read(&message), Some((picture, &b"data"[..])));
        assert_eq!(Picture::read(&message[..20]), None);
    }

    #[test]
    fn an_area_outside_of_the_window_is_refused() {
        for area in [[1, 0, 640, 10], [0, 471, 10, 10], [0, 0, 0, 1], [65_535; 4]] {
            let picture = Picture {
                kind: Kind::Exact,
                frame: 1,
                size: (640, 480),
                areas: vec![area],
            };
            assert_eq!(Picture::read(&picture.write(b"")), None, "{area:?}");
        }
    }

    #[test]
    fn packing_is_undone() {
        let pixels: Vec<u8> = (0..200_u8).collect();
        let mut packed = pixels.clone();
        pack(&mut packed, 5);
        assert_ne!(packed, pixels);
        unpack(&mut packed, 5);
        assert_eq!(packed, pixels);
    }
}
