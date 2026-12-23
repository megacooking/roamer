//! The title bars of apps that do not draw their own.

use cosmic_text::{
    Attrs, Buffer, Color, Ellipsize, EllipsizeHeightLimit, FontSystem, Metrics, Shaping,
    SwashCache, Weight, Wrap,
};

use ironrdp_rail::MoveSizeType;

use crate::pixels::{BYTES, Image};

pub const HEIGHT: i32 = 30;
const BUTTON: i32 = 36;
const MARGIN: i32 = 12;
const TEXT_SIZE: f32 = 13.0;

/// Red, green and blue.
type Paint = [u8; 3];

const ACTIVE: Paint = [0xE3, 0xE5, 0xE7];
const INACTIVE: Paint = [0xF2, 0xF3, 0xF4];
const HOVER: Paint = [0xCB, 0xCE, 0xD2];
const HOVER_CLOSE: Paint = [0xD9, 0x36, 0x3E];
const INK: Paint = [0x23, 0x26, 0x29];
const FAINT_INK: Paint = [0x7F, 0x84, 0x89];
const WHITE: Paint = [0xFF; 3];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Title,
    Minimize,
    Maximize,
    Close,
    Edge(MoveSizeType),
}

/// Everything that a title bar shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TitleBar {
    pub text: String,
    pub width: i32,
    pub active: bool,
    pub maximized: bool,
    pub is_dialog: bool,
    pub is_resizable: bool,
    pub hover: Option<Part>,
}

impl TitleBar {
    /// From the left to the right, all at the right end.
    fn buttons(&self) -> impl Iterator<Item = (Part, i32)> {
        let shown = [
            (Part::Minimize, !self.is_dialog),
            (Part::Maximize, !self.is_dialog && self.is_resizable),
            (Part::Close, true),
        ];
        let buttons: Vec<_> = shown.into_iter().filter(|(_, shown)| *shown).collect();
        let count = i32::try_from(buttons.len()).unwrap_or(0);
        let start = self.width - count * BUTTON;
        (start..)
            .step_by(BUTTON.unsigned_abs() as usize)
            .zip(buttons)
            .map(|(x, (part, _))| (part, x))
    }

    pub fn part_at(&self, x: f64) -> Part {
        self.buttons()
            .find(|(_, start)| (f64::from(*start)..f64::from(start + BUTTON)).contains(&x))
            .map_or(Part::Title, |(part, _)| part)
    }
}

/// Finding the fonts takes a while, so that waits for the first title bar.
#[derive(Default)]
pub struct Painter {
    fonts: Option<(FontSystem, SwashCache)>,
}

impl Painter {
    pub fn paint(&mut self, bar: &TitleBar) -> Image {
        let background = if bar.active { ACTIVE } else { INACTIVE };
        let ink = if bar.active { INK } else { FAINT_INK };
        let mut picture = Picture::new(bar.width, background);
        let mut text_end = bar.width;
        for (part, x) in bar.buttons() {
            text_end = text_end.min(x);
            let hover = bar.hover == Some(part);
            let color = match part {
                Part::Close if hover => WHITE,
                _ => ink,
            };
            if hover {
                let color = if part == Part::Close {
                    HOVER_CLOSE
                } else {
                    HOVER
                };
                picture.fill(x, 0, BUTTON, HEIGHT, color);
            }
            picture.icon(part, bar.maximized, x + BUTTON / 2, HEIGHT / 2, color);
        }
        self.text(&mut picture, &bar.text, text_end - 2 * MARGIN, ink);
        picture.image
    }

