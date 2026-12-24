//! The clipboard, in the forms of [`Content`].
//!
//! What the other side has copied is only announced here. Windows asks for it once an
//! app pastes.

#![expect(unsafe_code, reason = "the clipboard has a C interface")]

use std::{ptr, slice, sync::LazyLock, thread, time::Duration};

use roamer_protocol::stream::Content;
use tracing::{debug, warn};
use windows::{
    Win32::{
        Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND},
        Graphics::Gdi::{
            BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, GetDC, GetDIBits,
            GetObjectW, HBITMAP, HGDIOBJ, ReleaseDC,
        },
        System::{
            DataExchange::{
                AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardData,
                GetClipboardOwner, IsClipboardFormatAvailable, OpenClipboard,
                RegisterClipboardFormatW, SetClipboardData,
            },
            Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock},
            Ole::{CF_BITMAP, CF_DIB, CF_UNICODETEXT},
        },
    },
    core::w,
};

/// The largest thing that is copied to the other side.
const LARGEST: usize = 64 << 20;
const PIXEL: usize = 4;

struct Formats {
    html: u32,
    png: u32,
}

static FORMATS: LazyLock<Formats> = LazyLock::new(|| {
    // SAFETY: the names are constants.
    unsafe {
        Formats {
            html: RegisterClipboardFormatW(w!("HTML Format")),
            png: RegisterClipboardFormatW(w!("PNG")),
        }
    }
});

const TEXT: u32 = CF_UNICODETEXT.0 as u32;
const BITS: u32 = CF_BITMAP.0 as u32;
const DIB: u32 = CF_DIB.0 as u32;

/// What Windows apps call it.
fn formats(content: Content) -> Vec<u32> {
    match content {
        Content::Text => vec![TEXT],
        Content::Html => vec![FORMATS.html],
        // Windows makes the other kinds of pictures out of a DIB.
        Content::Image => vec![FORMATS.png, DIB],
    }
}

pub fn content_of(format: u32) -> Option<Content> {
    let all = [Content::Text, Content::Html, Content::Image];
    all.into_iter().find(|it| formats(*it).contains(&format))
}

/// The clipboard, seen from a window that is told of changes with `WM_CLIPBOARDUPDATE`.
pub struct Clipboard(HWND);

/// While it is open, no other program can change it.
struct Open;

impl Drop for Open {
    fn drop(&mut self) {
        // SAFETY: it was opened by this thread.
        let _ = unsafe { CloseClipboard() };
    }
}

impl Clipboard {
    pub fn of(window: HWND) -> windows::core::Result<Self> {
        // SAFETY: the window belongs to this program.
        unsafe { AddClipboardFormatListener(window) }?;
        Ok(Self(window))
    }

    fn open(&self) -> Option<Open> {
        // Other programs keep it open for a moment.
        for _ in 0..20 {
            // SAFETY: the window belongs to this program.
            if unsafe { OpenClipboard(Some(self.0)) }.is_ok() {
                return Some(Open);
            }
            thread::sleep(Duration::from_millis(5));
        }
        warn!("another program does not let go of the clipboard");
        None
    }

    /// Whether what it has came from the other side.
    pub fn is_ours(&self) -> bool {
        // SAFETY: takes no pointers.
        unsafe { GetClipboardOwner() }.is_ok_and(|owner| owner == self.0)
    }

    pub fn contents(&self) -> Vec<Content> {
        // SAFETY: takes no pointers.
        let has = |format| unsafe { IsClipboardFormatAvailable(format) }.is_ok();
        let mut contents = Vec::new();
        for (content, there) in [
            (Content::Text, has(TEXT)),
            (Content::Html, has(FORMATS.html)),
            (Content::Image, has(FORMATS.png) || has(BITS)),
        ] {
            if there {
                contents.push(content);
            }
        }
        contents
    }

    /// What a program of this computer has copied.
    pub fn read(&self, content: Content) -> Option<Vec<u8>> {
        let _open = self.open()?;
        let data = match content {
            Content::Text => bytes(TEXT).map(|bytes| to_text(&bytes)),
            Content::Html => bytes(FORMATS.html).and_then(|bytes| to_html(&bytes)),
            Content::Image => bytes(FORMATS.png).or_else(picture),
        };
        data.filter(|data| data.len() <= LARGEST)
    }

    /// Says what the other side has. Windows sends `WM_RENDERFORMAT` once it is pasted.
    pub fn announce(&self, contents: &[Content]) {
        let Some(_open) = self.open() else { return };
        // SAFETY: it is open. Without data, Windows asks the window for it later.
        unsafe {
            if let Err(error) = EmptyClipboard() {
                return warn!(%error, "could not take the clipboard");
            }
            for format in contents.iter().flat_map(|content| formats(*content)) {
                // Without data it says that it has failed.
                let _ = SetClipboardData(format, None);
            }
        }
    }

