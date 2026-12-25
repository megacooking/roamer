//! The RDP side. It serves one client at a time on a thread of its own. A client that
//! is Roamer's own viewer goes on to [`stream`].
//!
//! Everything a client sends becomes a [`FromClient`]. A [`Link`] is the way back.

use std::{
    fs::File,
    io::BufReader,
    os::unix::net::UnixListener,
    panic::AssertUnwindSafe,
    path::Path,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    task::Poll,
    thread,
    time::{Duration, Instant},
};

use anyhow::Context;
use ironrdp_acceptor::{Acceptor, RemoteAppCapabilities};
use ironrdp_cliprdr::{
    backend::{ClipboardMessage, CliprdrBackend, CliprdrBackendFactory},
    pdu::{
        ClipboardFormat, ClipboardFormatId, ClipboardGeneralCapabilityFlags, FileContentsRequest,
        FileContentsResponse, FormatDataRequest, FormatDataResponse, LockDataId,
    },
};
use ironrdp_core::{decode, encode_vec, impl_as_any};
use ironrdp_dvc::{DrdynvcServer, encode_dvc_messages};
use ironrdp_egfx::{
    pdu::{CapabilitiesAdvertisePdu, CapabilitySet},
    server::{GraphicsPipelineHandler, GraphicsPipelineServer},
};
use ironrdp_pdu::{
    PduResult,
    gcc::{ChannelName, Monitor},
    rdp::capability_sets::{
        MinorPlatformType, Rail, RailSupportLevel, WindowList, WindowSupportLevel,
    },
    window::{WindowOrderBody, WindowingOrder},
};
use ironrdp_rail::{ExecuteResult, ExecuteResultPdu, HandshakeExPdu, RailPdu};
use ironrdp_rdpsnd::server::RdpsndServerHandler;
use ironrdp_server::{
    CliprdrServerFactory, ConnectionHandler, ConnectionInfo, DesktopSize, DisplayContext,
    DisplayUpdate, DynamicChannelFactory, EgfxServerMessage, GfxContext, GfxDvcBridge,
    GfxServerFactory, GfxServerHandle, KeyboardEvent, MouseEvent, RdpServer, RdpServerDisplay,
    RdpServerDisplayUpdates, RdpServerInputHandler, ServerEvent, ServerEventSender, ServerResult,
    SoundServerFactory, StaticChannelFactory, WindowingOrders, WindowingOrdersStatus,
};
use ironrdp_server_session::AInputHandler;
use ironrdp_svc::{ChannelFlags, SvcMessage, SvcProcessor, SvcServerProcessor};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use smithay::{
    reexports::calloop::channel::Sender,
    utils::{Logical, Point, Rectangle},
};
use tokio::{
    signal::unix::{SignalKind, signal},
    sync::{Semaphore, mpsc, oneshot},
};
use tracing::{debug, info, warn};

use crate::{
    clipboard::FromClipboard, convert::Kind, snap::Screen, sound::Speakers, state::from_edges,
    stream,
};

/// The largest desktop a client can ask for, the limit of the protocol.
const MAX_DESKTOP: DesktopSize = DesktopSize {
    width: 8192,
    height: 8192,
};
/// The size until a client says what it has.
pub const FIRST_DESKTOP: DesktopSize = DesktopSize {
    width: 1920,
    height: 1080,
};
/// How long a client that is being replaced gets to leave.
const LEAVE_TIMEOUT: Duration = Duration::from_secs(1);

pub enum FromClient {
    /// A client is there and has every channel open.
    Ready(Client),
    Gone,
    /// Somebody wants this program to end.
    Stop,
    Keyboard(KeyboardEvent),
    Mouse(MouseEvent),
    Rail(RailPdu),
    Clipboard(FromClipboard),
    Stream(roamer_protocol::stream::ToHost),
}

