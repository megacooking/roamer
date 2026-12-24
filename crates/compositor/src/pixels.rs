//! Drawing without a GPU.
//!
//! All pixels are four bytes, blue first, with the colors already multiplied
//! by the alpha, as Wayland's `argb8888` has them.

use std::{borrow::Cow, sync::Arc};

use smithay::{
    backend::{allocator::dmabuf::Dmabuf, renderer::utils::Buffer},
    reexports::wayland_server::protocol::wl_shm::Format,
    utils::{Logical, Rectangle, Size},
    wayland::{
        dmabuf::get_dmabuf, shm::with_buffer_contents, single_pixel_buffer::get_single_pixel_buffer,
    },
};
use tracing::debug;

use crate::sync::Use;

pub const BYTES: usize = 4;

#[derive(Clone)]
pub enum Pixels {
    /// Of an app, which gets it back when this is dropped.
    Buffer(
        Buffer,
        #[expect(dead_code, reason = "dropping it tells the app")] Option<Arc<Use>>,
    ),
    Image(Arc<Image>),
}

pub struct Image {
    pub width: usize,
    pub height: usize,
    pub bytes: Vec<u8>,
}

/// A picture and where it goes.
#[derive(Clone)]
pub struct Layer {
    pub pixels: Pixels,
    /// The part of the picture to show, in its own pixels.
    pub source: Rectangle<f64, Logical>,
    /// In the coordinates of the window.
    pub area: Rectangle<i32, Logical>,
    /// Where nothing shines through, as far as the app says so.
    pub opaque: Vec<Rectangle<i32, Logical>>,
}

/// The contents of a window.
#[derive(Default)]
pub struct Canvas {
    width: usize,
    height: usize,
    /// In pixels. It is even, and so is the number of rows, because video needs that.
    stride: usize,
    bytes: Vec<u8>,
}

/// Where the pixels of a layer are.
pub enum Source<'a> {
    Memory(View<'a>),
    Gpu(&'a Dmabuf),
}

/// Rows of pixels in someone else's memory.
#[derive(Clone, Copy)]
pub struct View<'a> {
    bytes: &'a [u8],
    width: usize,
    height: usize,
    stride: usize,
    pub opaque: bool,
}

impl View<'_> {
    /// Without gaps between the rows, and the size in pixels.
    pub fn packed(&self) -> (Cow<'_, [u8]>, (i32, i32)) {
        let length = |value| i32::try_from(value).unwrap_or(0);
        let size = (length(self.width), length(self.height));
        let all = self.width * self.height * BYTES;
        if self.stride == self.width * BYTES
            && let Some(bytes) = self.bytes.get(..all)
        {
            return (bytes.into(), size);
        }
        let mut bytes: Vec<u8> = (0..self.height)
            .flat_map(|y| self.row(y))
            .copied()
            .collect();
        bytes.resize(all, 0);
        (bytes.into(), size)
    }

    /// Part of a row. Pixels outside are missing.
    fn row(&self, y: usize) -> &[u8] {
        let start = y * self.stride;
        self.bytes
            .get(start..start + self.width * BYTES)
            .unwrap_or_default()
    }
}

fn span(start: i32, length: i32) -> std::ops::Range<usize> {
    let start = usize::try_from(start).unwrap_or(0);
    start..start + usize::try_from(length).unwrap_or(0)
}

impl Canvas {
    pub fn size(&self) -> Size<i32, Logical> {
        let length = |value| i32::try_from(value).expect("set from this type");
        (length(self.width), length(self.height)).into()
    }

    pub fn resize(&mut self, size: Size<i32, Logical>) {
        self.width = usize::try_from(size.w).unwrap_or(0);
        self.height = usize::try_from(size.h).unwrap_or(0);
        self.stride = self.width.next_multiple_of(2);
        let rows = self.height.next_multiple_of(2);
        self.bytes.clear();
        self.bytes.resize(self.stride * rows * BYTES, 0);
    }

    /// Part of a row.
    pub fn row(&self, y: usize, columns: std::ops::Range<usize>) -> &[u8] {
        let start = y * self.stride;
        &self.bytes[(start + columns.start) * BYTES..(start + columns.end) * BYTES]
    }

    /// Everything after a position, and the length of a row in pixels.
    pub fn from(&self, x: usize, y: usize) -> (&[u8], usize) {
        (&self.bytes[(y * self.stride + x) * BYTES..], self.stride)
    }

