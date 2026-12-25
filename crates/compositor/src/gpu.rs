//! Windows of apps that draw with the GPU stay there until they are encoded.

use std::{
    fs::{File, OpenOptions},
    os::fd::BorrowedFd,
    path::Path,
};

use anyhow::{Context, bail};
use smithay::{
    backend::{
        allocator::{
            Format, Fourcc, Modifier,
            dmabuf::{Dmabuf, DmabufFlags},
            gbm::GbmDevice,
        },
        egl::{EGLContext, EGLDisplay, context::ContextPriority, fence::EGLFence},
        renderer::{
            Bind, Color32F, ExportMem, Frame, ImportDma, ImportMem, Offscreen, Renderer,
            TextureFilter,
            gles::{GlesRenderer, GlesTexProgram, GlesTexture, Uniform, UniformName, UniformType},
            sync::SyncPoint,
        },
    },
    utils::{Logical, Physical, Rectangle, Size, Transform},
};
use tracing::warn;

use crate::{
    lossy,
    pixels::{self, Layer, Source},
};

type Area = Rectangle<i32, Logical>;

pub struct Gpu {
    renderer: GlesRenderer,
    luma: GlesTexProgram,
    color: GlesTexProgram,
    opacity: GlesTexProgram,
    packed_luma: GlesTexProgram,
    packed_color: GlesTexProgram,
}

/// The contents of a window.
pub struct Canvas {
    texture: GlesTexture,
    size: Size<i32, Logical>,
    /// Which tiles are opaque, one pixel for each.
    opacity: GlesTexture,
    /// Only once somebody has read it as NV12.
    packed: Option<Packed>,
}

/// The planes of NV12 on their way to the memory of the CPU. Not every GPU can read
/// pictures of one byte, so here each pixel is four bytes of a row.
struct Packed {
    luma: GlesTexture,
    color: GlesTexture,
}

/// Where the encoder reads a picture, as NV12.
pub struct Planes {
    luma: Dmabuf,
    color: Dmabuf,
}

/// The bytes of a pixel in [`Packed`].
const PACK: i32 = 4;

/// What goes around the main part of each shader. Smithay needs that comment.
const SHADER: &str = "#version 100
//_DEFINES_
#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
#endif
precision highp float;
#if defined(EXTERNAL)
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif
uniform float alpha;
varying vec2 v_coords;
";
// BT.709 with the full range, as RDP wants it.
const LUMA: &str = "void main() {
    vec3 color = texture2D(tex, v_coords).rgb;
    gl_FragColor = vec4(dot(color, vec3(0.2126, 0.7152, 0.0722)), 0.0, 0.0, 1.0);
}";
const COLOR: &str = "void main() {
    vec3 color = texture2D(tex, v_coords).rgb;
    float luma = dot(color, vec3(0.2126, 0.7152, 0.0722));
    vec2 parts = vec2((color.b - luma) / 1.8556, (color.r - luma) / 1.5748);
    gl_FragColor = vec4(parts + 128.0 / 255.0, 0.0, 1.0);
}";
// The bytes of a pixel are in the order blue, green, red and alpha.
const PACKED_LUMA: &str = "uniform vec2 whole;
float luma(float at) {
    vec2 place = v_coords + vec2(at / whole.x, 0.0);
    return dot(texture2D(tex, place).rgb, vec3(0.2126, 0.7152, 0.0722));
}
void main() {
    gl_FragColor = vec4(luma(0.5), luma(-0.5), luma(-1.5), luma(1.5));
}";
const PACKED_COLOR: &str = "uniform vec2 whole;
vec2 parts(float at) {
    vec3 color = texture2D(tex, v_coords + vec2(at / whole.x, 0.0)).rgb;
    float luma = dot(color, vec3(0.2126, 0.7152, 0.0722));
    return vec2(color.b - luma, color.r - luma) / vec2(1.8556, 1.5748) + 128.0 / 255.0;
}
void main() {
    vec2 left = parts(-1.0);
    vec2 right = parts(1.0);
    gl_FragColor = vec4(right.x, left.y, left.x, right.y);
}";
const OPACITY: &str = "uniform vec2 whole;
uniform vec2 used;
void main() {
    vec2 corner = floor(gl_FragCoord.xy) * float(TILE);
    float lowest = 1.0;
    // Each of these is the average of four pixels.
    for (int y = 1; y < TILE; y += 2) {
        for (int x = 1; x < TILE; x += 2) {
            vec2 at = min(corner + vec2(float(x), float(y)), used - 0.5);
            lowest = min(lowest, texture2D(tex, at / whole).a);
        }
    }
    // One of them with one step less than all makes a quarter of that step.
    gl_FragColor = vec4(step(1.0 - 0.125 / 255.0, lowest));
}";

