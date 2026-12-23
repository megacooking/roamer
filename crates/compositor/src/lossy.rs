//! Which parts of a window the client has only roughly, and when to send them
//! again as they are.

use std::time::{Duration, Instant};

use smithay::utils::{Logical, Rectangle, Size};

pub const TILE: i32 = 64;
/// What did not change for so long is worth the effort.
const CALM: Duration = Duration::from_millis(150);
/// A frame with fewer new pixels is small enough without any loss.
const LARGE: i32 = 48 * 1024;
/// Large frames that are further apart do not belong together.
const PAUSE: Duration = Duration::from_millis(250);
/// The first large frames may be the only ones.
const PATIENCE: u32 = 2;

#[derive(Default)]
pub struct Lossy {
    columns: i32,
    rows: i32,
    /// When each tile was sent roughly. Nothing if the client has it exactly.
    tiles: Vec<Option<Instant>>,
    large: u32,
    last_large: Option<Instant>,
}

impl Lossy {
    pub fn resize(&mut self, size: Size<i32, Logical>) {
        (self.columns, self.rows) = grid(size);
        let length = usize::try_from(self.columns * self.rows).unwrap_or(0);
        self.tiles.clear();
        self.tiles.resize(length, None);
    }

    /// Whether a frame with these new pixels should be video.
    pub fn is_video(&mut self, damage: &[Rectangle<i32, Logical>], now: Instant) -> bool {
        let pixels: i32 = damage.iter().map(|area| area.size.w * area.size.h).sum();
        if pixels < LARGE {
            return false;
        }
        let goes_on = self.last_large.is_some_and(|last| now - last < PAUSE);
        self.large = if goes_on { self.large + 1 } else { 1 };
        self.last_large = Some(now);
        self.large > PATIENCE
    }

    /// The tiles that an area touches.
    fn touched(&self, area: Rectangle<i32, Logical>) -> impl Iterator<Item = usize> + use<> {
        let columns = self.columns;
        let last = area.loc + area.size;
        let across = area.loc.x / TILE..((last.x + TILE - 1) / TILE).min(columns);
        let down = area.loc.y / TILE..((last.y + TILE - 1) / TILE).min(self.rows);
        down.flat_map(move |row| across.clone().map(move |column| row * columns + column))
            .filter_map(|tile| usize::try_from(tile).ok())
    }

    pub fn sent_roughly(&mut self, area: Rectangle<i32, Logical>, now: Instant) {
        for tile in self.touched(area) {
            self.tiles[tile] = Some(now);
        }
    }

    /// Takes up to `most` tiles that have been calm for long enough.
    pub fn take_calm(&mut self, now: Instant, most: usize) -> Vec<Rectangle<i32, Logical>> {
        let mut calm = Vec::new();
        for (tile, sent) in self.tiles.iter_mut().enumerate() {
            if calm.len() < most && sent.is_some_and(|at| at + CALM <= now) {
                *sent = None;
                let tile = i32::try_from(tile).unwrap_or(0);
                let position = (tile % self.columns * TILE, tile / self.columns * TILE);
                calm.push(Rectangle::new(position.into(), (TILE, TILE).into()));
            }
        }
        join(calm)
    }

    /// When there is something to take.
    pub fn next(&self) -> Option<Instant> {
        self.tiles.iter().flatten().min().map(|at| *at + CALM)
    }
}

/// The number of columns and rows of tiles.
pub fn grid(size: Size<i32, Logical>) -> (i32, i32) {
    let count = |length: i32| (length + TILE - 1) / TILE;
    (count(size.w), count(size.h))
}

/// Splits an area where the tiles meet.
pub fn tiles(area: Rectangle<i32, Logical>) -> impl Iterator<Item = Rectangle<i32, Logical>> {
    let end = area.loc + area.size;
    let starts = |from: i32, to: i32| {
        let first = from / TILE;
        (first..(to + TILE - 1) / TILE).map(|tile| tile * TILE)
    };
    starts(area.loc.y, end.y).flat_map(move |y| {
        starts(area.loc.x, end.x).filter_map(move |x| {
            Rectangle::new((x, y).into(), (TILE, TILE).into()).intersection(area)
        })
    })
}

/// Makes one area of neighbors in a row, and of such rows if they are alike.
pub fn join(
    tiles: impl IntoIterator<Item = Rectangle<i32, Logical>>,
) -> Vec<Rectangle<i32, Logical>> {
    let mut joined: Vec<Rectangle<i32, Logical>> = Vec::new();
    for tile in tiles {
        match joined.last_mut() {
            Some(last)
                if last.loc.y == tile.loc.y
                    && last.size.h == tile.size.h
                    && last.loc.x + last.size.w == tile.loc.x =>
            {
                last.size.w += tile.size.w;
            }
            _ => joined.push(tile),
        }
    }
    let mut areas: Vec<Rectangle<i32, Logical>> = Vec::new();
    for row in joined {
        let above = areas.iter_mut().find(|above| {
            above.loc.x == row.loc.x
                && above.size.w == row.size.w
                && above.loc.y + above.size.h == row.loc.y
        });
        match above {
            Some(above) => above.size.h += row.size.h,
            None => areas.push(row),
        }
    }
    areas
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Logical> {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    #[test]
    fn what_calms_down_is_sent_again_once() {
        let mut lossy = Lossy::default();
        lossy.resize((300, 200).into());
        let now = Instant::now();
        lossy.sent_roughly(area(10, 10, 100, 20), now);
        assert!(lossy.take_calm(now, 100).is_empty());
        let later = lossy.next().expect("it has to be sent later");
        lossy.sent_roughly(area(70, 10, 10, 10), later);
        let calm = lossy.take_calm(later, 100);
        assert_eq!(calm, [area(0, 0, TILE, TILE)], "the other one still moves");
        let calm = lossy.take_calm(lossy.next().expect("the other one"), 100);
        assert_eq!(calm, [area(TILE, 0, TILE, TILE)]);
        assert_eq!(lossy.next(), None);
    }

    #[test]
    fn only_large_changes_that_go_on_are_video() {
        let mut lossy = Lossy::default();
        let mut now = Instant::now();
        let mut frame = |size, wait| {
            now += Duration::from_millis(wait);
            lossy.is_video(&[area(0, 0, size, size)], now)
        };
        assert!((0..100).all(|_| !frame(40, 16)), "typing");
        assert!((0..100).all(|_| !frame(1000, 400)), "turning pages");
        let video: Vec<_> = (0..5).map(|_| frame(1000, 16)).collect();
        assert_eq!(video, [false, true, true, true, true]);
    }

    #[test]
    fn joined_tiles_are_the_area_again() {
        let whole = area(10, 20, 300, 200);
        assert_eq!(join(tiles(whole)), [whole]);
    }
}