pub struct Client {
    pub desktop: DesktopSize,
    /// Its monitors in the desktop, whose corner is at 0. Not every client says so.
    pub screens: Vec<Screen>,
    /// A Windows keyboard layout number, or 0.
    pub keyboard_layout: u32,
    /// Counts more than the layout.
    pub keymap: Option<String>,
    /// How often its fastest screen shows a new picture, if it says so. See
    /// [`roamer_protocol::rate`].
    pub refresh: Option<u32>,
    pub link: crate::link::Link,
}

/// Sends to one client. After that client has left, everything sent is lost.
#[derive(Clone)]
pub struct Link {
    events: mpsc::UnboundedSender<ServerEvent>,
    pointers: mpsc::UnboundedSender<DisplayUpdate>,
    graphics: GfxServerHandle,
    runtime: tokio::runtime::Handle,
    permits: Arc<Semaphore>,
    /// The client is xfreerdp3. Otherwise it is FreeRDP's client for Windows.
    pub is_xfreerdp: bool,
    /// Where the desktop begins for the client, which counts from its first monitor.
    pub origin: Point<i32, Logical>,
    started: Arc<AtomicBool>,
}

impl Link {
    /// Whether the client has got the answer to its wish to start a program.
    ///
    /// The answer makes it show single windows. So whoever wants to show the
    /// whole screen has to wait for that.
    pub fn is_started(&self) -> bool {
        self.started.load(Ordering::Acquire)
    }

    pub fn windows(&self, mut orders: Vec<WindowingOrder>) {
        if orders.is_empty() {
            return;
        }
        for order in &mut orders {
            if let WindowingOrder::Window(order) = order
                && let WindowOrderBody::State(state) = &mut order.body
            {
                let places = [
                    &mut state.window_offset,
                    &mut state.client_offset,
                    &mut state.visible_offset,
                ];
                for place in places.into_iter().flatten() {
                    place.x += self.origin.x;
                    place.y += self.origin.y;
                }
            }
        }
        let (batch, written) = WindowingOrders::new(orders);
        if self
            .events
            .send(ServerEvent::WindowingOrders(batch))
            .is_err()
        {
            return;
        }
        // Dropping the receiver would cancel the orders.
        self.runtime.spawn(async move {
            match written.await {
                Ok(Ok(WindowingOrdersStatus::Written)) | Err(_) => {}
                Ok(Ok(WindowingOrdersStatus::NotStarted)) => debug!("window orders were dropped"),
                Ok(Err(error)) => warn!(%error, "could not send window orders"),
            }
        });
    }

    pub fn rail(&self, message: &RailPdu) {
        let payload = match encode_vec(message) {
            Ok(payload) => payload,
            Err(error) => return warn!(%error, ?message, "could not encode a RAIL message"),
        };
        let Ok(permit) = self.permits.clone().try_acquire_owned() else {
            return warn!("the client does not read its RAIL messages");
        };
        let (completion, written) = oneshot::channel();
        // The message counts as canceled when the receiver is dropped, so it
        // stays with the message.
        let is_current = Box::new(move || !written.is_terminated());
        let _ = self.events.send(ServerEvent::StaticChannelWithCompletion {
            name: rail_channel(),
            payload,
            completion,
            permit,
            is_current,
        });
    }

    pub fn clipboard(&self, message: ClipboardMessage) {
        let _ = self.events.send(ServerEvent::Clipboard(message));
    }

    pub fn pointer(&self, update: DisplayUpdate) {
        let _ = self.pointers.send(update);
    }

    /// Calls `submit` and sends whatever it has queued.
    pub fn graphics<T>(&self, submit: impl FnOnce(&mut GraphicsPipelineServer) -> T) -> T {
        let mut server = lock(&self.graphics);
        let result = submit(&mut server);
        let messages = server.drain_output();
        if let Some(channel) = server.channel_id().filter(|_| !messages.is_empty()) {
            match encode_dvc_messages(channel, messages, ChannelFlags::SHOW_PROTOCOL) {
                Ok(messages) => {
                    let message = EgfxServerMessage::SendMessages { messages };
                    let _ = self.events.send(ServerEvent::Egfx(message));
                }
                Err(error) => warn!(%error, "could not encode graphics"),
            }
        }
        result
    }
}

pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn rail_channel() -> ChannelName {
    ChannelName::from_static(b"rail\0\0\0\0")
}

/// Where the parts of a new connection meet. They arrive in any order.
struct Arrival {
    to_main: Sender<FromClient>,
    /// Called for every frame that the client has shown.
    shown: Arc<dyn Fn(Shown) + Send + Sync>,
    events: mpsc::UnboundedSender<ServerEvent>,
    runtime: tokio::runtime::Handle,
    started: Arc<AtomicBool>,
    parts: Mutex<Parts>,
}

#[derive(Clone)]
struct Info {
    desktop: DesktopSize,
    screens: Vec<Screen>,
    origin: Point<i32, Logical>,
    keyboard_layout: u32,
    is_xfreerdp: bool,
}

#[derive(Default)]
struct Parts {
    info: Option<Info>,
    pointers: Option<mpsc::UnboundedSender<DisplayUpdate>>,
    graphics: Option<GfxServerHandle>,
    graphics_ready: bool,
    rail_ready: bool,
    announced: bool,
}

impl Arrival {
    fn add(&self, change: impl FnOnce(&mut Parts)) {
        let mut parts = lock(&self.parts);
        change(&mut parts);
        if parts.announced || !parts.graphics_ready || !parts.rail_ready {
            return;
        }
        let (Some(info), Some(pointers), Some(graphics)) =
            (parts.info.clone(), &parts.pointers, &parts.graphics)
        else {
            return;
        };
        let link = Link {
            events: self.events.clone(),
            pointers: pointers.clone(),
            graphics: graphics.clone(),
            runtime: self.runtime.clone(),
            permits: Arc::new(Semaphore::new(1024)),
            is_xfreerdp: info.is_xfreerdp,
            origin: info.origin,
            started: self.started.clone(),
        };
        parts.announced = true;
        let _ = self.to_main.send(FromClient::Ready(Client {
            desktop: info.desktop,
            screens: info.screens,
            keyboard_layout: info.keyboard_layout,
            keymap: None,
            refresh: None,
            link: crate::link::Link::Rdp(link),
        }));
    }
}

/// The client has shown a frame.
pub struct Shown {
    pub frame: u32,
    pub at: Instant,
    /// How long it waited and how long it took, if the client says so.
    pub times: Option<(Duration, Duration)>,
    /// It does not tell this about the next ones.
    pub is_last: bool,
}

/// Starts to serve clients that connect to `listener`.
pub fn start(
    listener: UnixListener,
    certificate: &Path,
    key: &Path,
    to_main: Sender<FromClient>,
    shown: Arc<dyn Fn(Shown) + Send + Sync>,
    speakers: Option<Speakers>,
) -> anyhow::Result<()> {
    let certificate = CertificateDer::from_pem_reader(BufReader::new(
        File::open(certificate).context("open the certificate")?,
    ))
    .context("read the certificate")?;
    let key =
        PrivateKeyDer::from_pem_reader(BufReader::new(File::open(key).context("open the key")?))
            .context("read the key")?;
    let provider = rustls::crypto::aws_lc_rs::default_provider();
    let tls = rustls::ServerConfig::builder_with_provider(provider.into())
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(vec![certificate], key)
        .context("use the certificate")?;
    listener.set_nonblocking(true)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let mut terminated = {
        let _runtime = runtime.enter();
        signal(SignalKind::terminate())?
    };
    let stop = to_main.clone();
    runtime.spawn(async move {
        terminated.recv().await;
        let _ = stop.send(FromClient::Stop);
    });
    thread::Builder::new()
        .name("rdp".to_owned())
        .spawn(move || {
            let result = runtime.block_on(serve(listener, tls, to_main, shown, speakers));
            // Without this thread nobody can connect again.
            warn!(?result, "stopped serving RDP");
            std::process::exit(1);
        })?;
    Ok(())
}