impl Gpu {
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        let file: File = OpenOptions::new().read(true).write(true).open(path)?;
        let device = GbmDevice::new(file)?;
        // SAFETY: the display owns the device, and nobody else uses this context.
        #[expect(unsafe_code)]
        let mut renderer = unsafe {
            let display = EGLDisplay::new(device)?;
            // What an app draws next must not delay the frame it has already drawn.
            let context = EGLContext::new_with_priority(&display, ContextPriority::High)?;
            GlesRenderer::new(context)?
        };
        // A color of a video covers four pixels, and this gives their average.
        renderer.downscale_filter(TextureFilter::Linear)?;
        renderer.upscale_filter(TextureFilter::Linear)?;
        let mut compile = |main: &str, uniforms: &[UniformName<'_>]| {
            renderer.compile_custom_texture_shader(format!("{SHADER}{main}"), uniforms)
        };
        let sizes = ["whole", "used"].map(|name| UniformName::new(name, UniformType::_2f));
        let tile = lossy::TILE.to_string();
        Ok(Self {
            luma: compile(LUMA, &[])?,
            color: compile(COLOR, &[])?,
            opacity: compile(&OPACITY.replace("TILE", &tile), &sizes)?,
            packed_luma: compile(PACKED_LUMA, &sizes[..1])?,
            packed_color: compile(PACKED_COLOR, &sizes[..1])?,
            renderer,
        })
    }

    /// The kinds of buffers that apps can use.
    pub fn formats(&self) -> Vec<Format> {
        self.renderer.dmabuf_formats().iter().copied().collect()
    }

    pub fn can_show(&mut self, buffer: &Dmabuf) -> bool {
        self.renderer.import_dmabuf(buffer, None).is_ok()
    }

    /// `video` is the size of the video of it, which cannot be smaller.
    pub fn canvas(
        &mut self,
        size: Size<i32, Logical>,
        video: Size<i32, Logical>,
    ) -> anyhow::Result<Canvas> {
        let mut make = |size: (i32, i32)| -> anyhow::Result<GlesTexture> {
            let mut texture = self.renderer.create_buffer(Fourcc::Argb8888, size.into())?;
            let mut target = self.renderer.bind(&mut texture)?;
            let mut frame = self
                .renderer
                .render(&mut target, size.into(), Transform::Normal)?;
            frame.clear(Color32F::TRANSPARENT, &[Rectangle::from_size(size.into())])?;
            let _ = frame.finish()?;
            drop(target);
            Ok(texture)
        };
        Ok(Canvas {
            texture: make((video.w, video.h))?,
            opacity: make(lossy::grid(size))?,
            packed: None,
            size,
        })
    }

    /// Draws the parts of the layers that lie in `damage`. The buffers of the
    /// layers are in use until the GPU gets to the returned point.
    pub fn draw(
        &mut self,
        canvas: &mut Canvas,
        layers: &[Layer],
        damage: &[Area],
    ) -> anyhow::Result<SyncPoint> {
        let mut pictures = Vec::with_capacity(layers.len());
        for layer in layers {
            if !damage.iter().any(|area| area.overlaps(layer.area)) {
                continue;
            }
            match self.import(layer) {
                Ok(texture) => pictures.push((layer, texture)),
                Err(error) => warn!(%error, "could not show a part of a window"),
            }
        }
        let size = physical(Rectangle::from_size(canvas.size)).size;
        let mut target = self.renderer.bind(&mut canvas.texture)?;
        let mut frame = self.renderer.render(&mut target, size, Transform::Normal)?;
        let areas: Vec<_> = damage.iter().map(|area| physical(*area)).collect();
        frame.clear(Color32F::TRANSPARENT, &areas)?;
        for (layer, texture) in &pictures {
            let place = physical(layer.area);
            let areas: Vec<_> = areas
                .iter()
                .filter_map(|area| area.intersection(place))
                .map(|area| Rectangle::new(area.loc - place.loc, area.size))
                .collect();
            let (at, size) = (layer.source.loc, layer.source.size);
            let source = Rectangle::new((at.x, at.y).into(), (size.w, size.h).into());
            frame.render_texture_from_to(
                texture,
                source,
                place,
                &areas,
                &[],
                Transform::Normal,
                1.0,
                None,
                &[],
            )?;
        }
        Ok(frame.finish()?)
    }

    /// Waits until the GPU has done all that it was asked for here.
    pub fn finish(&self) {
        let fence = EGLFence::create(self.renderer.egl_context().display());
        let done = fence.is_ok_and(|fence| fence.client_wait(None, true).unwrap_or(false));
        if !done {
            warn!("could not wait for the GPU");
        }
    }

    fn import(&mut self, layer: &Layer) -> anyhow::Result<GlesTexture> {
        let mut texture = Err(anyhow::anyhow!("an unknown kind of buffer"));
        layer.with_source(|source| {
            texture = match source {
                Source::Gpu(buffer) => self
                    .renderer
                    .import_dmabuf(buffer, None)
                    .map_err(anyhow::Error::from),
                Source::Memory(view) => {
                    let (bytes, size) = view.packed();
                    // Without opacity it would be left to the app what is there.
                    let format = if view.opaque {
                        Fourcc::Xrgb8888
                    } else {
                        Fourcc::Argb8888
                    };
                    self.renderer
                        .import_memory(&bytes, format, size.into(), false)
                        .map_err(anyhow::Error::from)
                }
            };
        });
        texture
    }

    /// Writes the areas to where the encoder reads them.
    pub fn convert(
        &mut self,
        canvas: &Canvas,
        planes: &mut Planes,
        damage: &[Area],
    ) -> anyhow::Result<()> {
        let mut done = SyncPoint::signaled();
        for (plane, shader, scale) in [
            (&mut planes.luma, &self.luma, 1),
            (&mut planes.color, &self.color, 2),
        ] {
            let areas: Vec<_> = damage
                .iter()
                .map(|area| {
                    let (start, end) = (area.loc, area.loc + area.size);
                    let start = (start.x / scale, start.y / scale);
                    let end = ((end.x + scale - 1) / scale, (end.y + scale - 1) / scale);
                    Rectangle::from_extremities(start, end)
                })
                .collect();
            let source = Rectangle::from_size(canvas.texture_size());
            let place: Rectangle<i32, Physical> =
                Rectangle::from_size((source.size.w / scale, source.size.h / scale).into());
            let mut target = self.renderer.bind(plane)?;
            let mut frame = self
                .renderer
                .render(&mut target, place.size, Transform::Normal)?;
            frame.render_texture_from_to(
                &canvas.texture,
                source.to_f64(),
                place,
                &areas,
                &[place],
                Transform::Normal,
                1.0,
                Some(shader),
                &[],
            )?;
            done = frame.finish()?;
        }
        done.wait().context("wait for the GPU")
    }

    /// Copies the areas to the memory of the CPU, as NV12. `to` has the brightness and the
    /// colors of the whole video, and how long their rows are. That is less than half of
    /// what [`Self::read`] copies, and leaves nothing to convert.
    pub fn read_planes(
        &mut self,
        canvas: &mut Canvas,
        damage: &[Area],
        (luma, color, strides): (&mut [u8], &mut [u8], [usize; 2]),
    ) -> anyhow::Result<()> {
        let whole = canvas.texture_size();
        if !canvas.has_planes() {
            bail!("the rows do not fit into pixels");
        }
        let packed = if let Some(packed) = &mut canvas.packed {
            packed
        } else {
            let mut make = |height| {
                let size = (whole.w / PACK, height).into();
                self.renderer.create_buffer(Fourcc::Argb8888, size)
            };
            canvas.packed.insert(Packed {
                luma: make(whole.h)?,
                color: make(whole.h / 2)?,
            })
        };
        let bounds = Rectangle::from_size((whole.w, whole.h).into());
        let damage: Vec<_> = damage
            .iter()
            .filter_map(|area| area.intersection(bounds))
            .collect();
        #[expect(clippy::cast_precision_loss, reason = "windows are not that large")]
        let uniform = Uniform::new("whole", (whole.w as f32, whole.h as f32));
        let mut copies = Vec::with_capacity(2 * damage.len());
        for (plane, shader, rows) in [
            (&mut packed.luma, &self.packed_luma, 1),
            (&mut packed.color, &self.packed_color, 2),
        ] {
            let areas = damage.iter().map(|area| {
                let (start, end) = (area.loc, area.loc + area.size);
                let start = (start.x / PACK, start.y / rows);
                let end = ((end.x + PACK - 1) / PACK, (end.y + rows - 1) / rows);
                Rectangle::from_extremities(start, end)
            });
            let areas: Vec<Rectangle<i32, Physical>> = areas.collect();
            let place = Rectangle::from_size((whole.w / PACK, whole.h / rows).into());
            let mut target = self.renderer.bind(plane)?;
            let mut frame = self
                .renderer
                .render(&mut target, place.size, Transform::Normal)?;
            frame.render_texture_from_to(
                &canvas.texture,
                Rectangle::from_size(whole).to_f64(),
                place,
                &areas,
                &[place],
                Transform::Normal,
                1.0,
                Some(shader),
                std::slice::from_ref(&uniform),
            )?;
            let _ = frame.finish()?;
            // All copies start before the first one is waited for.
            for area in areas {
                let region = Rectangle::new(
                    (area.loc.x, area.loc.y).into(),
                    (area.size.w, area.size.h).into(),
                );
                let copy = self
                    .renderer
                    .copy_framebuffer(&target, region, Fourcc::Argb8888)?;
                copies.push((rows, area, copy));
            }
        }
        for (rows, area, copy) in &copies {
            let from = self.renderer.map_texture(copy)?;
            let (to, stride) = match rows {
                1 => (&mut *luma, strides[0]),
                _ => (&mut *color, strides[1]),
            };
            let [x, y, width] = [area.loc.x * PACK, area.loc.y, area.size.w * PACK]
                .map(|it| usize::try_from(it).unwrap_or(0));
            for (row, from) in from.chunks_exact(width).enumerate() {
                to[(y + row) * stride + x..][..width].copy_from_slice(from);
            }
        }
        Ok(())
    }

    /// Whether each tile of the canvas is opaque, row by row.
    pub fn opaque_tiles(&mut self, canvas: &mut Canvas) -> anyhow::Result<Vec<bool>> {
        let whole = canvas.texture_size();
        let count = smithay::backend::renderer::Texture::size(&canvas.opacity);
        let place = Rectangle::from_size((count.w, count.h).into());
        let uniform = |name, w: i32, h: i32| {
            #[expect(clippy::cast_precision_loss, reason = "windows are not that large")]
            Uniform::new(name, (w as f32, h as f32))
        };
        let uniforms = [
            uniform("whole", whole.w, whole.h),
            uniform("used", canvas.size.w, canvas.size.h),
        ];
        let mut target = self.renderer.bind(&mut canvas.opacity)?;
        let mut frame = self
            .renderer
            .render(&mut target, place.size, Transform::Normal)?;
        frame.render_texture_from_to(
            &canvas.texture,
            Rectangle::from_size(whole).to_f64(),
            place,
            &[place],
            &[place],
            Transform::Normal,
            1.0,
            Some(&self.opacity),
            &uniforms,
        )?;
        let _ = frame.finish()?;
        let lowest = self.renderer.copy_framebuffer(
            &target,
            Rectangle::from_size(count),
            Fourcc::Argb8888,
        )?;
        let lowest = self.renderer.map_texture(&lowest)?;
        let pixels = lowest.as_chunks::<{ pixels::BYTES }>().0;
        Ok(pixels.iter().map(|pixel| pixel[3] == u8::MAX).collect())
    }

    /// Copies the areas to the memory of the CPU.
    pub fn read(
        &mut self,
        canvas: &mut Canvas,
        areas: &[Area],
        to: &mut pixels::Canvas,
    ) -> anyhow::Result<()> {
        let target = self.renderer.bind(&mut canvas.texture)?;
        // All copies start before the first one is waited for.
        let copies: Vec<_> = areas
            .iter()
            .map(|area| {
                let region = Rectangle::new(
                    (area.loc.x, area.loc.y).into(),
                    (area.size.w, area.size.h).into(),
                );
                self.renderer
                    .copy_framebuffer(&target, region, Fourcc::Argb8888)
            })
            .collect::<Result<_, _>>()?;
        for (area, copy) in areas.iter().zip(&copies) {
            to.write(*area, self.renderer.map_texture(copy)?);
        }
        Ok(())
    }

    /// Forgets the buffers that are gone.
    pub fn tidy(&mut self) {
        if let Err(error) = self.renderer.cleanup_texture_cache() {
            warn!(%error, "could not free memory of the GPU");
        }
    }
}