    /// Puts packed pixels into an area.
    pub fn write(&mut self, area: Rectangle<i32, Logical>, bytes: &[u8]) {
        let columns = span(area.loc.x, area.size.w);
        let rows = bytes.chunks_exact(columns.len().max(1) * BYTES);
        for (y, row) in span(area.loc.y, area.size.h).zip(rows) {
            self.row_mut(y, columns.clone()).copy_from_slice(row);
        }
    }

    pub fn is_opaque(&self, area: Rectangle<i32, Logical>) -> bool {
        let opaque = |pixel: &[u8; BYTES]| pixel[3] == u8::MAX;
        span(area.loc.y, area.size.h).all(|y| {
            let row = self.row(y, span(area.loc.x, area.size.w));
            // Looking at all of a row at once is faster than stopping early.
            row.as_chunks::<BYTES>()
                .0
                .iter()
                .fold(true, |all, pixel| all & opaque(pixel))
        })
    }

    fn row_mut(&mut self, y: usize, columns: std::ops::Range<usize>) -> &mut [u8] {
        let start = y * self.stride;
        &mut self.bytes[(start + columns.start) * BYTES..(start + columns.end) * BYTES]
    }

    /// Draws the part of the layers that lies in `area`, which lies in the canvas.
    pub fn draw(&mut self, layers: &[Layer], area: Rectangle<i32, Logical>) {
        // What an opaque layer covers is not worth drawing.
        let first = layers
            .iter()
            .rposition(|layer| layer.is_opaque() && layer.area.contains_rect(area));
        if first.is_none() {
            for y in span(area.loc.y, area.size.h) {
                self.row_mut(y, span(area.loc.x, area.size.w)).fill(0);
            }
        }
        for layer in &layers[first.unwrap_or(0)..] {
            if let Some(area) = layer.area.intersection(area) {
                layer.with_view(|view| self.draw_view(view, layer, area));
            }
        }
    }

    fn draw_view(&mut self, view: View<'_>, layer: &Layer, area: Rectangle<i32, Logical>) {
        let scale_x = layer.source.size.w / f64::from(layer.area.size.w);
        let scale_y = layer.source.size.h / f64::from(layer.area.size.h);
        // The middle of each pixel, which is right for an unscaled layer too.
        let source = |start: f64, scale: f64, offset: i32, end: usize| {
            let position = start + (f64::from(offset) + 0.5) * scale;
            // Truncates on purpose.
            (position.max(0.0) as usize).min(end.saturating_sub(1))
        };
        let same_size = (scale_x - 1.0).abs() < 1e-6;
        for y in area.loc.y..area.loc.y + area.size.h {
            let from = view.row(source(
                layer.source.loc.y,
                scale_y,
                y - layer.area.loc.y,
                view.height,
            ));
            let to = self.row_mut(
                usize::try_from(y).unwrap_or(0),
                span(area.loc.x, area.size.w),
            );
            let offset = area.loc.x - layer.area.loc.x;
            if same_size {
                let start = source(layer.source.loc.x, 1.0, offset, view.width) * BYTES;
                let from = from.get(start..).unwrap_or_default();
                let length = from.len().min(to.len());
                blend(&mut to[..length], &from[..length], view.opaque);
            } else {
                for (x, pixel) in (offset..).zip(to.as_chunks_mut::<BYTES>().0) {
                    let at = source(layer.source.loc.x, scale_x, x, view.width) * BYTES;
                    if let Some(from) = from.get(at..at + BYTES) {
                        blend(pixel, from, view.opaque);
                    }
                }
            }
        }
    }
}

impl Layer {
    fn is_opaque(&self) -> bool {
        let mut opaque = false;
        self.with_view(|view| opaque = view.opaque);
        opaque
    }

    pub fn is_on_gpu(&self) -> bool {
        matches!(&self.pixels, Pixels::Buffer(buffer, _) if get_dmabuf(buffer).is_ok())
    }