async fn serve(
    listener: UnixListener,
    tls: rustls::ServerConfig,
    to_main: Sender<FromClient>,
    shown: Arc<dyn Fn(Shown) + Send + Sync>,
    speakers: Option<Speakers>,
) -> anyhow::Result<()> {
    let listener = tokio::net::UnixListener::from_std(listener)?;
    let mut waiting = None;
    loop {
        let stream = match waiting.take() {
            Some(stream) => stream,
            None => listener.accept().await?.0,
        };
        let is_viewer = tokio::select! {
            is_viewer = stream::is_viewer(&stream) => is_viewer,
            next = listener.accept() => {
                waiting = Some(next?.0);
                continue;
            }
        };
        if is_viewer {
            let serving = stream::serve(stream, &to_main, shown.as_ref(), speakers.as_ref());
            tokio::select! {
                result = survive(serving) => report(result.as_ref()),
                next = listener.accept() => {
                    waiting = Some(next?.0);
                    info!("another client takes over");
                }
            }
            let _ = to_main.send(FromClient::Gone);
            continue;
        }
        let mut server = server(&tls, &to_main, &shown, speakers.as_ref())?;
        let events = server.event_sender().clone();
        info!("a client connects");
        {
            let mut connection = std::pin::pin!(survive(server.run_connection(stream)));
            tokio::select! {
                result = &mut connection => report(result.as_ref()),
                next = listener.accept() => {
                    waiting = Some(next?.0);
                    info!("another client takes over");
                    let _ = events.send(ServerEvent::EvictedByOtherConnection);
                    match tokio::time::timeout(LEAVE_TIMEOUT, connection).await {
                        Ok(result) => report(result.as_ref()),
                        Err(_) => debug!("the old client did not answer"),
                    }
                }
            }
        }
        let _ = to_main.send(FromClient::Gone);
    }
}

fn report<E: std::fmt::Display>(result: Option<&Result<(), E>>) {
    match result {
        Some(Ok(())) => info!("the client has left"),
        Some(Err(error)) => info!(%error, "lost the client"),
        None => warn!("lost the client, because serving it failed"),
    }
}

/// A connection must never take the apps with it. Gives nothing after a panic.
async fn survive<T>(connection: impl Future<Output = T>) -> Option<T> {
    let mut connection = std::pin::pin!(connection);
    std::future::poll_fn(|context| {
        let poll = AssertUnwindSafe(|| connection.as_mut().poll(context));
        match std::panic::catch_unwind(poll) {
            Ok(poll) => poll.map(Some),
            Err(_) => Poll::Ready(None),
        }
    })
    .await
}

/// A server for one connection. It shares nothing with the one before.
fn server(
    tls: &rustls::ServerConfig,
    to_main: &Sender<FromClient>,
    shown: &Arc<dyn Fn(Shown) + Send + Sync>,
    speakers: Option<&Speakers>,
) -> anyhow::Result<RdpServer> {
    let shared = Shared::default();
    let part = || Part {
        arrival: shared.clone(),
        to_main: to_main.clone(),
    };
    let capabilities = RemoteAppCapabilities {
        rail: Rail {
            support_level: RailSupportLevel::SUPPORTED | RailSupportLevel::HANDSHAKE_EX_SUPPORTED,
        },
        window_list: WindowList {
            support_level: WindowSupportLevel::SupportedEx,
            num_icon_caches: 0,
            num_icon_cache_entries: 0,
        },
    };
    let server = RdpServer::builder()
        // Never used, because this side does the listening.
        .with_addr(([127, 0, 0, 1], 0))
        .with_tls(tokio_rustls::TlsAcceptor::from(Arc::new(tls.clone())))
        .with_input_handler(part())
        .with_display_handler(part())
        .with_remote_app(Some(capabilities))
        .with_static_channel_factory(Box::new(part()))
        .with_dynamic_channel_factory(Box::new(OneMouse))
        .with_cliprdr_factory(Some(Box::new(part())))
        .with_sound_factory(speakers.map(|speakers| {
            Box::new(Sound(part(), speakers.clone())) as Box<dyn SoundServerFactory>
        }))
        .with_gfx_factory(Some(Box::new(part())))
        .with_connection_handler(Some(Box::new(part())))
        .with_honor_client_desktop_size(Some(MAX_DESKTOP))
        .build();
    let arrival = Arrival {
        to_main: to_main.clone(),
        shown: shown.clone(),
        events: server.event_sender().clone(),
        runtime: tokio::runtime::Handle::current(),
        started: Arc::default(),
        parts: Mutex::default(),
    };
    *lock(&shared) = Some(Arc::new(arrival));
    Ok(server)
}