    /// The answer to `WM_RENDERFORMAT`. The program that pastes has it open.
    pub fn render(format: u32, data: &[u8]) {
        let data = match content_of(format) {
            Some(Content::Text) => from_text(data),
            Some(Content::Html) => from_html(data),
            Some(Content::Image) if format == DIB => {
                let Some(dib) = dib(data) else {
                    return warn!("the picture is broken");
                };
                dib
            }
            Some(Content::Image) => data.to_vec(),
            None => return,
        };
        if let Err(error) = put(format, &data) {
            warn!(%error, "could not paste");
        }
    }
}

fn put(format: u32, data: &[u8]) -> windows::core::Result<()> {
    // SAFETY: the memory is as large as the data, and belongs to Windows once it has
    // taken it.
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, data.len().max(1))?;
        let start = GlobalLock(memory);
        if start.is_null() {
            let _ = GlobalFree(Some(memory));
            return Err(windows::core::Error::from_thread());
        }
        ptr::copy_nonoverlapping(data.as_ptr(), start.cast(), data.len());
        // It says that nobody has locked it any more, which is no failure.
        let _ = GlobalUnlock(memory);
        if let Err(error) = SetClipboardData(format, Some(HANDLE(memory.0))) {
            let _ = GlobalFree(Some(memory));
            return Err(error);
        }
    }
    Ok(())
}

/// The clipboard must be open.
fn bytes(format: u32) -> Option<Vec<u8>> {
    // SAFETY: the clipboard keeps the memory while it is open, and it is as large as
    // Windows says.
    unsafe {
        IsClipboardFormatAvailable(format).ok()?;
        let memory = HGLOBAL(GetClipboardData(format).ok()?.0);
        let start: *const u8 = GlobalLock(memory).cast();
        if start.is_null() {
            return None;
        }
        let length = GlobalSize(memory);
        let data = (length <= 4 * LARGEST).then(|| slice::from_raw_parts(start, length).to_vec());
        let _ = GlobalUnlock(memory);
        data
    }
}

fn to_text(bytes: &[u8]) -> Vec<u8> {
    let units = bytes.as_chunks().0.iter().map(|it| u16::from_le_bytes(*it));
    let units: Vec<u16> = units.take_while(|unit| *unit != 0).collect();
    String::from_utf16_lossy(&units)
        .replace("\r\n", "\n")
        .into_bytes()
}

fn from_text(text: &[u8]) -> Vec<u8> {
    let text = String::from_utf8_lossy(text).replace("\r\n", "\n");
    let text = text.replace('\n', "\r\n");
    let units = text.encode_utf16().chain([0]);
    units.flat_map(u16::to_le_bytes).collect()
}

const FRAGMENT: [&str; 2] = ["<!--StartFragment-->", "<!--EndFragment-->"];

/// Windows writes in front of it where it begins and ends, counted in bytes.
fn to_html(bytes: &[u8]) -> Option<Vec<u8>> {
    let place = |name: &str| {
        let header = String::from_utf8_lossy(&bytes[..bytes.len().min(512)]);
        let line = header.lines().find_map(|line| line.strip_prefix(name))?;
        line.trim().parse::<usize>().ok()
    };
    let (start, end) = (place("StartFragment:")?, place("EndFragment:")?);
    bytes.get(start..end).map(<[u8]>::to_vec)
}

fn from_html(html: &[u8]) -> Vec<u8> {
    let header = |[start_all, end_all, start, end]: [usize; 4]| {
        format!(
            "Version:0.9\r\nStartHTML:{start_all:010}\r\nEndHTML:{end_all:010}\r\n\
             StartFragment:{start:010}\r\nEndFragment:{end:010}\r\n"
        )
    };
    let before = format!("<html><body>\r\n{}", FRAGMENT[0]);
    let after = format!("{}\r\n</body></html>", FRAGMENT[1]);
    let start_all = header([0; 4]).len();
    let start = start_all + before.len();
    let end = start + html.len();
    let mut data = header([start_all, end + after.len(), start, end]).into_bytes();
    data.extend(before.bytes().chain(html.iter().copied()));
    data.extend(after.bytes().chain([0]));
    data
}

fn info(width: i32, height: i32) -> BITMAPINFOHEADER {
    BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: width,
        biHeight: height,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        ..BITMAPINFOHEADER::default()
    }
}

