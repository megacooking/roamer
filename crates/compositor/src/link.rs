//! The way to the client, which speaks RDP or the messages of Roamer's own viewer.

use ironrdp_cliprdr::{
    backend::ClipboardMessage,
    pdu::{ClipboardFormatId, OwnedFormatDataResponse},
};
use ironrdp_egfx::pdu::{Avc420Region, PixelFormat};
use ironrdp_rail::RailPdu;
use ironrdp_server::DisplayUpdate;
use rayon::iter::{IntoParallelIterator, ParallelIterator};
use roamer_protocol::stream::{Kind as Way, ToClient};
use smithay::utils::{Logical, Point, Rectangle, Size};
use tracing::warn;

use crate::{
    convert::{self, Kind},
    pixels::Canvas,
    planar, rdp, shown,
    stream::Out,
    video,
};

type Areas = [Rectangle<i32, Logical>];

/// Sends to one client. After that client has left, everything sent is lost.
#[derive(Clone)]
pub enum Link {
    Rdp(rdp::Link),
    Stream(Out),
}

/// Where the client puts the pictures of a window. Only RDP gives out numbers.
#[derive(Clone, Copy)]
pub struct Surface(u16);

impl Link {
    pub fn rdp(&self) -> Option<&rdp::Link> {
        match self {
            Self::Rdp(link) => Some(link),
            Self::Stream(_) => None,
        }
    }

    pub fn stream(&self) -> Option<&Out> {
        match self {
            Self::Rdp(_) => None,
            Self::Stream(out) => Some(out),
        }
    }

    pub fn is_xfreerdp(&self) -> bool {
        self.rdp().is_some_and(|link| link.is_xfreerdp)
    }

    /// Whether its windows can go where we want them. In Wayland no program can do that.
    pub fn places_windows(&self) -> bool {
        match self {
            Self::Rdp(_) => true,
            Self::Stream(out) => out.places_windows(),
        }
    }

    /// Messages that only RDP needs.
    pub fn rail(&self, message: &RailPdu) {
        if let Self::Rdp(link) = self {
            link.rail(message);
        }
    }

    pub fn gone(&self, window: u32) {
        match self {
            Self::Rdp(link) => link.windows(vec![shown::deleted(window)]),
            Self::Stream(out) => out.tell(&ToClient::Gone(window)),
        }
    }

    pub fn pointer(&self, update: DisplayUpdate) {
        match self {
            Self::Rdp(link) => link.pointer(update),
            Self::Stream(out) => out.pointer(&update),
        }
    }

    // ---- Pictures ----

    pub fn begin_pictures(&self, most_in_flight: u32) {
        if let Self::Rdp(link) = self {
            link.graphics(|server| server.set_max_frames_in_flight(most_in_flight));
        }
    }

    /// Too many pictures are on their way.
    pub fn is_full(&self, most_in_flight: u32) -> bool {
        match self {
            Self::Rdp(link) => link.graphics(|server| server.should_backpressure()),
            Self::Stream(out) => out.in_flight() >= most_in_flight,
        }
    }

    pub fn takes_video(&self) -> bool {
        match self {
            Self::Rdp(link) => link.graphics(|server| server.supports_avc420()),
            Self::Stream(out) => out.takes_video(),
        }
    }

    /// Replaces the surface that the window had. Gives nothing if the client is not
    /// ready, or if the window is too large.
    pub fn surface(
        &self,
        window: u32,
        size: Size<i32, Logical>,
        on_screen: Option<Point<i32, Logical>>,
        old: Option<Surface>,
    ) -> Option<Surface> {
        let (Ok(width), Ok(height)) = (u16::try_from(size.w), u16::try_from(size.h)) else {
            warn!(?size, "a window is too large to show");
            return None;
        };
        let Self::Rdp(link) = self else {
            return Some(Surface(0));
        };
        link.graphics(|server| {
            let surface = server.create_surface_with_format(width, height, PixelFormat::ARgb)?;
            if let Some(at) = on_screen {
                let edge = |value: i32| u32::try_from(value).unwrap_or(0);
                server.map_surface_to_output(surface, edge(at.x), edge(at.y));
            } else {
                let (width, height) = (width.into(), height.into());
                server.map_surface_to_window(surface, window.into(), width, height);
            }
            if let Some(old) = old {
                server.delete_surface(old.0);
            }
            Some(Surface(surface))
        })
    }

