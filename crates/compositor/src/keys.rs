//! From the keys and layouts of Windows to those of Linux.

use ironrdp_server::KeyboardEvent;
use smithay::input::keyboard::{Keycode, XkbConfig};

/// XKB counts from 8 where Linux counts from 0.
const XKB_OFFSET: u32 = 8;

/// The key of a press or a release, and whether it is a press.
pub fn key(event: &KeyboardEvent) -> Option<(Keycode, bool)> {
    let (code, extended, extended1, pressed) = match *event {
        KeyboardEvent::Pressed {
            code,
            extended,
            extended1,
        } => (code, extended, extended1, true),
        KeyboardEvent::Released {
            code,
            extended,
            extended1,
        } => (code, extended, extended1, false),
        _ => return None,
    };
    let key = linux_key(code, extended, extended1)?;
    Some((Keycode::new(key + XKB_OFFSET), pressed))
}

/// The number that `linux/input-event-codes.h` has for a scancode.
fn linux_key(code: u8, extended: bool, extended1: bool) -> Option<u32> {
    if extended1 {
        return (code == 0x1D).then_some(119); // Pause
    }
    if !extended {
        return Some(match code {
            // Up to F10, Linux has kept the numbers of the PC keyboard.
            0x01..=0x53 => u32::from(code),
            0x54 => 99,                                  // SysRq
            0x56..=0x58 => u32::from(code),              // the 102nd key, F11 and F12
            0x59 => 117,                                 // = of the number pad
            0x64..=0x6E => u32::from(code) - 0x64 + 183, // F13 to F23
            0x70 => 93,                                  // Katakana/Hiragana
            0x73 => 89,                                  // Ro
            0x76 => 194,                                 // F24
            0x79 => 92,                                  // Henkan
            0x7B => 94,                                  // Muhenkan
            0x7D => 124,                                 // Yen
            0x7E => 121,                                 // , of the number pad
            0xF1 => 123,                                 // Hanja
            0xF2 => 122,                                 // Hangul
            _ => return None,
        });
    }
    Some(match code {
        0x10 => 165, // previous track
        0x19 => 163, // next track
        0x1C => 96,  // Enter of the number pad
        0x1D => 97,  // right Ctrl
        0x20 => 113, // mute
        0x21 => 140, // calculator
        0x22 => 164, // play and pause
        0x24 => 166, // stop
        0x2E => 114, // quieter
        0x30 => 115, // louder
        0x32 => 172, // home page
        0x35 => 98,  // / of the number pad
        0x37 => 99,  // Print Screen
        0x38 => 100, // right Alt
        0x46 => 119, // Break
        0x47 => 102, // Home
        0x48 => 103, // Up
        0x49 => 104, // Page Up
        0x4B => 105, // Left
        0x4D => 106, // Right
        0x4F => 107, // End
        0x50 => 108, // Down
        0x51 => 109, // Page Down
        0x52 => 110, // Insert
        0x53 => 111, // Delete
        0x5B => 125, // left Super
        0x5C => 126, // right Super
        0x5D => 127, // Menu
        0x5F => 142, // sleep
        0x65 => 217, // search
        0x66 => 156, // bookmarks
        0x67 => 173, // refresh
        0x68 => 128, // stop loading
        0x69 => 159, // forward
        0x6A => 158, // back
        0x6B => 157, // my computer
        0x6C => 155, // mail
        0x6D => 226, // media
        _ => return None,
    })
}

/// The XKB layout and variant for a keyboard layout number of Windows.
pub fn layout(number: u32) -> XkbConfig<'static> {
    // The number of the exact layout first, then its language alone.
    let (layout, variant) = match number {
        0x0001_0409 => ("us", "dvorak"),
        0x0002_0409 => ("us", "intl"),
        0x0003_0409 => ("us", "dvorak-l"),
        0x0004_0409 => ("us", "dvorak-r"),
        0x0001_0407 => ("de", "T3"),
        0x0001_040A => ("es", "nodeadkeys"),
        0x0001_0415 => ("pl", "qwertz"),
        0x0001_0405 => ("cz", "qwerty"),
        0x0001_041B => ("sk", "qwerty"),
        0x0001_041F => ("tr", "f"),
        0x0001_0419 => ("ru", "typewriter"),
        0x0001_080C => ("be", ""),
        0x0001_1009 => ("ca", "multix"),
        _ => match number & 0xFFFF {
            0x0401 => ("ara", ""),
            0x0402 => ("bg", ""),
            0x0405 => ("cz", ""),
            0x0406 => ("dk", ""),
            0x0407 | 0x0C07 | 0x1007 => ("de", ""),
            0x0408 => ("gr", ""),
            0x0809 => ("gb", ""),
            0x1009 | 0x0C0C => ("ca", ""),
            0x040A => ("es", ""),
            0x080A => ("latam", ""),
            0x040B => ("fi", ""),
            0x040C => ("fr", ""),
            0x080C | 0x0813 => ("be", ""),
            0x100C => ("ch", "fr"),
            0x040D => ("il", ""),
            0x040E => ("hu", ""),
            0x040F => ("is", ""),
            0x0410 => ("it", ""),
            0x0411 => ("jp", ""),
            0x0412 => ("kr", ""),
            0x0414 => ("no", ""),
            0x0415 => ("pl", ""),
            0x0416 => ("br", ""),
            0x0816 => ("pt", ""),
            0x0418 => ("ro", ""),
            0x0419 => ("ru", ""),
            0x041A => ("hr", ""),
            0x041B => ("sk", ""),
            0x041D => ("se", ""),
            0x041E => ("th", ""),
            0x041F => ("tr", ""),
            0x0422 => ("ua", ""),
            0x0423 => ("by", ""),
            0x0424 => ("si", ""),
            0x0425 => ("ee", ""),
            0x0426 => ("lv", ""),
            0x0427 => ("lt", ""),
            0x042A => ("vn", ""),
            0x0807 => ("ch", ""),
            0x081A | 0x0C1A => ("rs", ""),
            _ => ("us", ""),
        },
    };
    XkbConfig {
        layout,
        variant,
        ..XkbConfig::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_keep_their_place() {
        assert_eq!(linux_key(0x1E, false, false), Some(30), "A");
        assert_eq!(linux_key(0x48, true, false), Some(103), "Up");
        assert_eq!(
            linux_key(0x48, false, false),
            Some(72),
            "8 of the number pad"
        );
        assert_eq!(linux_key(0x6E, false, false), Some(193), "F23");
        assert_eq!(linux_key(0x1D, false, true), Some(119), "Pause");
        assert_eq!(linux_key(0xFF, true, false), None);
    }

    #[test]
    fn an_unknown_layout_falls_back_to_its_language() {
        assert_eq!(layout(0x0407).layout, "de");
        assert_eq!(layout(0x0009_0407).layout, "de");
        assert_eq!(layout(0x0002_0409).variant, "intl");
        assert_eq!(layout(0xDEAD).layout, "us");
    }
}