    fn with_view(&self, look: impl FnOnce(View<'_>)) {
        self.with_source(|source| match source {
            Source::Memory(view) => look(view),
            Source::Gpu(_) => debug!("this has to be drawn by the GPU"),
        });
    }

    pub fn with_source(&self, look: impl FnOnce(Source<'_>)) {
        let buffer = match &self.pixels {
            Pixels::Buffer(buffer, _) => buffer,
            Pixels::Image(image) => {
                return look(Source::Memory(View {
                    bytes: &image.bytes,
                    width: image.width,
                    height: image.height,
                    stride: image.width * BYTES,
                    opaque: false,
                }));
            }
        };
        if let Ok(buffer) = get_dmabuf(buffer) {
            return look(Source::Gpu(buffer));
        }
        if let Ok(color) = get_single_pixel_buffer(buffer) {
            let [r, g, b, a] = color.rgba8888();
            return look(Source::Memory(View {
                bytes: &[b, g, r, a],
                width: 1,
                height: 1,
                stride: BYTES,
                opaque: a == u8::MAX,
            }));
        }
        let result = with_buffer_contents(buffer, |start, length, data| {
            let positive = |value| usize::try_from(value).unwrap_or(0);
            let offset = positive(data.offset).min(length);
            // SAFETY: Smithay maps `length` bytes at `start` for as long as this
            // closure runs, and turns a file that the app cuts short into zeros.
            #[expect(unsafe_code)]
            let bytes = unsafe { std::slice::from_raw_parts(start.add(offset), length - offset) };
            look(Source::Memory(View {
                bytes,
                width: positive(data.width),
                height: positive(data.height),
                stride: positive(data.stride),
                opaque: data.format == Format::Xrgb8888,
            }));
        });
        if let Err(error) = result {
            debug!(%error, "could not read a buffer");
        }
    }
}

/// Puts one row over another.
fn blend(below: &mut [u8], above: &[u8], opaque: bool) {
    if opaque {
        below.copy_from_slice(above);
        for pixel in below.as_chunks_mut::<BYTES>().0 {
            pixel[3] = u8::MAX;
        }
        return;
    }
    let above = above.as_chunks::<BYTES>().0;
    for (below, above) in below.as_chunks_mut::<BYTES>().0.iter_mut().zip(above) {
        match above[3] {
            u8::MAX => below.copy_from_slice(above),
            0 => {}
            alpha => {
                let rest = u32::from(u8::MAX - alpha);
                for (below, above) in below.iter_mut().zip(above) {
                    let value = u32::from(*above) + (u32::from(*below) * rest + 127) / 255;
                    *below = u8::try_from(value).unwrap_or(u8::MAX);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(width: usize, height: usize, pixel: impl Fn(usize) -> [u8; BYTES]) -> Pixels {
        let bytes = (0..width * height).flat_map(pixel).collect();
        Pixels::Image(Arc::new(Image {
            width,
            height,
            bytes,
        }))
    }

    fn canvas(layers: &[Layer], size: (i32, i32)) -> Canvas {
        let mut canvas = Canvas::default();
        canvas.resize(size.into());
        canvas.draw(layers, Rectangle::from_size(size.into()));
        canvas
    }

    #[test]
    fn a_layer_goes_where_it_belongs() {
        let layer = Layer {
            pixels: image(2, 1, |i| [i as u8 + 1, 0, 0, 255]),
            source: Rectangle::from_size((2.0, 1.0).into()),
            area: Rectangle::new((1, 1).into(), (2, 1).into()),
            opaque: Vec::new(),
        };
        let canvas = canvas(&[layer], (4, 2));
        assert_eq!(canvas.row(0, 0..4), [0; 16]);
        let expected = [0, 0, 0, 0, 1, 0, 0, 255, 2, 0, 0, 255, 0, 0, 0, 0];
        assert_eq!(canvas.row(1, 0..4), expected);
    }

    #[test]
    fn a_translucent_layer_lets_the_one_below_through() {
        let whole = |pixel| Layer {
            pixels: image(1, 1, move |_| pixel),
            source: Rectangle::from_size((1.0, 1.0).into()),
            area: Rectangle::from_size((1, 1).into()),
            opaque: Vec::new(),
        };
        let layers = [whole([200, 200, 200, 255]), whole([64, 0, 0, 128])];
        assert_eq!(canvas(&layers, (1, 1)).row(0, 0..1), [164, 100, 100, 255]);
    }

    #[test]
    fn a_layer_is_scaled() {
        let layer = Layer {
            pixels: image(2, 1, |i| [i as u8, 0, 0, 255]),
            source: Rectangle::from_size((2.0, 1.0).into()),
            area: Rectangle::from_size((4, 2).into()),
            opaque: Vec::new(),
        };
        let canvas = canvas(&[layer], (4, 2));
        let blue: Vec<_> = canvas.row(1, 0..4).iter().step_by(BYTES).copied().collect();
        assert_eq!(blue, [0, 0, 1, 1]);
    }
}
