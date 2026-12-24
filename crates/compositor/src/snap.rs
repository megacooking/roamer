//! Where windows snap to: the halves and quarters of a screen, or all of it.

use smithay::{
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel,
    utils::{Logical, Point, Rectangle, Size},
};

/// So near to the left or the right edge of a screen the pointer is at it.
const SIDE: i32 = 16;
/// The same for the top. It is less, because title bars are there.
const TOP: i32 = 3;
/// This part of an edge, at both ends, belongs to the corners.
const CORNER: i32 = 4;

/// A monitor of the client.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Screen {
    pub area: Rectangle<i32, Logical>,
    /// What the panels leave free of it.
    pub room: Rectangle<i32, Logical>,
}

impl Screen {
    /// Without panels.
    pub fn new(area: Rectangle<i32, Logical>) -> Self {
        Self { area, room: area }
    }
}

/// How far the frame that the client's desktop draws reaches beyond a window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Frame {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Frame {
    /// A window with its frame.
    pub fn around(self, area: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
        let more = Size::from((self.left + self.right, self.top + self.bottom));
        Rectangle::new(
            area.loc - Point::from((self.left, self.top)),
            area.size + more,
        )
    }

    /// The window in a frame.
    pub fn inside(self, area: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
        let (width, height) = (
            area.size.w - self.left - self.right,
            area.size.h - self.top - self.bottom,
        );
        Rectangle::new(
            area.loc + Point::from((self.left, self.top)),
            (width.max(1), height.max(1)).into(),
        )
    }
}

/// The edges of a screen that a window reaches. With two that meet it has a quarter,
/// and with three a half.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Edges {
    pub left: bool,
    pub right: bool,
    pub top: bool,
    pub bottom: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Part(Edges),
    Whole,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arrow {
    Left,
    Right,
    Up,
    Down,
}

impl Edges {
    pub const LEFT: Self = Self::new(true, false, true, true);
    pub const RIGHT: Self = Self::new(false, true, true, true);
    pub const TOP: Self = Self::new(true, true, true, false);
    pub const BOTTOM: Self = Self::new(true, true, false, true);

    const fn new(left: bool, right: bool, top: bool, bottom: bool) -> Self {
        Self {
            left,
            right,
            top,
            bottom,
        }
    }

    /// The edges that a window touches. One alone does not count, because a window can
    /// also be moved there.
    pub fn touched(area: Rectangle<i32, Logical>, room: Rectangle<i32, Logical>) -> Option<Self> {
        let (end, room_end) = (area.loc + area.size, room.loc + room.size);
        let edges = Self::new(
            area.loc.x == room.loc.x,
            end.x == room_end.x,
            area.loc.y == room.loc.y,
            end.y == room_end.y,
        );
        let count = [edges.left, edges.right, edges.top, edges.bottom];
        (count.into_iter().filter(|touches| *touches).count() > 1).then_some(edges)
    }

    pub fn states(self) -> [(xdg_toplevel::State, bool); 4] {
        [
            (xdg_toplevel::State::TiledLeft, self.left),
            (xdg_toplevel::State::TiledRight, self.right),
            (xdg_toplevel::State::TiledTop, self.top),
            (xdg_toplevel::State::TiledBottom, self.bottom),
        ]
    }

    /// The part of the room that lies at these edges.
    pub fn part(self, room: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
        let (left, width) = part(self.left, self.right, room.loc.x, room.size.w);
        let (top, height) = part(self.top, self.bottom, room.loc.y, room.size.h);
        Rectangle::new((left, top).into(), (width, height).into())
    }

    /// Where a window of this size goes, if it does not have the size of the part.
    pub fn place(
        self,
        room: Rectangle<i32, Logical>,
        size: Size<i32, Logical>,
    ) -> Point<i32, Logical> {
        let part = self.part(room);
        let mut place = part.loc;
        if self.right && !self.left {
            place.x += part.size.w - size.w;
        }
        if self.bottom && !self.top {
            place.y += part.size.h - size.h;
        }
        // The top left matters most, because the title bar is there.
        (place.x.max(room.loc.x), place.y.max(room.loc.y)).into()
    }

