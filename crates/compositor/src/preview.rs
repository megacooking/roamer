//! The frame that shows an RDP client where a dragged window would go.
//!
//! It is hollow, because without a compositor of its own the client's desktop cannot
//! let anything shine through.

use std::sync::Arc;

use roamer_protocol::stream::{FRAME_COLOR, FRAME_WIDTH};
use smithay::utils::{Logical, Rectangle, Size};

use crate::{
    pixels::{Image, Layer, Pixels},
    present::Frame,
};

/// The parts of it that are not hollow, from the top to the bottom.
pub fn sides(size: Size<i32, Logical>) -> [Rectangle<i32, Logical>; 4] {
    let (width, height) = (FRAME_WIDTH.min(size.w), FRAME_WIDTH.min(size.h));
    let between = (size.h - 2 * height).max(0);
    let side = |x: i32, y: i32, w: i32, h: i32| Rectangle::new((x, y).into(), (w, h).into());
    [
        side(0, 0, size.w, height),
        side(0, height, width, between),
        side(size.w - width, height, width, between),
        side(0, height + between, size.w, height),
    ]
}

pub fn frame(window: u32, size: Size<i32, Logical>) -> Frame {
    let color = Arc::new(Image {
        width: 1,
        height: 1,
        bytes: FRAME_COLOR.to_vec(),
    });
    let sides = sides(size);
    let layer = |area| Layer {
        pixels: Pixels::Image(color.clone()),
        source: Rectangle::from_size((1.0, 1.0).into()),
        area,
        opaque: vec![area],
    };
    Frame {
        window,
        size,
        layers: sides.map(layer).into(),
        title_bar: None,
        damage: sides.into(),
        on_screen: None,
        rate: 60,
    }
}
