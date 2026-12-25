//! The picture of the pointer, and the games that take it.

#![expect(unsafe_code, reason = "Windows has a C interface")]

use std::{ptr::null_mut, slice};

use windows::Win32::{
    Foundation::RECT,
    Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection,
        DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, GetObjectW, SelectObject,
    },
    UI::WindowsAndMessaging::{
        CURSOR_SHOWING, CURSORINFO, DI_NORMAL, DrawIconEx, GetClipCursor, GetCursorInfo,
        GetIconInfo, HCURSOR, HICON, ICONINFO, IDC_ARROW, IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE,
        IDC_SIZEWE, LoadCursorW,
    },
};

use crate::window::screen;

/// The largest that is sent.
const LARGEST: i32 = 256;

/// Looks at the pointer, and remembers the last one.
#[derive(Default)]
pub struct Cursor {
    last: Option<(isize, bool)>,
}

/// What Windows shows now.
fn current() -> Option<(HCURSOR, bool)> {
    let mut info = CURSORINFO {
        cbSize: size_of::<CURSORINFO>() as u32,
        ..CURSORINFO::default()
    };
    // SAFETY: the structure is as large as it says.
    unsafe { GetCursorInfo(&mut info) }.ok()?;
    let is_shown = info.flags == CURSOR_SHOWING && !info.hCursor.is_invalid();
    Some((info.hCursor, is_shown))
}

/// Whether a game has hidden the pointer and keeps it in its window.
pub fn is_taken() -> bool {
    let mut area = RECT::default();
    // SAFETY: the rectangle is written here.
    let asked = unsafe { GetClipCursor(&mut area) };
    let screen = screen();
    let is_held = area.right - area.left < screen.width || area.bottom - area.top < screen.height;
    asked.is_ok() && is_held && current().is_some_and(|(_, is_shown)| !is_shown)
}

/// Whether the pointer shows that a drag changes the size of a window.
pub fn is_for_size() -> bool {
    let all = [IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE];
    // SAFETY: they are Windows' own.
    let mut all = all.into_iter().map(|it| unsafe { LoadCursorW(None, it) });
    current().is_some_and(|(cursor, _)| all.any(|it| it.is_ok_and(|it| it == cursor)))
}

impl Cursor {
    /// The message for [`CURSOR`](roamer_protocol::stream::CURSOR), if something has
    /// changed.
    pub fn next(&mut self) -> Option<Vec<u8>> {
        let (cursor, is_shown) = current()?;
        let now = (cursor.0 as isize, is_shown);
        if self.last.replace(now) == Some(now) {
            return None;
        }
        if !is_shown {
            return Some(vec![0; 8]);
        }
        // SAFETY: it is one of Windows' own.
        let arrow = unsafe { LoadCursorW(None, IDC_ARROW) };
        if arrow.is_ok_and(|arrow| arrow == cursor) {
            // The client has an arrow, too.
            return Some(Vec::new());
        }
        Some(draw(cursor).unwrap_or_default())
    }
}

/// What an icon or a pointer looks like.
pub struct Drawn {
    pub size: (u32, u32),
    tip: (u32, u32),
    /// From the bottom to the top. The colors are multiplied with the opacity.
    pub pixels: Vec<u8>,
}

/// The size, the tip, and the pixels.
fn draw(cursor: HCURSOR) -> Option<Vec<u8>> {
    let Drawn { size, tip, pixels } = drawn(HICON(cursor.0))?;
    let mut message = Vec::with_capacity(8 + pixels.len());
    for number in [size.0, size.1, tip.0, tip.1] {
        message.extend((number as u16).to_le_bytes());
    }
    message.extend(pixels);
    Some(message)
}

pub fn drawn(icon: HICON) -> Option<Drawn> {
    let mut info = ICONINFO::default();
    // SAFETY: the structures are as large as they say. The app may delete it at any
    // time, and then these fail. All that is made here is deleted.
    unsafe {
        GetIconInfo(icon, &mut info).ok()?;
        let mut mask = BITMAP::default();
        let size = size_of::<BITMAP>() as i32;
        let into = Some((&raw mut mask).cast());
        let asked = GetObjectW(info.hbmMask.into(), size, into);
        let has_color = !info.hbmColor.is_invalid();
        let _ = DeleteObject(info.hbmMask.into());
        let _ = DeleteObject(info.hbmColor.into());
        // Without colors, there are two masks, one above the other.
        let (width, height) = (mask.bmWidth, mask.bmHeight / if has_color { 1 } else { 2 });
        if asked == 0 || !(1..=LARGEST).contains(&width) || !(1..=LARGEST).contains(&height) {
            return None;
        }
        // Windows does not say how much shines through, so it is drawn on two grounds.
        let on_black = draw_on(icon, (width, height), 0)?;
        let on_white = draw_on(icon, (width, height), 255)?;
        Some(Drawn {
            size: (width as u32, height as u32),
            tip: (info.xHotspot, info.yHotspot),
            pixels: blend(&on_black, &on_white),
        })
    }
}

/// The more the ground makes a difference, the less is there.
fn blend(on_black: &[u8], on_white: &[u8]) -> Vec<u8> {
    let pairs = on_black
        .as_chunks::<4>()
        .0
        .iter()
        .zip(on_white.as_chunks::<4>().0);
    let pixels = pairs.flat_map(|(black, white)| {
        // Pointers for text swap the colors below them. They become black.
        let is_swap = black[1] > white[1];
        let alpha = match is_swap {
            true => 255,
            false => 255 - (white[1] - black[1]),
        };
        let color = |at: usize| if is_swap { 0 } else { black[at].min(alpha) };
        [color(0), color(1), color(2), alpha]
    });
    pixels.collect()
}

/// # Safety
///
/// `icon` must be an icon or a pointer, or have been one.
unsafe fn draw_on(icon: HICON, (width, height): (i32, i32), ground: u8) -> Option<Vec<u8>> {
    let header = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: width,
        biHeight: height,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        ..BITMAPINFOHEADER::default()
    };
    let info = BITMAPINFO {
        bmiHeader: header,
        ..BITMAPINFO::default()
    };
    let mut pixels = null_mut();
    // SAFETY: the bitmap has so many pixels until it is deleted.
    unsafe {
        let bitmap = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut pixels, None, 0).ok()?;
        let count = width as usize * height as usize * 4;
        let pixels = slice::from_raw_parts_mut(pixels.cast::<u8>(), count);
        pixels.fill(ground);
        let context = CreateCompatibleDC(None);
        let before = SelectObject(context, bitmap.into());
        let drawn = DrawIconEx(context, 0, 0, icon, width, height, 0, None, DI_NORMAL);
        let _ = GdiFlush();
        let copy = pixels.to_vec();
        SelectObject(context, before);
        let _ = DeleteDC(context);
        let _ = DeleteObject(bitmap.into());
        drawn.ok().map(|()| copy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_shines_through_is_found_out() {
        let red = [0, 0, 255, 0];
        let nothing = ([0, 0, 0, 0], [255, 255, 255, 0]);
        // Half black, as in a shadow.
        let half = ([0, 0, 0, 0], [128, 128, 128, 0]);
        let black = [red, nothing.0, half.0].concat();
        let white = [red, nothing.1, half.1].concat();
        let drawn = blend(&black, &white);
        assert_eq!(drawn, [0, 0, 255, 255, 0, 0, 0, 0, 0, 0, 0, 127]);
        // A pointer for text.
        assert_eq!(blend(&[255; 4], &[0; 4]), [0, 0, 0, 255]);
    }
}