type Shared = Arc<Mutex<Option<Arc<Arrival>>>>;

/// One type for all the callbacks of the server.
struct Part {
    arrival: Shared,
    to_main: Sender<FromClient>,
}

impl Part {
    fn arrival(&self) -> Arc<Arrival> {
        lock(&self.arrival)
            .clone()
            .expect("set before the first connection")
    }
}

impl ServerEventSender for Part {
    fn set_sender(&mut self, _: mpsc::UnboundedSender<ServerEvent>) {}
}

/// The monitors, moved so that no place is below 0, and where 0 is for the client.
fn screens(from_client: &[Monitor]) -> (Vec<Screen>, Point<i32, Logical>) {
    let first = |place: fn(&Monitor) -> i32| from_client.iter().map(place).min().unwrap_or(0);
    let origin = Point::from((first(|it| it.left).min(0), first(|it| it.top).min(0)));
    let area = |it: &Monitor| {
        // The last pixel still belongs to it.
        let end = |last: i32| last.saturating_add(1);
        let area = from_edges(it.left, it.top, end(it.right), end(it.bottom))?;
        // The panels come later, with the work area.
        Some(Screen::new(Rectangle::new(area.loc - origin, area.size)))
    };
    (from_client.iter().filter_map(area).collect(), origin)
}

impl ConnectionHandler for Part {
    fn on_connection_info(&mut self, info: &ConnectionInfo) {
        let general = info.client_general_capabilities.as_ref();
        let (screens, origin) = screens(&info.client_monitors);
        let info = Info {
            desktop: info.client_desktop_size,
            screens,
            origin,
            keyboard_layout: info.keyboard_layout,
            // Only xfreerdp3 calls itself this.
            is_xfreerdp: general.is_some_and(|general| {
                general.minor_platform_type == MinorPlatformType::NATIVE_XSERVER
            }),
        };
        self.arrival().add(|parts| parts.info = Some(info));
    }
}

impl RdpServerInputHandler for Part {
    fn keyboard(&mut self, event: KeyboardEvent) {
        let _ = self.to_main.send(FromClient::Keyboard(event));
    }

    fn mouse(&mut self, event: MouseEvent) {
        let _ = self.to_main.send(FromClient::Mouse(event));
    }
}

/// Windows have graphics of their own, so the desktop itself never has any.
/// Only changes of the mouse pointer go this way.
struct Pointers(mpsc::UnboundedReceiver<DisplayUpdate>);

#[async_trait::async_trait]
impl RdpServerDisplayUpdates for Pointers {
    async fn next_update(&mut self) -> ServerResult<Option<DisplayUpdate>> {
        match self.0.recv().await {
            Some(update) => Ok(Some(update)),
            None => std::future::pending().await,
        }
    }
}

#[async_trait::async_trait]
impl RdpServerDisplay for Part {
    async fn size(&mut self) -> DesktopSize {
        let info = lock(&self.arrival().parts).info.clone();
        info.map_or(FIRST_DESKTOP, |info| info.desktop)
    }

    async fn request_initial_size(&mut self, client: DesktopSize) -> DesktopSize {
        client
    }

    async fn updates(
        &mut self,
        _: DisplayContext,
    ) -> ServerResult<Box<dyn RdpServerDisplayUpdates>> {
        let (sender, receiver) = mpsc::unbounded_channel();
        self.arrival().add(|parts| parts.pointers = Some(sender));
        Ok(Box::new(Pointers(receiver)))
    }
}