impl Canvas {
    /// Whether [`Gpu::read_planes`] works.
    pub fn has_planes(&self) -> bool {
        let size = self.texture_size();
        size.w % PACK == 0 && size.h % 2 == 0
    }

    fn texture_size(&self) -> Size<i32, smithay::utils::Buffer> {
        smithay::backend::renderer::Texture::size(&self.texture)
    }
}

/// A plane of a picture in the memory of the GPU.
pub struct Plane<'a> {
    pub memory: BorrowedFd<'a>,
    pub modifier: u64,
    pub offset: u32,
    pub stride: u32,
}

impl Planes {
    /// `size` is that of the picture and has even numbers.
    pub fn new(
        (width, height): (i32, i32),
        luma: &Plane<'_>,
        color: &Plane<'_>,
    ) -> anyhow::Result<Self> {
        let make = |plane: &Plane<'_>, size: (i32, i32), format| {
            let modifier = Modifier::from(plane.modifier);
            let mut buffer = Dmabuf::builder(size, format, modifier, DmabufFlags::empty());
            let memory = plane.memory.try_clone_to_owned()?;
            buffer.add_plane(memory, 0, plane.offset, plane.stride);
            buffer.build().context("a picture without a plane")
        };
        Ok(Self {
            luma: make(luma, (width, height), Fourcc::R8)?,
            color: make(color, (width / 2, height / 2), Fourcc::Gr88)?,
        })
    }
}

