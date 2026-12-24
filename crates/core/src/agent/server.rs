//! Answers clients. Every check that protects the host is in this file.

use std::{
    io,
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use quinn::{
    Connection, Endpoint, EndpointConfig, Incoming, RecvStream, SendStream, ServerConfig,
    TokioRuntime,
};
use roamer_protocol::{
    frame::{self, FrameError, MAX_REQUEST},
    identity::Fingerprint,
    lanes,
    message::{App, AppId, Open, PairChallenge, PairFinish, Paired, Refusal, Request, SessionId},
    pairing::Parties,
    transport::{self, TransportError},
};
use serde::Serialize;
use socket2::{Domain, Socket, Type};
use tokio::time::{sleep, timeout};
use tracing::{info, warn};

use crate::{
    agent::{
        backend::{Backend, BackendError},
        store::{Client, Store},
    },
    state::StoreError,
};

/// How long a client may take to send a request.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// How soon an open tunnel ends after its client was unpaired.
const UNPAIR_CHECK: Duration = Duration::from_secs(1);
const MAX_CLIENT_NAME: usize = 64;

#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Transport(#[from] TransportError),
    #[error("could not listen on UDP {address}: {source}")]
    Listen {
        address: SocketAddr,
        source: io::Error,
    },
}

pub struct Agent {
    endpoint: Endpoint,
    shared: Arc<Shared>,
}

struct Shared {
    store: Store,
    backend: Arc<dyn Backend>,
    host: Fingerprint,
    host_name: String,
}

impl Agent {
    pub fn bind(
        store: Store,
        backend: Arc<dyn Backend>,
        address: SocketAddr,
        host_name: String,
    ) -> Result<Self, StartError> {
        let identity = store.identity()?;
        let config = transport::server_config(&identity)?;
        let endpoint =
            listen(config, address).map_err(|source| StartError::Listen { address, source })?;
        let shared = Arc::new(Shared {
            store,
            backend,
            host: identity.fingerprint(),
            host_name,
        });
        Ok(Self { endpoint, shared })
    }

    pub fn address(&self) -> io::Result<SocketAddr> {
        self.endpoint.local_addr()
    }

    /// Serves clients until [`Agent::stop`].
    pub async fn run(&self) {
        while let Some(incoming) = self.endpoint.accept().await {
            tokio::spawn(self.shared.clone().serve(incoming));
        }
    }

    /// Disconnects every client and stops the backend.
    pub async fn stop(&self) {
        self.endpoint.close(0_u8.into(), b"the agent is stopping");
        self.shared.backend.stop().await;
        self.endpoint.wait_idle().await;
    }
}

/// Opens the port. `[::]` also takes IPv4, which Windows does not do by itself.
fn listen(config: ServerConfig, address: SocketAddr) -> io::Result<Endpoint> {
    let socket = Socket::new(Domain::for_address(address), Type::DGRAM, None)?;
    if address.is_ipv6() {
        socket.set_only_v6(false)?;
    }
    socket.bind(&address.into())?;
    let runtime = Arc::new(TokioRuntime);
    Endpoint::new(
        EndpointConfig::default(),
        Some(config),
        socket.into(),
        runtime,
    )
}

impl Shared {
    async fn serve(self: Arc<Self>, incoming: Incoming) {
        let from = incoming.remote_address();
        let connection = match incoming.await {
            Ok(connection) => connection,
            Err(error) => return info!(%from, %error, "handshake failed"),
        };
        // TLS already required a certificate, so this always finds one.
        let Some(client) = transport::peer_fingerprint(&connection) else {
            return connection.close(1_u8.into(), b"no certificate");
        };
        let streams = Arc::new(AtomicBool::new(false));
        while let Ok((send, receive)) = connection.accept_bi().await {
            let stream = ClientStream {
                shared: self.clone(),
                connection: connection.clone(),
                client,
                streams: streams.clone(),
                send,
                receive,
            };
            tokio::spawn(async move {
                if let Err(error) = stream.serve().await {
                    info!(%from, %client, %error, "a request ended early");
                }
            });
        }
    }

    async fn published_apps(&self) -> Result<Vec<App>, Refusal> {
        let published = self.store.published().map_err(internal)?;
        let mut apps = self.backend.apps().await.map_err(refuse_app(None))?;
        apps.retain(|app| published.contains(&app.id));
        apps.sort_by(|a, b| (&a.name, &a.id).cmp(&(&b.name, &b.id)));
        Ok(apps)
    }
}

struct ClientStream {
    shared: Arc<Shared>,
    connection: Connection,
    client: Fingerprint,
    /// The connection carries the messages of a session.
    streams: Arc<AtomicBool>,
    send: SendStream,
    receive: RecvStream,
}

