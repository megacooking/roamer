//! From the keys and layouts of an RDP client to those of Linux.

use ironrdp_server::KeyboardEvent;
use roamer_protocol::keys::to_linux;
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
    let key = match extended1 {
        true => (code == 0x1D).then_some(119)?, // Pause
        false => to_linux((code, extended))?,
    };
    Some((Keycode::new(key + XKB_OFFSET), pressed))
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
    fn pause_is_a_key_of_its_own() {
        let press = |code, extended1| KeyboardEvent::Pressed {
            code,
            extended: false,
            extended1,
        };
        assert_eq!(key(&press(0x1D, true)), Some((Keycode::new(127), true)));
        assert_eq!(key(&press(0x1D, false)), Some((Keycode::new(37), true)));
        assert_eq!(key(&press(0x1E, true)), None);
    }

    #[test]
    fn an_unknown_layout_falls_back_to_its_language() {
        assert_eq!(layout(0x0407).layout, "de");
        assert_eq!(layout(0x0009_0407).layout, "de");
        assert_eq!(layout(0x0002_0409).variant, "intl");
        assert_eq!(layout(0xDEAD).layout, "us");
    }
}
