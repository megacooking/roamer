//! The windows of a session, and what is new in each of them.

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use smithay::{
    backend::renderer::utils::{CommitCounter, RendererSurfaceStateUserData, SurfaceView},
    desktop::{
        WindowSurfaceType,
        utils::{bbox_from_surface_tree, under_from_surface_tree},
    },
    reexports::wayland_server::{Resource, backend::ObjectId, protocol::wl_surface::WlSurface},
    utils::{Logical, Point, Rectangle, Size},
    wayland::{
        compositor::{TraversalAction, with_states, with_surface_tree_upward},
        shell::xdg::{PopupSurface, SurfaceCachedState, ToplevelSurface},
    },
};

use crate::{
    pixels::{Layer, Pixels},
    present::Frame,
    shown::{Mode, Role, Shown, Told},
};

pub enum Kind {
    Toplevel(ToplevelSurface),
    Popup(PopupSurface),
}

pub struct Window {
    pub id: u32,
    pub kind: Kind,
    /// The window that this one belongs to.
    pub owner: Option<u32>,
    /// Of a popup, this is relative to its owner.
    pub position: Point<i32, Logical>,
    /// Without what the app has drawn around it, such as a shadow. It is empty
    /// as long as there is nothing to show.
    pub size: Size<i32, Logical>,
    pub mode: Mode,
    pub title: String,
    /// Where to go back to from another mode.
    pub normal: Option<Rectangle<i32, Logical>>,
    pub told: Option<Told>,
    /// Until then the app may still take the size that the client has given.
    pub resizing: Option<Instant>,
    /// What the presenter has of every surface.
    presented: HashMap<ObjectId, (CommitCounter, Rectangle<i32, Logical>)>,
    /// Something was committed since the last frame.
    pub changed: bool,
    /// The presenter still works on a frame.
    pub busy: bool,
    /// Not before this time comes the next frame.
    pub due: Instant,
}

impl Window {
    pub fn new(id: u32, kind: Kind) -> Self {
        Self {
            id,
            kind,
            owner: None,
            position: Point::default(),
            size: Size::default(),
            mode: Mode::Normal,
            title: String::new(),
            normal: None,
            told: None,
            resizing: None,
            presented: HashMap::new(),
            changed: false,
            busy: false,
            due: Instant::now(),
        }
    }

    pub fn surface(&self) -> Option<WlSurface> {
        match &self.kind {
            Kind::Toplevel(toplevel) => Some(toplevel.wl_surface().clone()),
            Kind::Popup(popup) => Some(popup.wl_surface().clone()),
        }
    }

    pub fn is_popup(&self) -> bool {
        matches!(self.kind, Kind::Popup(_))
    }

    pub fn is_shown(&self) -> bool {
        !self.size.is_empty()
    }

    /// The part of the surface that is the window itself.
    pub fn geometry(&self) -> Rectangle<i32, Logical> {
        let Some(surface) = self.surface() else {
            return Rectangle::default();
        };
        let whole = bbox_from_surface_tree(&surface, (0, 0));
        let chosen = with_states(&surface, |states| {
            let mut state = states.cached_state.get::<SurfaceCachedState>();
            state.current().geometry
        });
        chosen
            .and_then(|area| area.intersection(whole))
            .unwrap_or(whole)
    }

    /// `area` is where the window is on the desktop.
    pub fn shown(&self, mut area: Rectangle<i32, Logical>) -> Shown {
        if let (Some(_), Some(told)) = (self.resizing, &self.told) {
            area.size = told.shown.area.size;
        }
        Shown {
            area,
            mode: self.mode,
            role: match (self.is_popup(), self.owner) {
                (true, _) => Role::Popup,
                (false, Some(_)) => Role::Dialog,
                (false, None) => Role::Window,
            },
            title: self.title.clone(),
            owner: self.owner,
        }
    }

