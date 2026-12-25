//! A window, and where it is.

use smithay::{
    desktop::utils::bbox_from_surface_tree,
    reexports::{
        wayland_protocols::xdg::{
            decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecorationMode,
            shell::server::xdg_toplevel,
        },
        wayland_server::protocol::wl_surface::WlSurface,
    },
    utils::{Logical, Point, Rectangle, Size},
    wayland::{
        compositor::with_states,
        shell::xdg::{SurfaceCachedState, ToplevelSurface, XdgToplevelSurfaceData},
    },
};

/// The height of a title bar.
pub const BAR: i32 = 30;
/// Around a window with a title bar, this much belongs to its edges.
pub const GRIP: i32 = 6;

type Area = Rectangle<i32, Logical>;

/// Where a window is on the screen by itself.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Free,
    LeftHalf,
    RightHalf,
    Maximized,
    Fullscreen,
}

pub struct Window {
    pub toplevel: ToplevelSurface,
    /// Of its contents, without the title bar and the shadow.
    pub place: Point<i32, Logical>,
    pub mode: Mode,
    pub minimized: bool,
    /// It has shown something.
    pub mapped: bool,
    /// Its contents while it was free.
    pub free: Option<Area>,
    /// While the user resizes it on the left or at the top, these edges stay: the right one
    /// and the lower one.
    pub anchor: (Option<i32>, Option<i32>),
    /// What the app has set as its icon, and what counts since the last commit.
    pub next_icon: Icon,
    pub icon: Icon,
}

/// The name of an icon, and the side and the pixels of its pictures.
#[derive(Clone, Default)]
pub struct Icon {
    pub name: Option<String>,
    pub pictures: Vec<(i32, Vec<u8>)>,
}

/// The part of a surface that counts as the window.
pub fn geometry(surface: &WlSurface) -> Area {
    let geometry = with_states(surface, |states| {
        states
            .cached_state
            .get::<SurfaceCachedState>()
            .current()
            .geometry
    });
    geometry.unwrap_or_else(|| bbox_from_surface_tree(surface, (0, 0)))
}

impl Window {
    pub fn new(toplevel: ToplevelSurface) -> Self {
        Self {
            toplevel,
            place: Point::default(),
            mode: Mode::Free,
            minimized: false,
            mapped: false,
            free: None,
            anchor: (None, None),
            next_icon: Icon::default(),
            icon: Icon::default(),
        }
    }

    pub fn surface(&self) -> &WlSurface {
        self.toplevel.wl_surface()
    }

    pub fn is_shown(&self) -> bool {
        self.mapped && !self.minimized
    }

    /// The height of its title bar, if it has one.
    pub fn bar(&self) -> i32 {
        let decoration = self.toplevel.current_state().decoration_mode;
        let is_framed = decoration == Some(DecorationMode::ServerSide);
        if is_framed && self.mode != Mode::Fullscreen {
            BAR
        } else {
            0
        }
    }

    pub fn contents(&self) -> Area {
        Rectangle::new(self.place, geometry(self.surface()).size)
    }

    /// With the title bar.
    pub fn frame(&self) -> Area {
        let (contents, bar) = (self.contents(), self.bar());
        let start = contents.loc - Point::from((0, bar));
        Rectangle::new(start, contents.size + Size::from((0, bar)))
    }

    /// Its title and the name of its app.
    pub fn names(&self) -> (String, String) {
        with_states(self.surface(), |states| {
            let data = states.data_map.get::<XdgToplevelSurfaceData>();
            let data = data.and_then(|data| data.lock().ok());
            data.map_or_else(Default::default, |data| {
                (
                    data.title.clone().unwrap_or_default(),
                    data.app_id.clone().unwrap_or_default(),
                )
            })
        })
    }

    pub fn limits(&self) -> (Size<i32, Logical>, Size<i32, Logical>) {
        with_states(self.surface(), |states| {
            let mut state = states.cached_state.get::<SurfaceCachedState>();
            (state.current().min_size, state.current().max_size)
        })
    }

    pub fn set_active(&self, active: bool) {
        self.toplevel.with_pending_state(|pending| {
            if active {
                pending.states.set(xdg_toplevel::State::Activated);
            } else {
                pending.states.unset(xdg_toplevel::State::Activated);
            }
        });
        self.tell();
    }

    /// Asks the app for a size, and says what is special about the window.
    pub fn configure(&self, size: Option<Size<i32, Logical>>, resizing: bool) {
        use xdg_toplevel::State;
        let (left, right) = (self.mode == Mode::LeftHalf, self.mode == Mode::RightHalf);
        let states = [
            (State::Maximized, self.mode == Mode::Maximized),
            (State::Fullscreen, self.mode == Mode::Fullscreen),
            (State::TiledLeft, left),
            (State::TiledRight, right),
            (State::TiledTop, left || right),
            (State::TiledBottom, left || right),
            (State::Resizing, resizing),
        ];
        self.toplevel.with_pending_state(|pending| {
            pending.size = size;
            for (state, on) in states {
                if on {
                    pending.states.set(state);
                } else {
                    pending.states.unset(state);
                }
            }
        });
        self.tell();
    }

    pub fn tell(&self) {
        if self.toplevel.is_initial_configure_sent() {
            self.toplevel.send_pending_configure();
        }
    }
}
