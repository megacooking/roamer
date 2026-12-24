//! What Windows and Linux call the things on a clipboard, and how they write
//! them down.

use std::io::Cursor;

use image::{
    ImageDecoder, ImageEncoder, ImageFormat, ImageReader, Limits, RgbImage,
    codecs::{
        bmp::{BmpDecoder, BmpEncoder},
        png::{CompressionType, FilterType, PngEncoder},
    },
};
use ironrdp_cliprdr::pdu::{ClipboardFormat, ClipboardFormatId, ClipboardFormatName};
use roamer_protocol::stream::Content;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Text,
    Html,
    Image,
}

const HTML_NAME: &str = "HTML Format";
/// Names have no fixed number. The client goes by the name.
const HTML: ClipboardFormatId = ClipboardFormatId(0xd010);
const BMP_FILE_HEADER: usize = 14;
/// Without it some apps guess the wrong encoding.
const CHARSET: &str = r#"<meta http-equiv="content-type" content="text/html; charset=utf-8">"#;

impl Kind {
    const ALL: [Self; 3] = [Self::Text, Self::Html, Self::Image];

    pub fn of(format: &ClipboardFormat) -> Option<Self> {
        if format.name().is_some_and(|name| name.value() == HTML_NAME) {
            return Some(Self::Html);
        }
        match format.id() {
            ClipboardFormatId::CF_UNICODETEXT => Some(Self::Text),
            ClipboardFormatId::CF_DIB => Some(Self::Image),
            _ => None,
        }
    }

    /// For the numbers that [`Kind::format`] gives out.
    pub fn of_id(id: ClipboardFormatId) -> Option<Self> {
        let mut kinds = Self::ALL.into_iter();
        kinds.find(|kind| kind.format().id() == id)
    }

    pub fn format(self) -> ClipboardFormat {
        match self {
            Self::Text => ClipboardFormat::new(ClipboardFormatId::CF_UNICODETEXT),
            Self::Html => {
                ClipboardFormat::new(HTML).with_name(ClipboardFormatName::new_static(HTML_NAME))
            }
            Self::Image => ClipboardFormat::new(ClipboardFormatId::CF_DIB),
        }
    }

    /// What Roamer's own viewer calls it.
    pub fn content(self) -> Content {
        match self {
            Self::Text => Content::Text,
            Self::Html => Content::Html,
            Self::Image => Content::Image,
        }
    }

    /// What Linux apps call it. The best comes first.
    pub fn types(self) -> &'static [&'static str] {
        match self {
            Self::Text => &[
                "text/plain;charset=utf-8",
                "UTF8_STRING",
                "text/plain",
                "TEXT",
                "STRING",
            ],
            Self::Html => &["text/html"],
            Self::Image => &["image/png", "image/bmp"],
        }
    }

    pub fn best_of(self, types: &[String]) -> Option<String> {
        let mut names = self.types().iter();
        let name = names.find(|name| types.iter().any(|other| other == *name))?;
        Some((*name).to_owned())
    }

    pub fn all_in(types: &[String]) -> impl Iterator<Item = Self> {
        let kinds = Self::ALL.into_iter();
        kinds.filter(|kind| kind.best_of(types).is_some())
    }
}

impl From<Content> for Kind {
    fn from(content: Content) -> Self {
        match content {
            Content::Text => Self::Text,
            Content::Html => Self::Html,
            Content::Image => Self::Image,
        }
    }
}

/// What the client's app wants, as `name` says, from what another Linux app has written.
/// Only pictures may need a change.
pub fn from_viewer(kind: Kind, name: &str, data: Vec<u8>) -> Option<Vec<u8>> {
    if kind != Kind::Image {
        return Some(data);
    }
    let format = image_format(name);
    if image::guess_format(&data).ok()? == format {
        return Some(data);
    }
    write_image(&read_image(&data)?, format)
}

/// What an app has written, for Roamer's own viewer.
pub fn for_viewer(kind: Kind, data: Vec<u8>) -> Option<Vec<u8>> {
    from_viewer(kind, "image/png", data)
}