    /// Finds the surface at a position relative to the window, and where that
    /// surface begins.
    pub fn surface_at(
        &self,
        position: Point<f64, Logical>,
    ) -> Option<(WlSurface, Point<f64, Logical>)> {
        let geometry = self.geometry();
        let mut inside = position;
        if matches!(self.kind, Kind::Toplevel(_)) && self.mode == Mode::Normal {
            let start = Point::default() - geometry.loc;
            let whole = bbox_from_surface_tree(&self.surface()?, start);
            inside = onto_border(position, whole, self.size);
        }
        let (surface, start) = under_from_surface_tree(
            &self.surface()?,
            inside,
            Point::default() - geometry.loc,
            WindowSurfaceType::ALL,
        )?;
        Some((surface, start.to_f64() + (position - inside)))
    }

    /// The client has forgotten everything.
    pub fn forget(&mut self) {
        self.told = None;
        self.presented.clear();
        self.changed = true;
    }

    /// Collects what is new since the last frame.
    pub fn frame(&mut self) -> Option<Frame> {
        let start = Point::default() - self.geometry().loc;
        let mut layers = Vec::new();
        let mut damage = Vec::new();
        let mut presented = HashMap::with_capacity(self.presented.len());
        with_surface_tree_upward(
            &self.surface()?,
            start,
            |_, states, parent: &Point<i32, Logical>| {
                let data = states.data_map.get::<RendererSurfaceStateUserData>();
                let view = data.and_then(|data| data.lock().ok()?.view());
                match view {
                    Some(view) => TraversalAction::DoChildren(*parent + view.offset),
                    None => TraversalAction::SkipChildren,
                }
            },
            |surface, states, parent| {
                let Some(data) = states.data_map.get::<RendererSurfaceStateUserData>() else {
                    return;
                };
                let Ok(state) = data.lock() else { return };
                let (Some(view), Some(buffer)) = (state.view(), state.buffer()) else {
                    return;
                };
                let area = Rectangle::new(*parent + view.offset, view.dst);
                let old = self.presented.get(&surface.id());
                match old {
                    Some((commit, old)) if *old == area => {
                        let changes = state.damage_since(Some(*commit));
                        let (scale, transform) = (state.buffer_scale(), state.buffer_transform());
                        damage.extend(changes.iter().filter_map(|change| {
                            let size = state.buffer_size()?.to_buffer(scale, transform);
                            let change = change.to_logical(scale, transform, &size);
                            project(change.to_f64(), &view, area)
                        }));
                    }
                    Some((_, old)) => damage.extend([*old, area]),
                    None => damage.push(area),
                }
                presented.insert(surface.id(), (state.current_commit(), area));
                let scale = f64::from(state.buffer_scale());
                layers.push(Layer {
                    pixels: Pixels::Buffer(buffer.clone()),
                    source: Rectangle::new(
                        view.src.loc.upscale(scale),
                        view.src.size.upscale(scale),
                    ),
                    area,
                });
            },
            |_, _, _| true,
        );
        // A surface that is gone uncovers what was below it.
        for (id, (_, area)) in &self.presented {
            if !presented.contains_key(id) {
                damage.push(*area);
            }
        }
        self.presented = presented;
        self.changed = false;
        let whole = Rectangle::from_size(self.size);
        let damage = merge(damage.iter().filter_map(|area| area.intersection(whole)));
        (!damage.is_empty()).then_some(Frame {
            window: self.id,
            size: self.size,
            layers,
            damage,
        })
    }

    pub fn min_size(&self) -> Size<i32, Logical> {
        let Kind::Toplevel(toplevel) = &self.kind else {
            return Size::default();
        };
        with_states(toplevel.wl_surface(), |states| {
            let mut state = states.cached_state.get::<SurfaceCachedState>();
            state.current().min_size
        })
    }

    pub fn wait(&mut self, now: Instant, interval: Duration) {
        // Counting from when it was due keeps the rate even.
        let next = self.due + interval;
        self.due = if next > now { next } else { now + interval };
    }
}