/// A picture as PNG. The clipboard must be open.
fn picture() -> Option<Vec<u8>> {
    let (width, height, mut pixels) = {
        // SAFETY: the clipboard keeps the bitmap while it is open. The buffer has room
        // for all rows.
        unsafe {
            IsClipboardFormatAvailable(BITS).ok()?;
            let bitmap = HBITMAP(GetClipboardData(BITS).ok()?.0);
            let mut about = BITMAP::default();
            let size = size_of::<BITMAP>() as i32;
            let object = HGDIOBJ(bitmap.0);
            if GetObjectW(object, size, Some((&raw mut about).cast())) == 0 {
                return None;
            }
            let (width, height) = (about.bmWidth, about.bmHeight);
            let length = usize::try_from(width).ok()? * usize::try_from(height).ok()? * PIXEL;
            if length == 0 || length > 4 * LARGEST {
                return None;
            }
            let mut pixels = vec![0_u8; length];
            let mut header = BITMAPINFO {
                bmiHeader: info(width, -height),
                ..BITMAPINFO::default()
            };
            let screen = GetDC(None);
            let rows = GetDIBits(
                screen,
                bitmap,
                0,
                height as u32,
                Some(pixels.as_mut_ptr().cast()),
                &mut header,
                DIB_RGB_COLORS,
            );
            ReleaseDC(None, screen);
            if rows != height {
                return None;
            }
            (width as u32, height as u32, pixels)
        }
    };
    for pixel in pixels.as_chunks_mut::<PIXEL>().0 {
        // Nobody says whether the last byte means anything, and mostly it does not.
        *pixel = [pixel[2], pixel[1], pixel[0], 255];
    }
    let mut data = Vec::new();
    let mut encoder = png::Encoder::new(&mut data, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_compression(png::Compression::Fast);
    let written = encoder
        .write_header()
        .and_then(|mut writer| writer.write_image_data(&pixels));
    written
        .inspect_err(|error| debug!(%error, "could not write a picture"))
        .ok()?;
    Some(data)
}

/// Makes a DIB out of a PNG. It has no transparency, so what is behind it is white.
fn dib(data: &[u8]) -> Option<Vec<u8>> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(data));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    let length = reader
        .output_buffer_size()
        .filter(|it| *it <= 4 * LARGEST)?;
    let mut pixels = vec![0; length];
    let frame = reader.next_frame(&mut pixels).ok()?;
    let (width, height) = (frame.width as usize, frame.height as usize);
    let samples = frame.color_type.samples();
    let header = info(frame.width.try_into().ok()?, frame.height.try_into().ok()?);
    let mut dib = Vec::with_capacity(size_of_val(&header) + width * height * PIXEL);
    dib.extend(header.biSize.to_le_bytes());
    dib.extend(header.biWidth.to_le_bytes());
    dib.extend(header.biHeight.to_le_bytes());
    dib.extend(header.biPlanes.to_le_bytes());
    dib.extend(header.biBitCount.to_le_bytes());
    dib.extend([0; 24]);
    // It goes from the bottom to the top.
    for row in pixels.chunks_exact(frame.line_size).take(height).rev() {
        for pixel in row.chunks_exact(samples).take(width) {
            let (color, alpha) = match *pixel {
                [gray] => ([gray; 3], 255),
                [gray, alpha] => ([gray; 3], alpha),
                [red, green, blue] => ([blue, green, red], 255),
                [red, green, blue, alpha] => ([blue, green, red], alpha),
                _ => return None,
            };
            let over = |color: u8| {
                let (color, alpha) = (u16::from(color), u16::from(alpha));
                ((color * alpha + 255 * (255 - alpha)) / 255) as u8
            };
            dib.extend(color.map(over));
            dib.push(0);
        }
    }
    Some(dib)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_gets_the_line_ends_of_windows() {
        let there = from_text("one\ntwo\r\n€".as_bytes());
        let units: Vec<u16> = "one\r\ntwo\r\n€\0".encode_utf16().collect();
        let expected: Vec<u8> = units.into_iter().flat_map(u16::to_le_bytes).collect();
        assert_eq!(there, expected);
        assert_eq!(to_text(&there), "one\ntwo\n€".as_bytes());
    }

    #[test]
    fn html_is_found_again() {
        let html = "<p>Grüße</p>".as_bytes();
        let there = from_html(html);
        assert_eq!(to_html(&there).unwrap(), html);
        let text = String::from_utf8(there).unwrap();
        let all = text.find("<html>").unwrap();
        assert!(text.contains(&format!("StartHTML:{all:010}")), "{text}");
        assert_eq!(to_html(b"no header"), None);
        assert_eq!(to_html(b"StartFragment:5\r\nEndFragment:9999\r\n"), None);
    }

    #[test]
    fn a_picture_becomes_a_dib() {
        let mut data = Vec::new();
        let mut encoder = png::Encoder::new(&mut data, 1, 2);
        encoder.set_color(png::ColorType::Rgba);
        let mut writer = encoder.write_header().unwrap();
        writer
            .write_image_data(&[1, 2, 3, 255, 9, 9, 9, 0])
            .unwrap();
        writer.finish().unwrap();
        let there = dib(&data).unwrap();
        assert_eq!(there.len(), 40 + 8);
        assert_eq!(there[40..], [255, 255, 255, 0, 3, 2, 1, 0]);
        assert!(dib(b"no picture").is_none());
    }
}
