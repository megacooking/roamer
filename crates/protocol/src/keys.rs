//! The numbers that the keys of a PC have in Windows and in Linux.
//!
//! Windows has scancodes, and some of them are "extended". Linux has the numbers of
//! `linux/input-event-codes.h`, which [`stream`](crate::stream) uses.

/// A key as Windows has it: its scancode, and whether that is extended.
pub type Scancode = (u8, bool);

/// Where Linux has not kept the scancode.
const DIFFERENT: [(Scancode, u32); 63] = [
    ((0x54, false), 99),  // SysRq
    ((0x59, false), 117), // = of the number pad
    ((0x64, false), 183), // F13
    ((0x65, false), 184),
    ((0x66, false), 185),
    ((0x67, false), 186),
    ((0x68, false), 187),
    ((0x69, false), 188),
    ((0x6A, false), 189),
    ((0x6B, false), 190),
    ((0x6C, false), 191),
    ((0x6D, false), 192),
    ((0x6E, false), 193), // F23
    ((0x76, false), 194), // F24
    ((0x70, false), 93),  // Katakana and Hiragana
    ((0x73, false), 89),  // Ro
    ((0x79, false), 92),  // Henkan
    ((0x7B, false), 94),  // Muhenkan
    ((0x7D, false), 124), // Yen
    ((0x7E, false), 121), // , of the number pad
    ((0xF1, false), 123), // Hanja
    ((0xF2, false), 122), // Hangul
    ((0x10, true), 165),  // the track before
    ((0x19, true), 163),  // the next track
    ((0x1C, true), 96),   // Enter of the number pad
    ((0x1D, true), 97),   // right Ctrl
    ((0x20, true), 113),  // silence
    ((0x21, true), 140),  // calculator
    ((0x22, true), 164),  // play and pause
    ((0x24, true), 166),  // stop
    ((0x2E, true), 114),  // quieter
    ((0x30, true), 115),  // louder
    ((0x32, true), 172),  // home page
    ((0x35, true), 98),   // / of the number pad
    ((0x37, true), 99),   // Print Screen
    ((0x38, true), 100),  // right Alt
    ((0x46, true), 119),  // Break
    ((0x47, true), 102),  // Home
    ((0x48, true), 103),  // Up
    ((0x49, true), 104),  // Page Up
    ((0x4B, true), 105),  // Left
    ((0x4D, true), 106),  // Right
    ((0x4F, true), 107),  // End
    ((0x50, true), 108),  // Down
    ((0x51, true), 109),  // Page Down
    ((0x52, true), 110),  // Insert
    ((0x53, true), 111),  // Delete
    ((0x5B, true), 125),  // left Super
    ((0x5C, true), 126),  // right Super
    ((0x5D, true), 127),  // Menu
    ((0x5F, true), 142),  // sleep
    ((0x65, true), 217),  // search
    ((0x66, true), 156),  // bookmarks
    ((0x67, true), 173),  // load again
    ((0x68, true), 128),  // stop loading
    ((0x69, true), 159),  // forward
    ((0x6A, true), 158),  // back
    ((0x6B, true), 157),  // my computer
    ((0x6C, true), 155),  // mail
    ((0x6D, true), 226),  // media
    ((0x63, true), 143),  // wake up
    ((0x5E, true), 116),  // power
    ((0x3B, true), 138),  // help
];

/// Up to F12, but not SysRq, Linux has kept the scancodes of the PC keyboard.
fn is_same(code: u32) -> bool {
    matches!(code, 0x01..=0x53 | 0x56..=0x58)
}

pub fn to_linux(code: Scancode) -> Option<u32> {
    let different = DIFFERENT.iter().find(|(scancode, _)| *scancode == code);
    let same = || (!code.1 && is_same(code.0.into())).then_some(code.0.into());
    different.map(|(_, linux)| *linux).or_else(same)
}

pub fn from_linux(code: u32) -> Option<Scancode> {
    if is_same(code) {
        return Some((u8::try_from(code).ok()?, false));
    }
    // Of the two for Print Screen, Windows apps know the extended one.
    let mut found = DIFFERENT.iter().rev().filter(|(_, linux)| *linux == code);
    found.next().map(|(scancode, _)| *scancode)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_the_same_on_both_systems() {
        for (windows, linux, name) in [
            ((0x1E, false), 30, "A"),
            ((0x48, true), 103, "Up"),
            ((0x48, false), 72, "8 of the number pad"),
            ((0x6E, false), 193, "F23"),
            ((0x58, false), 88, "F12"),
            ((0x37, true), 99, "Print Screen"),
        ] {
            assert_eq!(to_linux(windows), Some(linux), "{name}");
            assert_eq!(from_linux(linux), Some(windows), "{name}");
        }
        assert_eq!(to_linux((0xFF, true)), None);
        assert_eq!(from_linux(0x54), None);
        assert_eq!(from_linux(300), None);
    }

    #[test]
    fn every_key_comes_back() {
        for (windows, linux) in DIFFERENT {
            let back = from_linux(linux).unwrap();
            assert!(back == windows || linux == 99, "{windows:?}");
        }
    }
}