/// An app that draws its own border puts the handles for resizing around the
/// window, where the client shows nothing. The outermost pixels of the window
/// stand for them. `whole` is what the app draws, relative to the window.
fn onto_border(
    position: Point<f64, Logical>,
    whole: Rectangle<i32, Logical>,
    size: Size<i32, Logical>,
) -> Point<f64, Logical> {
    const HANDLE: i32 = 4;
    let shift = |position: f64, whole_start: i32, whole_length: i32, length: i32| {
        if position < f64::from(HANDLE) && whole_start <= -HANDLE {
            position - f64::from(HANDLE)
        } else if position >= f64::from(length - HANDLE)
            && whole_start + whole_length >= length + HANDLE
        {
            position + f64::from(HANDLE)
        } else {
            position
        }
    };
    Point::from((
        shift(position.x, whole.loc.x, whole.size.w, size.w),
        shift(position.y, whole.loc.y, whole.size.h, size.h),
    ))
}

/// From a part of a surface to where it is in the window.
fn project(
    change: Rectangle<f64, Logical>,
    view: &SurfaceView,
    area: Rectangle<i32, Logical>,
) -> Option<Rectangle<i32, Logical>> {
    let change = change.intersection(view.src)?;
    let scale_x = f64::from(view.dst.w) / view.src.size.w;
    let scale_y = f64::from(view.dst.h) / view.src.size.h;
    let left = ((change.loc.x - view.src.loc.x) * scale_x).floor() as i32;
    let top = ((change.loc.y - view.src.loc.y) * scale_y).floor() as i32;
    let right = ((change.loc.x + change.size.w - view.src.loc.x) * scale_x).ceil() as i32;
    let bottom = ((change.loc.y + change.size.h - view.src.loc.y) * scale_y).ceil() as i32;
    let change = Rectangle::new(
        area.loc + Point::from((left, top)),
        (right - left, bottom - top).into(),
    );
    change.intersection(area)
}

/// Makes a few areas out of many. Two become one if that adds little.
fn merge(areas: impl Iterator<Item = Rectangle<i32, Logical>>) -> Vec<Rectangle<i32, Logical>> {
    let pixels = |area: Rectangle<i32, Logical>| i64::from(area.size.w) * i64::from(area.size.h);
    // Each area costs a message, about as much as this many pixels.
    const MESSAGE: i64 = 1024;
    let mut merged: Vec<Rectangle<i32, Logical>> = Vec::new();
    for mut area in areas.filter(|area| !area.is_empty()) {
        while let Some(at) = merged
            .iter()
            .position(|other| pixels(area.merge(*other)) <= pixels(area) + pixels(*other) + MESSAGE)
        {
            area = area.merge(merged.swap_remove(at));
        }
        merged.push(area);
    }
    if merged.len() > 64 {
        let whole = merged.into_iter().reduce(Rectangle::merge);
        return whole.into_iter().collect();
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Logical> {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    #[test]
    fn close_changes_become_one() {
        let areas = [
            area(0, 0, 10, 10),
            area(12, 0, 10, 10),
            area(500, 500, 10, 10),
        ];
        let merged = merge(areas.into_iter());
        assert_eq!(merged, [area(0, 0, 22, 10), area(500, 500, 10, 10)]);
    }

    #[test]
    fn a_change_of_a_scaled_surface_covers_every_pixel() {
        let view = SurfaceView {
            src: Rectangle::from_size((100.0, 100.0).into()),
            dst: (150, 150).into(),
            offset: Point::default(),
        };
        let change = Rectangle::new((1.0, 1.0).into(), (1.0, 1.0).into());
        let projected = project(change, &view, area(10, 10, 150, 150));
        assert_eq!(projected, Some(area(11, 11, 2, 2)));
    }

    #[test]
    fn the_edge_stands_for_the_border() {
        let at = |x: f64, y: f64| {
            let shifted = onto_border((x, y).into(), area(-5, -5, 110, 110), (100, 100).into());
            (shifted.x, shifted.y)
        };
        assert_eq!(at(1.0, 50.0), (-3.0, 50.0));
        assert_eq!(at(99.0, 99.0), (103.0, 103.0));
        assert_eq!(at(50.0, 50.0), (50.0, 50.0));
    }

    #[test]
    fn a_window_without_a_border_is_left_alone() {
        let position = onto_border((1.0, 1.0).into(), area(0, 0, 9, 9), (9, 9).into());
        assert_eq!(position, (1.0, 1.0).into());
    }
}