/// For RDP.
pub fn to_client(kind: Kind, data: &[u8]) -> Option<Vec<u8>> {
    match kind {
        Kind::Text => {
            let text = String::from_utf8_lossy(data);
            let text = text.trim_end_matches('\0').replace("\r\n", "\n");
            let text = text.replace('\n', "\r\n") + "\0";
            Some(text.encode_utf16().flat_map(u16::to_le_bytes).collect())
        }
        Kind::Html => Some(html_to_client(&String::from_utf8_lossy(data))),
        Kind::Image => image_to_client(data),
    }
}

/// For RDP. `name` is the type that the app wants.
pub fn to_app(kind: Kind, name: &str, data: &[u8]) -> Option<Vec<u8>> {
    match kind {
        Kind::Text => {
            let units = data
                .as_chunks::<2>()
                .0
                .iter()
                .copied()
                .map(u16::from_le_bytes);
            let units: Vec<u16> = units.take_while(|unit| *unit != 0).collect();
            let text = String::from_utf16_lossy(&units).replace("\r\n", "\n");
            Some(text.into_bytes())
        }
        Kind::Html => html_to_app(data),
        Kind::Image => image_to_app(name, data),
    }
}

fn html_to_client(html: &str) -> Vec<u8> {
    let header = |numbers: [usize; 4]| {
        let [start, end, fragment, fragment_end] = numbers;
        format!(
            "Version:0.9\r\nStartHTML:{start:010}\r\nEndHTML:{end:010}\r\n\
             StartFragment:{fragment:010}\r\nEndFragment:{fragment_end:010}\r\n"
        )
    };
    let (before, after) = (
        "<html><body>\r\n<!--StartFragment-->",
        "<!--EndFragment-->\r\n</body></html>",
    );
    let start = header([0; 4]).len();
    let fragment = start + before.len();
    let fragment_end = fragment + html.len();
    let end = fragment_end + after.len();
    let header = header([start, end, fragment, fragment_end]);
    format!("{header}{before}{html}{after}\0").into_bytes()
}

fn html_to_app(data: &[u8]) -> Option<Vec<u8>> {
    let text = String::from_utf8_lossy(data);
    let number = |name: &str| -> Option<usize> {
        let mut lines = text.lines().take_while(|line| !line.starts_with('<'));
        let line = lines.find_map(|line| line.strip_prefix(name))?;
        line.trim().parse().ok()
    };
    let part = data.get(number("StartFragment:")?..number("EndFragment:")?)?;
    Some([CHARSET.as_bytes(), part].concat())
}

fn limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits
}

fn image_to_client(data: &[u8]) -> Option<Vec<u8>> {
    let mut file = write_image(&read_image(data)?, ImageFormat::Bmp)?;
    Some(file.split_off(BMP_FILE_HEADER))
}

fn read_image(data: &[u8]) -> Option<RgbImage> {
    let mut reader = ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .ok()?;
    reader.limits(limits());
    let image = reader.decode().ok()?.into_rgba8();
    // Not every app looks at the transparency of a bitmap.
    let on_white = |pixel: &image::Rgba<u8>| {
        let [red, green, blue, alpha] = pixel.0.map(u32::from);
        [red, green, blue]
            .map(|value| ((value * alpha + 255 * (255 - alpha) + 127) / 255).to_le_bytes()[0])
    };
    let pixels = image.pixels().flat_map(on_white).collect();
    RgbImage::from_raw(image.width(), image.height(), pixels)
}

fn image_format(name: &str) -> ImageFormat {
    if name == "image/png" {
        ImageFormat::Png
    } else {
        ImageFormat::Bmp
    }
}

fn image_to_app(name: &str, data: &[u8]) -> Option<Vec<u8>> {
    let mut decoder = BmpDecoder::new_without_file_header(Cursor::new(data)).ok()?;
    decoder.set_limits(limits()).ok()?;
    let image = image::DynamicImage::from_decoder(decoder).ok()?.into_rgb8();
    write_image(&image, image_format(name))
}