    /// What an arrow key makes of it. Nothing if the window is free again.
    pub fn after(now: Option<Self>, arrow: Arrow) -> Option<Self> {
        let half = match arrow {
            Arrow::Left => Self::LEFT,
            Arrow::Right => Self::RIGHT,
            Arrow::Up => Self::TOP,
            Arrow::Down => Self::BOTTOM,
        };
        let Some(now) = now.filter(|now| *now != half) else {
            return now.is_none().then_some(half);
        };
        let (mut across, mut down) = ((now.left, now.right), (now.top, now.bottom));
        let (axis, wanted) = match arrow {
            Arrow::Left | Arrow::Right => (&mut across, (half.left, half.right)),
            Arrow::Up | Arrow::Down => (&mut down, (half.top, half.bottom)),
        };
        if *axis == (true, true) {
            // From a half to one of its quarters.
            *axis = wanted;
        } else if *axis != wanted {
            // From a quarter back to the half, or from one half to the other.
            let is_quarter = now.part_count() == 2;
            *axis = if is_quarter { (true, true) } else { wanted };
        }
        Some(Self::new(across.0, across.1, down.0, down.1))
    }

    fn part_count(self) -> usize {
        let edges = [self.left, self.right, self.top, self.bottom];
        edges.into_iter().filter(|edge| *edge).count()
    }
}

/// The first half of a length, the second, or all of it.
fn part(first: bool, second: bool, start: i32, length: i32) -> (i32, i32) {
    let half = length / 2;
    match (first, second) {
        (true, false) => (start, half),
        (false, true) => (start + half, length - half),
        _ => (start, length),
    }
}

/// What a size becomes within the limits of the app. Zero is no limit.
pub fn within(
    size: Size<i32, Logical>,
    (min, max): (Size<i32, Logical>, Size<i32, Logical>),
) -> Size<i32, Logical> {
    let within = |length: i32, min: i32, max: i32| {
        let length = if max > 0 { length.min(max) } else { length };
        length.max(min)
    };
    Size::from((within(size.w, min.w, max.w), within(size.h, min.h, max.h)))
}

/// The screen with this position, or else the nearest.
pub fn screen_at(screens: &[Screen], at: Point<i32, Logical>) -> Option<Screen> {
    let away = |screen: &&Screen| {
        let nearest = at.constrain(screen.area);
        let way = at - nearest;
        i64::from(way.x).pow(2) + i64::from(way.y).pow(2)
    };
    screens.iter().min_by_key(away).copied()
}

