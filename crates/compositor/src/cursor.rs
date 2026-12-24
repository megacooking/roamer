//! The mouse pointer, which the client draws itself so that it never lags.

use std::{collections::HashMap, fs, sync::Mutex};

use ironrdp_server::{DisplayUpdate, RGBAPointer};
use smithay::{
    backend::renderer::utils::with_renderer_surface_state,
    input::pointer::{CursorIcon, CursorImageAttributes, CursorImageStatus},
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{IsAlive, Rectangle},
    wayland::compositor::with_states,
};
use xcursor::{CursorTheme, parser::parse_xcursor};

use crate::{
    link::Link,
    pixels::{BYTES, Canvas, Layer, Pixels},
};

/// What clients can show without asking for more.
const MAX_SIZE: i32 = 96;

pub struct Cursor {
    theme: CursorTheme,
    size: u32,
    icons: HashMap<&'static str, Option<Picture>>,
    status: CursorImageStatus,
    /// What the client shows now.
    sent: Option<Picture>,
}

/// Blue, green, red and alpha, from the bottom row to the top as RDP wants it.
#[derive(Clone, Debug, Default, PartialEq)]
struct Picture {
    size: (u16, u16),
    hotspot: (u16, u16),
    bytes: Vec<u8>,
}

/// From a cursor theme. Blue, green, red and alpha, from the top row to the bottom.
pub struct Image {
    pub size: (u32, u32),
    pub hotspot: (u32, u32),
    pub bytes: Vec<u8>,
}

impl Cursor {
    pub fn new() -> Self {
        let theme = std::env::var("XCURSOR_THEME").unwrap_or_else(|_| "default".to_owned());
        let size = std::env::var("XCURSOR_SIZE").ok();
        Self {
            theme: CursorTheme::load(&theme),
            size: size.and_then(|size| size.parse().ok()).unwrap_or(24),
            icons: HashMap::new(),
            status: CursorImageStatus::default_named(),
            sent: None,
        }
    }

    pub fn set(&mut self, status: CursorImageStatus, link: Option<&Link>) {
        self.status = status;
        self.send(link);
    }

    /// An app has drawn the pointer that it uses.
    pub fn committed(&mut self, surface: &WlSurface, link: Option<&Link>) {
        if matches!(&self.status, CursorImageStatus::Surface(current) if current == surface) {
            self.send(link);
        }
    }

    /// A new client shows nothing yet.
    pub fn forget(&mut self) {
        self.sent = None;
    }

    pub fn send(&mut self, link: Option<&Link>) {
        let Some(link) = link else { return };
        let picture = match &self.status {
            // A pointer without a size is a hidden one.
            CursorImageStatus::Hidden => Some(Picture::default()),
            CursorImageStatus::Named(icon) => self.icon(*icon),
            CursorImageStatus::Surface(surface) if surface.alive() => {
                Some(drawn(surface).unwrap_or_default())
            }
            CursorImageStatus::Surface(_) => self.icon(CursorIcon::Default),
        };
        if self.sent.is_some() && self.sent == picture {
            return;
        }
        link.pointer(match &picture {
            None => DisplayUpdate::DefaultPointer,
            Some(picture) if picture.bytes.is_empty() => DisplayUpdate::HidePointer,
            Some(picture) => DisplayUpdate::RGBAPointer(RGBAPointer {
                cache_index: 0,
                width: picture.size.0,
                height: picture.size.1,
                hot_x: picture.hotspot.0,
                hot_y: picture.hotspot.1,
                data: picture.bytes.clone(),
            }),
        });
        self.sent = picture;
    }

    fn icon(&mut self, icon: CursorIcon) -> Option<Picture> {
        let load = || {
            let image = load(&self.theme, self.size, icon)?;
            picture(image.size, image.hotspot, &image.bytes)
        };
        self.icons.entry(icon.name()).or_insert_with(load).clone()
    }

    /// The pointer for X11 windows that do not choose one.
    pub fn arrow(&self) -> Option<Image> {
        load(&self.theme, self.size, CursorIcon::Default)
    }
}