    pub fn delete_surface(&self, surface: Surface) {
        if let Self::Rdp(link) = self {
            link.graphics(|server| server.delete_surface(surface.0));
        }
    }

    /// Sends H.264 for these parts of a window. Returns the number of the frame.
    pub fn video(
        &self,
        (window, surface): (u32, Surface),
        size: Size<i32, Logical>,
        areas: &Areas,
        encoded: &[u8],
        time: u32,
    ) -> Option<u32> {
        let link = match self {
            Self::Rdp(link) => link,
            Self::Stream(out) => {
                return Some(out.picture(window, Way::Video, size, areas, encoded));
            }
        };
        let regions: Vec<_> = areas.iter().map(|area| region(*area)).collect();
        let sent = link
            .graphics(|server| server.try_send_avc420_frame(surface.0, encoded, &regions, time));
        sent.inspect_err(|error| warn!(?error, "could not send video"))
            .ok()
    }

    /// Sends these parts of a window without loss. Returns the number of the frame.
    pub fn exact(
        &self,
        (window, surface): (u32, Surface),
        canvas: &Canvas,
        areas: Vec<Rectangle<i32, Logical>>,
        time: u32,
    ) -> Option<u32> {
        let link = match self {
            Self::Rdp(link) => link,
            Self::Stream(out) => return Some(out.exact(window, canvas, areas)),
        };
        let tiles: Vec<_> = areas.into_iter().flat_map(planar::tiles).collect();
        let regions: Vec<_> = tiles
            .into_par_iter()
            .map(|area| planar::region(canvas, area))
            .collect();
        let sent =
            link.graphics(|server| server.try_send_planar_update(surface.0, None, regions, time));
        sent.inspect_err(|error| warn!(?error, "could not send a frame"))
            .ok()
    }

    // ---- The clipboard ----

    /// An app has copied something.
    pub fn copied(&self, kinds: impl Iterator<Item = Kind>) {
        match self {
            Self::Rdp(link) => {
                let formats = kinds.map(Kind::format).collect();
                link.clipboard(ClipboardMessage::SendInitiateCopy(formats));
            }
            Self::Stream(out) => {
                out.tell(&ToClient::Copied(kinds.map(Kind::content).collect()));
            }
        }
    }

    /// An app wants what the client has.
    pub fn paste(&self, kind: Kind, format: ClipboardFormatId) {
        match self {
            Self::Rdp(link) => link.clipboard(ClipboardMessage::SendInitiatePaste(format)),
            Self::Stream(out) => out.tell(&ToClient::Paste(kind.content())),
        }
    }

    /// The client gets what it has asked for, as the app wrote it, or nothing.
    pub fn answer(&self, copied: Option<(Kind, Vec<u8>)>) {
        match self {
            Self::Rdp(link) => {
                let data = copied.and_then(|(kind, data)| convert::to_client(kind, &data));
                let response = data.map_or_else(
                    OwnedFormatDataResponse::new_error,
                    OwnedFormatDataResponse::new_data,
                );
                link.clipboard(ClipboardMessage::SendFormatData(response));
            }
            Self::Stream(out) => {
                let data = copied.and_then(|(kind, data)| convert::for_viewer(kind, data));
                out.clipboard(data.as_deref());
            }
        }
    }

    /// Turns what the client has sent into what the app wants. `name` is the type.
    pub fn for_app(&self, kind: Kind, name: &str, data: Vec<u8>) -> Option<Vec<u8>> {
        match self {
            Self::Rdp(_) => convert::to_app(kind, name, &data),
            Self::Stream(_) => convert::from_viewer(kind, name, data),
        }
    }
}

fn region(area: Rectangle<i32, Logical>) -> Avc420Region {
    let area = planar::rectangle(area);
    let (quantizer, quality) = (video::QUALITY, 100);
    Avc420Region::new(
        area.left,
        area.top,
        area.right,
        area.bottom,
        quantizer,
        quality,
    )
}