/// Where a window goes that the user lets go of here.
pub fn target(
    pointer: Point<i32, Logical>,
    screens: &[Screen],
) -> Option<(Place, Rectangle<i32, Logical>)> {
    let Screen { area, room } = screen_at(screens, pointer)?;
    // The user may be on the way to the next screen.
    let is_end = |way: Point<i32, Logical>| {
        let beyond = |screen: &Screen| screen.area != area && screen.area.contains(pointer + way);
        !screens.iter().any(beyond)
    };
    let (from_left, from_right) = (
        pointer.x - room.loc.x,
        room.loc.x + room.size.w - 1 - pointer.x,
    );
    let from_top = pointer.y - room.loc.y;
    let left = from_left < SIDE && is_end((-area.size.w.min(2 * SIDE), 0).into());
    let right = from_right < SIDE && is_end((area.size.w.min(2 * SIDE), 0).into());
    let place = if left || right {
        let corner = room.size.h / CORNER;
        let (top, bottom) = (from_top < corner, from_top >= room.size.h - corner);
        let is_side = !top && !bottom;
        Place::Part(Edges::new(left, !left, top || is_side, bottom || is_side))
    } else if from_top < TOP && is_end((0, -2 * SIDE).into()) {
        Place::Whole
    } else {
        return None;
    };
    Some((place, room))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_goes_around_a_window() {
        let frame = Frame {
            left: 1,
            top: 30,
            right: 1,
            bottom: 2,
        };
        let window = Rectangle::new((10, 50).into(), (100, 200).into());
        let whole = Rectangle::new((9, 20).into(), (102, 232).into());
        assert_eq!(frame.around(window), whole);
        assert_eq!(frame.inside(whole), window);
    }

    fn rectangle(x: i32, y: i32, width: i32, height: i32) -> Rectangle<i32, Logical> {
        Rectangle::new((x, y).into(), (width, height).into())
    }

    /// 30 pixels at the top belong to a panel.
    fn screen(x: i32) -> Screen {
        Screen {
            area: rectangle(x, 0, 1920, 1080),
            room: rectangle(x, 30, 1920, 1050),
        }
    }

    fn at(x: i32, y: i32, screens: &[Screen]) -> Option<Rectangle<i32, Logical>> {
        let (place, room) = target((x, y).into(), screens)?;
        Some(match place {
            Place::Part(edges) => edges.part(room),
            Place::Whole => room,
        })
    }

    #[test]
    fn the_edge_decides() {
        let one = [screen(0)];
        assert_eq!(at(0, 500, &one), Some(rectangle(0, 30, 960, 1050)));
        assert_eq!(at(1919, 500, &one), Some(rectangle(960, 30, 960, 1050)));
        assert_eq!(at(0, 0, &one), Some(rectangle(0, 30, 960, 525)));
        assert_eq!(at(1919, 40, &one), Some(rectangle(960, 30, 960, 525)));
        assert_eq!(at(3, 1079, &one), Some(rectangle(0, 555, 960, 525)));
        assert_eq!(at(1919, 1079, &one), Some(rectangle(960, 555, 960, 525)));
        assert_eq!(at(900, 0, &one), Some(rectangle(0, 30, 1920, 1050)));
        assert_eq!(at(900, 31, &one), Some(rectangle(0, 30, 1920, 1050)));
        for (x, y) in [(900, 40), (900, 1079), (100, 500), (1800, 500)] {
            assert_eq!(at(x, y, &one), None, "{x} {y}");
        }
    }

    #[test]
    fn there_is_no_edge_between_two_screens() {
        let two = [screen(0), screen(1920)];
        assert_eq!(at(1919, 500, &two), None);
        assert_eq!(at(1920, 500, &two), None);
        assert_eq!(at(3839, 500, &two), Some(rectangle(2880, 30, 960, 1050)));
        assert_eq!(at(2500, 0, &two), Some(rectangle(1920, 30, 1920, 1050)));
        // The second one begins further down.
        let mut low = screen(1920);
        low.area.loc.y += 600;
        low.room.loc.y += 600;
        assert!(at(1919, 300, &[screen(0), low]).is_some());
    }

    #[test]
    fn an_odd_screen_is_covered() {
        let room = rectangle(0, 0, 1367, 767);
        let (left, right) = (Edges::LEFT.part(room), Edges::RIGHT.part(room));
        assert_eq!(left.size.w + right.size.w, 1367);
        assert_eq!(right.loc.x, left.size.w);
    }

    #[test]
    fn a_window_that_does_not_fit_stays_at_its_corner() {
        let room = rectangle(0, 30, 1000, 800);
        let edges = Edges::new(false, true, false, true);
        assert_eq!(edges.place(room, (400, 300).into()), (600, 530).into());
        assert_eq!(edges.place(room, (700, 300).into()), (300, 530).into());
        assert_eq!(
            Edges::RIGHT.place(room, (700, 900).into()),
            (300, 30).into()
        );
        assert_eq!(edges.place(room, (1200, 900).into()), (0, 30).into());
    }

    #[test]
    fn sizes_have_limits() {
        let size = |width: i32, height: i32| Size::from((width, height));
        let limits = (size(300, 0), size(0, 200));
        assert_eq!(within(size(100, 500), limits), size(300, 200));
        assert_eq!(within(size(400, 100), limits), size(400, 100));
    }

    #[test]
    fn arrows_combine() {
        let press = |arrows: &[Arrow]| {
            arrows
                .iter()
                .fold(None, |now, arrow| Edges::after(now, *arrow))
        };
        use Arrow::{Down, Left, Right, Up};
        assert_eq!(press(&[Left]), Some(Edges::LEFT));
        assert_eq!(press(&[Left, Right]), Some(Edges::RIGHT));
        assert_eq!(press(&[Left, Left]), None);
        let top_left = Some(Edges::new(true, false, true, false));
        assert_eq!(press(&[Left, Up]), top_left);
        assert_eq!(press(&[Up, Left]), top_left);
        assert_eq!(press(&[Left, Up, Up]), top_left);
        assert_eq!(press(&[Left, Up, Down]), Some(Edges::LEFT));
        assert_eq!(press(&[Left, Up, Right]), Some(Edges::TOP));
        assert_eq!(press(&[Up, Down]), Some(Edges::BOTTOM));
    }

    #[test]
    fn a_snapped_window_is_told_from_one_that_was_moved() {
        let room = rectangle(0, 30, 1000, 700);
        let edges = |window| Edges::touched(window, room);
        assert_eq!(edges(rectangle(0, 30, 500, 700)), Some(Edges::LEFT));
        let corner = Some(Edges::new(false, true, false, true));
        assert_eq!(edges(rectangle(500, 380, 500, 350)), corner);
        assert_eq!(edges(rectangle(0, 100, 500, 300)), None);
    }
}