impl GfxServerFactory for Part {
    fn build_gfx_handler(&self, _: GfxContext) -> Box<dyn GraphicsPipelineHandler> {
        Box::new(Graphics(self.arrival()))
    }

    fn build_server_with_handle(
        &self,
        context: GfxContext,
    ) -> Option<(GfxDvcBridge, GfxServerHandle)> {
        let server = GraphicsPipelineServer::new(self.build_gfx_handler(context));
        let handle = Arc::new(Mutex::new(server));
        let copy = handle.clone();
        self.arrival().add(|parts| parts.graphics = Some(copy));
        Some((GfxDvcBridge::new(handle.clone()), handle))
    }
}

struct Graphics(Arc<Arrival>);

impl GraphicsPipelineHandler for Graphics {
    fn capabilities_advertise(&mut self, _: &CapabilitiesAdvertisePdu) {}

    fn on_ready(&mut self, negotiated: &CapabilitySet) {
        info!(?negotiated, "graphics are ready");
        self.0.add(|parts| parts.graphics_ready = true);
    }

    fn on_frame_ack(&mut self, frame: u32, queue_depth: u32, _: u32) {
        (self.0.shown)(Shown {
            frame,
            at: Instant::now(),
            times: None,
            // SUSPEND_FRAME_ACKNOWLEDGEMENT
            is_last: queue_depth == u32::MAX,
        });
    }
}

impl StaticChannelFactory for Part {
    fn attach(&self, acceptor: &mut Acceptor) {
        acceptor.attach_static_channel(RailChannel(self.arrival()));
    }
}

impl CliprdrBackendFactory for Part {
    fn build_cliprdr_backend(&self) -> Box<dyn CliprdrBackend> {
        Box::new(ClipboardChannel(self.to_main.clone()))
    }
}

impl CliprdrServerFactory for Part {}

/// The server's end of the clipboard channel. It has no files.
struct ClipboardChannel(Sender<FromClient>);

impl std::fmt::Debug for ClipboardChannel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ClipboardChannel")
    }
}

impl_as_any!(ClipboardChannel);

impl ClipboardChannel {
    fn send(&self, message: FromClipboard) {
        let _ = self.0.send(FromClient::Clipboard(message));
    }
}

impl CliprdrBackend for ClipboardChannel {
    fn temporary_directory(&self) -> &str {
        ""
    }

    fn client_capabilities(&self) -> ClipboardGeneralCapabilityFlags {
        ClipboardGeneralCapabilityFlags::USE_LONG_FORMAT_NAMES
    }

    fn on_ready(&mut self) {}

    fn on_request_format_list(&mut self) {}

    fn on_process_negotiated_capabilities(&mut self, _: ClipboardGeneralCapabilityFlags) {}

    fn on_remote_copy(&mut self, formats: &[ClipboardFormat]) {
        let mut known: Vec<(Kind, ClipboardFormatId)> = Vec::new();
        for format in formats {
            if let Some(kind) = Kind::of(format)
                && known.iter().all(|(other, _)| *other != kind)
            {
                known.push((kind, format.id()));
            }
        }
        self.send(FromClipboard::Copied(known));
    }

    fn on_format_data_request(&mut self, request: FormatDataRequest) {
        let format = request.format;
        let kind = Kind::of(&ClipboardFormat::new(format)).or(Kind::of_id(format));
        self.send(FromClipboard::Asked(kind));
    }

    fn on_format_data_response(&mut self, response: FormatDataResponse<'_>) {
        let data = (!response.is_error()).then(|| response.into_data().into_owned());
        self.send(FromClipboard::Answer(data));
    }

    fn on_file_contents_request(&mut self, _: FileContentsRequest) {}