fn load(theme: &CursorTheme, size: u32, icon: CursorIcon) -> Option<Image> {
    let names = std::iter::once(icon.name()).chain(icon.alt_names().iter().copied());
    let path = names.into_iter().find_map(|name| theme.load_icon(name))?;
    let images = parse_xcursor(&fs::read(path).ok()?)?;
    let image = images
        .into_iter()
        .filter(|image| image.width <= MAX_SIZE.unsigned_abs())
        .min_by_key(|image| image.size.abs_diff(size))?;
    let mut bytes = image.pixels_rgba;
    for pixel in bytes.as_chunks_mut::<BYTES>().0 {
        pixel.swap(0, 2);
    }
    Some(Image {
        size: (image.width, image.height),
        hotspot: (image.xhot, image.yhot),
        bytes,
    })
}

/// Reads the pointer that an app has drawn.
fn drawn(surface: &WlSurface) -> Option<Picture> {
    let hotspot = with_states(surface, |states| {
        let attributes = states.data_map.get::<Mutex<CursorImageAttributes>>()?;
        Some(attributes.lock().ok()?.hotspot)
    })?;
    let layer = with_renderer_surface_state(surface, |state| {
        let view = state.view()?;
        let scale = f64::from(state.buffer_scale());
        let source = Rectangle::new(view.src.loc.upscale(scale), view.src.size.upscale(scale));
        Some(Layer {
            pixels: Pixels::Buffer(state.buffer()?.clone(), None),
            source,
            area: Rectangle::from_size(view.dst),
            opaque: Vec::new(),
        })
    })??;
    let size = layer.area.size;
    if size.w > MAX_SIZE || size.h > MAX_SIZE {
        return None;
    }
    let mut canvas = Canvas::default();
    canvas.resize(size);
    canvas.draw(&[layer], Rectangle::from_size(size));
    let positive = |value: i32| u32::try_from(value).unwrap_or(0);
    let (width, height) = (positive(size.w), positive(size.h));
    let mut bytes = Vec::new();
    for y in 0..height as usize {
        bytes.extend_from_slice(canvas.row(y, 0..width as usize));
    }
    let hotspot = (positive(hotspot.x), positive(hotspot.y));
    picture((width, height), hotspot, &bytes)
}

/// Wayland and cursor themes multiply the colors by the alpha, RDP does not.
fn picture(size: (u32, u32), hotspot: (u32, u32), bytes: &[u8]) -> Option<Picture> {
    let short = |value: u32| u16::try_from(value).ok();
    let (width, height) = (short(size.0)?, short(size.1)?);
    if bytes
        .as_chunks::<BYTES>()
        .0
        .iter()
        .all(|pixel| pixel[3] == 0)
    {
        return None;
    }
    let mut upside_down = Vec::with_capacity(bytes.len());
    for row in bytes.chunks_exact(usize::from(width) * BYTES).rev() {
        for pixel in row.as_chunks::<BYTES>().0 {
            let alpha = u32::from(pixel[3]);
            let color = |value: u8| match alpha {
                0 => 0,
                _ => u8::try_from(u32::from(value) * 255 / alpha).unwrap_or(u8::MAX),
            };
            upside_down.extend([color(pixel[0]), color(pixel[1]), color(pixel[2]), pixel[3]]);
        }
    }
    Some(Picture {
        size: (width, height),
        hotspot: (
            short(hotspot.0)?.min(width - 1),
            short(hotspot.1)?.min(height - 1),
        ),
        bytes: upside_down,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_is_upside_down_and_not_multiplied() {
        let bytes = [10, 20, 30, 255, 64, 0, 0, 128];
        let picture = picture((1, 2), (5, 1), &bytes).expect("a picture");
        assert_eq!(picture.bytes, [127, 0, 0, 128, 10, 20, 30, 255]);
        assert_eq!(picture.hotspot, (0, 1), "inside the picture");
    }

    #[test]
    fn an_empty_picture_hides_the_pointer() {
        assert_eq!(picture((1, 1), (0, 0), &[0; 4]), None);
    }
}