fn write_image(image: &RgbImage, format: ImageFormat) -> Option<Vec<u8>> {
    let mut file = Vec::new();
    let (width, height, colors) = (
        image.width(),
        image.height(),
        image::ExtendedColorType::Rgb8,
    );
    let result = if format == ImageFormat::Png {
        PngEncoder::new_with_quality(&mut file, CompressionType::Fast, FilterType::Adaptive)
            .write_image(image, width, height, colors)
    } else {
        BmpEncoder::new(&mut file).write_image(image, width, height, colors)
    };
    result.ok().map(|()| file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_goes_there_and_back() {
        let text = "Grüße 🙂\nsecond line\r\nthird";
        let sent = to_client(Kind::Text, text.as_bytes()).unwrap();
        assert!(sent.ends_with(&[0, 0]));
        let units: Vec<u16> = sent
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_le_bytes)
            .collect();
        assert_eq!(
            String::from_utf16(&units).unwrap(),
            "Grüße 🙂\r\nsecond line\r\nthird\0"
        );
        let back = to_app(Kind::Text, "text/plain", &sent).unwrap();
        assert_eq!(back, "Grüße 🙂\nsecond line\nthird".as_bytes());
    }

    #[test]
    fn html_offsets_fit() {
        let html = "<b>Grüße</b>";
        let sent = html_to_client(html);
        assert_eq!(
            html_to_app(&sent).unwrap(),
            format!("{CHARSET}{html}").as_bytes()
        );
        assert_eq!(
            html_to_app(b"StartFragment:5\r\nEndFragment:999\r\n<b>"),
            None
        );
        assert_eq!(
            html_to_app(b"StartFragment:9\r\nEndFragment:2\r\n<b>"),
            None
        );
        assert_eq!(html_to_app(b"nothing"), None);
    }

    #[test]
    fn pictures_go_there_and_back() {
        let image = RgbImage::from_fn(5, 3, |x, y| {
            let [x, y] = [x, y].map(|value| value.to_le_bytes()[0]);
            image::Rgb([x * 50, y * 80, 7])
        });
        let png = write_image(&image, ImageFormat::Png).unwrap();
        let sent = image_to_client(&png).unwrap();
        for name in ["image/png", "image/bmp"] {
            let back = image_to_app(name, &sent).unwrap();
            assert_eq!(image::load_from_memory(&back).unwrap().into_rgb8(), image);
        }
        assert_eq!(image_to_app("image/png", b"nothing"), None);
        assert_eq!(image_to_client(b"nothing"), None);
    }

    #[test]
    fn a_viewer_gets_only_pictures_changed() {
        let image = RgbImage::from_pixel(2, 2, image::Rgb([1, 2, 3]));
        let png = write_image(&image, ImageFormat::Png).unwrap();
        let same = from_viewer(Kind::Image, "image/png", png.clone());
        assert_eq!(same, Some(png.clone()));
        let bmp = from_viewer(Kind::Image, "image/bmp", png).unwrap();
        assert_eq!(image::guess_format(&bmp).unwrap(), ImageFormat::Bmp);
        assert_eq!(read_image(&bmp).unwrap(), image);
        let html = from_viewer(Kind::Html, "text/html", b"<b>".to_vec());
        assert_eq!(html, Some(b"<b>".to_vec()));
        assert_eq!(from_viewer(Kind::Image, "image/png", vec![1]), None);
    }

    #[test]
    fn the_best_type_is_taken() {
        let types = ["STRING", "x-special/files", "UTF8_STRING"].map(str::to_owned);
        assert_eq!(Kind::Text.best_of(&types).unwrap(), "UTF8_STRING");
        assert_eq!(Kind::all_in(&types).collect::<Vec<_>>(), [Kind::Text]);
        for kind in Kind::ALL {
            assert_eq!(Kind::of(&kind.format()), Some(kind));
            assert_eq!(Kind::of_id(kind.format().id()), Some(kind));
        }
    }
}