impl ClientStream {
    async fn serve(mut self) -> Result<(), FrameError> {
        let open = match self.read().await {
            Ok(open) => open,
            // The reply carries our version, so the client can explain the problem.
            Err(FrameError::Io(error)) => return Err(error.into()),
            Err(error) => {
                let detail = error.to_string();
                return self.reply(&refused(Refusal::BadRequest { detail })).await;
            }
        };
        if let Open::Request(Request::Pair {
            client_name,
            credential_request,
        }) = open
        {
            return self.pair(client_name, credential_request).await;
        }
        // Nothing below this line is for unpaired clients.
        if let Err(refusal) = self.require_paired() {
            return self.reply(&refused(refusal)).await;
        }
        match open {
            Open::Request(request) => self.answer(request).await,
            Open::Tunnel { session } => self.tunnel(session).await,
            Open::Stream { session } => self.stream(session).await,
        }
    }

    fn require_paired(&self) -> Result<(), Refusal> {
        match self.shared.store.is_paired(self.client) {
            Ok(true) => Ok(()),
            Ok(false) => Err(Refusal::NotPaired),
            Err(error) => Err(internal(error)),
        }
    }

    async fn answer(mut self, request: Request) -> Result<(), FrameError> {
        let shared = self.shared.clone();
        match request {
            // `serve` has handled this one.
            Request::Pair { .. } => self.reply(&refused(Refusal::PairingRejected)).await,
            Request::ListApps => self.reply(&shared.published_apps().await).await,
            Request::ListSessions => {
                let sessions = shared.backend.sessions().await;
                self.reply(&sessions.map_err(refuse_app(None))).await
            }
            Request::Launch { app, take_over } => {
                let result = self.launch(app, take_over).await;
                self.reply(&result).await
            }
            Request::Close {
                session,
                discard_unsaved,
            } => {
                let result = if discard_unsaved {
                    let closed = shared.backend.close(&session).await;
                    closed.map_err(refuse_session(&session))
                } else {
                    Err(Refusal::CloseNotConfirmed)
                };
                info!(client = %self.client, %session, ?result, "close");
                self.reply(&result).await
            }
        }
    }

    async fn launch(
        &self,
        app: AppId,
        take_over: bool,
    ) -> Result<roamer_protocol::message::Session, Refusal> {
        // An unpublished app and a missing one look the same to the client.
        let apps = self.shared.published_apps().await?;
        if !apps.iter().any(|published| published.id == app) {
            return Err(Refusal::UnknownApp { app });
        }
        let launched = self.shared.backend.launch(&app, take_over).await;
        let result = launched.map_err(refuse_app(Some(&app)));
        let session = result.as_ref().map(|session| session.id.as_str());
        info!(client = %self.client, %app, ?session, "launch");
        result
    }

    async fn tunnel(mut self, session: SessionId) -> Result<(), FrameError> {
        let mut backend = match self.shared.backend.attach(&session).await {
            Ok(stream) => stream,
            Err(error) => {
                let refusal = refuse_session(&session)(error);
                return self.reply(&refused(refusal)).await;
            }
        };
        self.reply_and_continue(&Ok::<_, Refusal>(())).await?;
        info!(client = %self.client, %session, "connected");
        let (shared, client) = (self.shared.clone(), self.client);
        let mut remote = tokio::io::join(&mut self.receive, &mut self.send);
        tokio::select! {
            result = tokio::io::copy_bidirectional(&mut remote, &mut backend) => {
                let error = result.err().map(|error| error.to_string());
                info!(%client, %session, error, "disconnected");
            }
            () = until_unpaired(&shared.store, client) => {
                info!(%client, %session, "disconnected because the client was unpaired");
                self.connection.close(1_u8.into(), b"unpaired");
            }
        }
        Ok(())
    }

    async fn stream(mut self, session: SessionId) -> Result<(), FrameError> {
        if self.streams.swap(true, Ordering::Relaxed) {
            let detail = "this connection already shows a session".to_owned();
            return self.reply(&refused(Refusal::BadRequest { detail })).await;
        }
        let backend = match self.shared.backend.stream(&session).await {
            Ok(stream) => stream,
            Err(error) => {
                self.streams.store(false, Ordering::Relaxed);
                let refusal = refuse_session(&session)(error);
                return self.reply(&refused(refusal)).await;
            }
        };
        self.reply_and_continue(&Ok::<_, Refusal>(())).await?;
        info!(client = %self.client, %session, "connected without RDP");
        let end = (self.send, self.receive);
        let carried = lanes::carry(
            self.connection.clone(),
            end,
            backend,
            lanes::LARGEST_FROM_CLIENT,
        );
        let client = self.client;
        tokio::select! {
            result = carried => {
                let error = result.err().map(|error| error.to_string());
                info!(%client, %session, error, "disconnected");
            }
            () = until_unpaired(&self.shared.store, client) => {
                info!(%client, %session, "disconnected because the client was unpaired");
                self.connection.close(1_u8.into(), b"unpaired");
            }
        }
        Ok(())
    }