fn physical(area: Area) -> Rectangle<i32, Physical> {
    Rectangle::new(
        (area.loc.x, area.loc.y).into(),
        (area.size.w, area.size.h).into(),
    )
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use smithay::utils::Point;

    use super::*;
    use crate::{
        pixels::{Image, Pixels},
        video::{Encoder, Encoding, Shows, first_gpu},
    };

    #[test]
    fn the_gpu_converts_as_the_cpu_does() {
        let gpu = first_gpu().and_then(|path| Gpu::open(&path).ok());
        let Some(mut gpu) = gpu else {
            return println!("SKIPPED: there is no GPU");
        };
        let size = Size::<i32, Logical>::from((200, 150));
        let video = Size::from((256, 192));
        let (width, height) = (200_usize, 150_usize);
        let pixel = |at: usize| {
            let (x, y) = (at % width / 2, at / width / 2);
            let part = |value: usize| value.to_le_bytes()[0];
            [part(x * 2), part(y * 3), part(x + y), 255]
        };
        let image = Image {
            width,
            height,
            bytes: (0..width * height).flat_map(pixel).collect(),
        };
        let whole = Rectangle::from_size(size);
        let layer = Layer {
            pixels: Pixels::Image(Arc::new(image)),
            source: whole.to_f64(),
            area: whole,
            opaque: vec![whole],
        };
        let mut canvas = gpu.canvas(size, video).unwrap();
        gpu.draw(&mut canvas, &[layer], &[whole])
            .unwrap()
            .wait()
            .unwrap();
        let everything = Rectangle::from_size(video);
        let mut on_cpu = pixels::Canvas::default();
        on_cpu.resize(size);
        gpu.read(&mut canvas, &[whole], &mut on_cpu).unwrap();
        let encoding = Encoding::on_cpu();
        let make = || Encoder::suitable(&encoding, 60, whole, video, Shows::Colors).unwrap();
        let mut planes = Vec::new();
        let mut encoders = [make(), make()];
        encoders[0].encode(&on_cpu, &[whole]).unwrap();
        for (number, area) in [
            (0, None),
            (1, Some(everything)),
            // It is not at the edge of a pixel with four bytes.
            (
                1,
                Some(Rectangle::new(Point::from((33, 21)), (50, 9).into())),
            ),
        ] {
            let read = |luma: &mut [u8], colors: &mut [u8], strides: [usize; 2]| {
                if let Some(area) = area {
                    gpu.read_planes(&mut canvas, &[area], (luma, colors, strides))?;
                }
                let rows = luma.chunks(strides[0]).take(height);
                let rows = rows.chain(colors.chunks(strides[1]).take(height / 2));
                planes.push(rows.map(|row| row[..width].to_vec()).collect::<Vec<_>>());
                Ok(())
            };
            encoders[number].encode_with(read).unwrap();
        }
        for rows in &planes[1..] {
            for (row, (is, should)) in rows.iter().zip(&planes[0]).enumerate() {
                for (at, (is, should)) in is.iter().zip(should).enumerate() {
                    assert!(is.abs_diff(*should) <= 2, "{row}, {at}: {is} and {should}");
                }
            }
        }
    }
}