    fn text(&mut self, picture: &mut Picture, text: &str, width: i32, ink: Paint) {
        if width <= 0 || text.is_empty() {
            return;
        }
        let (fonts, glyphs) = self
            .fonts
            .get_or_insert_with(|| (FontSystem::new(), SwashCache::new()));
        #[expect(clippy::cast_precision_loss, reason = "far below the limit")]
        let (width, height) = (width as f32, HEIGHT as f32);
        let mut buffer = Buffer::new(fonts, Metrics::new(TEXT_SIZE, height));
        buffer.set_wrap(Wrap::None);
        buffer.set_ellipsize(Ellipsize::End(EllipsizeHeightLimit::Lines(1)));
        buffer.set_size(Some(width), Some(height));
        let attributes = Attrs::new().weight(Weight::NORMAL);
        let line = text.replace(char::is_control, " ");
        buffer.set_text(&line, &attributes, Shaping::Advanced, None);
        let [r, g, b] = ink;
        buffer.draw(
            fonts,
            glyphs,
            Color::rgb(r, g, b),
            |x, y, width, height, color| {
                let size = |size| i32::try_from(size).unwrap_or(0);
                for y in y..y + size(height) {
                    for x in x..x + size(width) {
                        let paint = [color.r(), color.g(), color.b()];
                        picture.mix(MARGIN + x, y, paint, color.a());
                    }
                }
            },
        );
    }
}

struct Picture {
    image: Image,
}

impl Picture {
    fn new(width: i32, color: Paint) -> Self {
        let [r, g, b] = color;
        let (width, height) = (
            usize::try_from(width).unwrap_or(0),
            HEIGHT.unsigned_abs() as usize,
        );
        Self {
            image: Image {
                width,
                height,
                bytes: [b, g, r, u8::MAX].repeat(width * height),
            },
        }
    }

    fn mix(&mut self, x: i32, y: i32, color: Paint, alpha: u8) {
        let (Ok(x), Ok(y)) = (usize::try_from(x), usize::try_from(y)) else {
            return;
        };
        if x >= self.image.width || y >= self.image.height {
            return;
        }
        let at = (y * self.image.width + x) * BYTES;
        let alpha = u32::from(alpha);
        for (old, new) in self.image.bytes[at..].iter_mut().zip(color.iter().rev()) {
            let value = u32::from(*old) * (255 - alpha) + u32::from(*new) * alpha;
            *old = u8::try_from(value / 255).unwrap_or(u8::MAX);
        }
    }

    fn fill(&mut self, x: i32, y: i32, width: i32, height: i32, color: Paint) {
        for y in y..y + height {
            for x in x..x + width {
                self.mix(x, y, color, u8::MAX);
            }
        }
    }

    /// Ten pixels wide, around a point.
    fn icon(&mut self, part: Part, maximized: bool, x: i32, y: i32, color: Paint) {
        let mut outline = |x: i32, y: i32, size: i32| {
            self.fill(x, y, size, 1, color);
            self.fill(x, y + size - 1, size, 1, color);
            self.fill(x, y, 1, size, color);
            self.fill(x + size - 1, y, 1, size, color);
        };
        match part {
            Part::Title | Part::Edge(_) => {}
            Part::Minimize => self.fill(x - 5, y + 4, 10, 1, color),
            Part::Maximize if maximized => {
                outline(x - 5, y - 2, 7);
                self.fill(x - 2, y - 5, 7, 1, color);
                self.fill(x + 4, y - 5, 1, 7, color);
            }
            Part::Maximize => outline(x - 5, y - 5, 10),
            Part::Close => {
                for step in 0..10 {
                    for (row, alpha) in [(0, u8::MAX), (1, 0x60), (-1, 0x60)] {
                        self.mix(x - 5 + step, y - 5 + step + row, color, alpha);
                        self.mix(x - 5 + step, y + 4 - step + row, color, alpha);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bar(is_dialog: bool, is_resizable: bool) -> TitleBar {
        TitleBar {
            text: "A window".to_owned(),
            width: 400,
            active: true,
            maximized: false,
            is_dialog,
            is_resizable,
            hover: None,
        }
    }

    #[test]
    fn the_buttons_are_where_they_are_drawn() {
        let bar = bar(false, true);
        assert_eq!(bar.part_at(399.0), Part::Close);
        assert_eq!(bar.part_at(363.5), Part::Maximize);
        assert_eq!(bar.part_at(292.0), Part::Minimize);
        assert_eq!(bar.part_at(291.5), Part::Title);
    }

    #[test]
    fn a_window_of_a_fixed_size_has_no_button_for_it() {
        assert_eq!(bar(false, false).part_at(350.0), Part::Minimize);
        assert_eq!(bar(true, true).part_at(350.0), Part::Title);
    }
}