    fn on_file_contents_response(&mut self, _: FileContentsResponse<'_>) {}

    fn on_lock(&mut self, _: LockDataId) {}

    fn on_unlock(&mut self, _: LockDataId) {}
}

struct Sound(Part, Speakers);

impl ServerEventSender for Sound {
    fn set_sender(&mut self, _: mpsc::UnboundedSender<ServerEvent>) {}
}

impl SoundServerFactory for Sound {
    fn build_backend(&self) -> Box<dyn RdpsndServerHandler> {
        Box::new(self.1.for_client(self.0.arrival().events.clone()))
    }
}

/// Leaves out the extra channel for the mouse. FreeRDP would send positions
/// there and relative motion here, and the server drops what comes here once
/// the extra channel is in use.
struct OneMouse;

impl DynamicChannelFactory for OneMouse {
    fn attach(&self, mut channels: DrdynvcServer) -> DrdynvcServer {
        if let Some(id) = channels.get_channel_id_by_type::<AInputHandler>() {
            channels.close_channel(id);
        }
        channels
    }
}

/// The server's end of the RAIL channel.
struct RailChannel(Arc<Arrival>);

impl std::fmt::Debug for RailChannel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RailChannel")
    }
}

impl_as_any!(RailChannel);

impl SvcProcessor for RailChannel {
    fn channel_name(&self) -> ChannelName {
        rail_channel()
    }

    fn start(&mut self) -> PduResult<Vec<SvcMessage>> {
        Ok(vec![message(RailPdu::HandshakeEx(HandshakeExPdu {
            build_number: 0,
            flags: HandshakeExPdu::HIDEF | HandshakeExPdu::EXTENDED_SPI,
        }))])
    }

    fn process(&mut self, payload: &[u8]) -> PduResult<Vec<SvcMessage>> {
        let pdu = match decode::<RailPdu>(payload) {
            Ok(pdu) => pdu,
            Err(error) => {
                debug!(%error, "ignored a RAIL message");
                return Ok(Vec::new());
            }
        };
        match pdu {
            RailPdu::Handshake(_) | RailPdu::HandshakeEx(_) => {
                self.0.add(|parts| parts.rail_ready = true);
            }
            // Never start a program because the RDP client asked for it. The
            // agent decides what runs. A client always asks, and disconnects
            // when it is refused, so this reports a success and does nothing.
            RailPdu::Execute(ref execute) => {
                self.0.started.store(true, Ordering::Release);
                // Only wakes it up.
                let _ = self.0.to_main.send(FromClient::Rail(pdu.clone()));
                return Ok(vec![message(RailPdu::ExecuteResult(ExecuteResultPdu {
                    flags: execute.flags,
                    result: ExecuteResult::Ok,
                    raw_result: 0,
                    executable: execute.executable.clone(),
                }))]);
            }
            pdu => {
                let _ = self.0.to_main.send(FromClient::Rail(pdu));
            }
        }
        Ok(Vec::new())
    }
}

impl SvcServerProcessor for RailChannel {}

fn message(pdu: RailPdu) -> SvcMessage {
    SvcMessage::from(pdu).with_flags(ChannelFlags::SHOW_PROTOCOL)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_failure_ends_only_the_connection() {
        assert_eq!(survive(async { 1 }).await, Some(1));
        let broken = async {
            tokio::task::yield_now().await;
            panic!("as if a message were broken");
        };
        assert_eq!(survive::<()>(broken).await, None);
    }

    #[test]
    fn a_monitor_can_be_left_of_the_first_one() {
        use ironrdp_pdu::gcc::MonitorFlags;
        let monitor = |left, right| Monitor {
            left,
            top: 0,
            right,
            bottom: 899,
            flags: MonitorFlags::empty(),
        };
        let area = |x, width| Screen::new(Rectangle::new((x, 0).into(), (width, 900).into()));
        let (places, origin) = screens(&[monitor(0, 1399), monitor(-1000, -1)]);
        assert_eq!(places, [area(1000, 1400), area(0, 1000)]);
        assert_eq!(origin, (-1000, 0).into());
        assert_eq!(screens(&[]), (Vec::new(), (0, 0).into()));
    }
}
