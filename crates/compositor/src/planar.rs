//! Lossless pictures in the planar format of RDP 6.

use ironrdp_egfx::server::PlanarRegion;
use ironrdp_graphics::rdp6::{BgrAChannels, BitmapStreamEncoder};
use ironrdp_pdu::geometry::ExclusiveRectangle;
use smithay::utils::{Logical, Rectangle};

use crate::pixels::{BYTES, Canvas};

/// Small enough for the client to show the first ones while more arrive. Its
/// decoder also takes nothing that is larger than the desktop.
const TILE: (i32, i32) = (512, 64);

/// Splits an area into small ones.
pub fn tiles(area: Rectangle<i32, Logical>) -> impl Iterator<Item = Rectangle<i32, Logical>> {
    let starts = |start: i32, length: i32, step: i32| {
        (start..start + length).step_by(usize::try_from(step).expect("positive"))
    };
    starts(area.loc.y, area.size.h, TILE.1).flat_map(move |y| {
        starts(area.loc.x, area.size.w, TILE.0)
            .filter_map(move |x| Rectangle::new((x, y).into(), TILE.into()).intersection(area))
    })
}

/// `area` must lie in the canvas and must not be empty.
pub fn region(canvas: &Canvas, area: Rectangle<i32, Logical>) -> PlanarRegion {
    PlanarRegion {
        destination: rectangle(area),
        bitmap_data: encode(canvas, area),
        alpha: None,
    }
}

pub fn rectangle(area: Rectangle<i32, Logical>) -> ExclusiveRectangle {
    let edge = |value: i32| u16::try_from(value).expect("inside a window");
    ExclusiveRectangle {
        left: edge(area.loc.x),
        top: edge(area.loc.y),
        right: edge(area.loc.x + area.size.w),
        bottom: edge(area.loc.y + area.size.h),
    }
}

fn encode(canvas: &Canvas, area: Rectangle<i32, Logical>) -> Vec<u8> {
    let positive = |value| usize::try_from(value).expect("inside the canvas");
    let (x, y) = (positive(area.loc.x), positive(area.loc.y));
    let (width, height) = (positive(area.size.w), positive(area.size.h));
    let mut bytes = Vec::with_capacity(width * height * BYTES);
    for y in y..y + height {
        bytes.extend_from_slice(canvas.row(y, x..x + width));
    }
    let opaque = bytes
        .as_chunks::<BYTES>()
        .0
        .iter()
        .all(|pixel| pixel[3] == u8::MAX);
    // The worst case adds a byte for every 15, in every plane and row.
    let mut encoded = vec![0; 2 + BYTES * height * (width + width / 15 + 2)];
    let mut encoder = BitmapStreamEncoder::new(width, height);
    let length = if opaque {
        encoder.encode_bitmap::<BgrAChannels>(&bytes, &mut encoded, true)
    } else {
        encoder.encode_bitmap_alpha::<BgrAChannels>(&bytes, &mut encoded, true)
    };
    encoded.truncate(length.expect("the buffer is large enough"));
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiles_cover_the_area() {
        let area = Rectangle::new((5, 10).into(), (600, 130).into());
        let tiles: Vec<_> = tiles(area).collect();
        assert_eq!(tiles.len(), 6);
        let last = Rectangle::new((517, 138).into(), (88, 2).into());
        assert_eq!(tiles[5], last);
    }
}