    async fn pair(
        mut self,
        client_name: String,
        credential_request: Vec<u8>,
    ) -> Result<(), FrameError> {
        let parties = Parties {
            client: self.client,
            host: self.shared.host,
        };
        // This writes the attempt to disk before the client learns anything.
        let offer = self.shared.store.use_attempt();
        let started = offer.and_then(|offer| {
            let (pairing, response) = offer.respond(&credential_request, parties)?;
            Ok((offer, pairing, response))
        });
        let (offer, pairing, credential_response) = match started {
            Ok(started) => started,
            Err(error) => return self.refuse_pairing(error).await,
        };
        let challenge = PairChallenge {
            credential_response,
        };
        self.reply_and_continue(&Ok::<_, Refusal>(challenge))
            .await?;
        let answer: PairFinish = self.read().await?;
        let client = Client {
            fingerprint: self.client,
            name: printable(&client_name),
        };
        let paired = pairing
            .finish(&answer.credential_finalization, parties)
            .map_err(StoreError::from)
            .and_then(|()| self.shared.store.complete_pairing(&offer, client));
        if let Err(error) = paired {
            return self.refuse_pairing(error).await;
        }
        info!(client = %self.client, "paired");
        let host_name = self.shared.host_name.clone();
        self.reply(&Ok::<_, Refusal>(Paired { host_name })).await
    }

    async fn refuse_pairing(&mut self, error: StoreError) -> Result<(), FrameError> {
        warn!(client = %self.client, %error, "pairing failed");
        let refusal = match error {
            StoreError::Pairing(_) => Refusal::PairingRejected,
            other => internal(other),
        };
        self.reply(&refused(refusal)).await
    }

    async fn read<T: serde::de::DeserializeOwned>(&mut self) -> Result<T, FrameError> {
        let late = |_| FrameError::Io(io::ErrorKind::TimedOut.into());
        timeout(REQUEST_TIMEOUT, frame::read(&mut self.receive, MAX_REQUEST))
            .await
            .map_err(late)?
    }

    async fn reply<T: Serialize>(&mut self, body: &Result<T, Refusal>) -> Result<(), FrameError> {
        self.reply_and_continue(body).await?;
        // Fails only if the client is gone, and then nobody is waiting for it.
        let _ = self.send.finish();
        Ok(())
    }

    async fn reply_and_continue<T: Serialize>(
        &mut self,
        body: &Result<T, Refusal>,
    ) -> Result<(), FrameError> {
        frame::write(&mut self.send, body).await
    }
}

async fn until_unpaired(store: &Store, client: Fingerprint) {
    // An unreadable list also ends the tunnel, because nothing vouches for the client.
    while store.is_paired(client).unwrap_or(false) {
        sleep(UNPAIR_CHECK).await;
    }
}

fn refused(refusal: Refusal) -> Result<(), Refusal> {
    Err(refusal)
}

/// The details can name files on the host, so only the host's log gets them.
fn internal(error: StoreError) -> Refusal {
    warn!(%error, "the agent has a problem");
    let detail = "the agent has a problem. Its log on the host says more".to_owned();
    Refusal::Failed { detail }
}

fn refuse_app(app: Option<&AppId>) -> impl Fn(BackendError) -> Refusal {
    move |error| match (error, app) {
        (BackendError::UnknownApp, Some(app)) => Refusal::UnknownApp { app: app.clone() },
        (BackendError::HostInUse { user }, _) => Refusal::HostInUse { user },
        (error, _) => Refusal::Failed {
            detail: error.to_string(),
        },
    }
}

fn refuse_session(session: &SessionId) -> impl Fn(BackendError) -> Refusal {
    move |error| match error {
        BackendError::UnknownSession => Refusal::UnknownSession {
            session: session.clone(),
        },
        error => refuse_app(None)(error),
    }
}

/// The owner sees this name in a terminal, so it must not carry control codes.
fn printable(name: &str) -> String {
    let safe = name.chars().filter(|c| !c.is_control());
    safe.take(MAX_CLIENT_NAME).collect()
}
