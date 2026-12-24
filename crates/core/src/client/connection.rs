//! Talks to one host.

use std::{
    io,
    net::{Ipv4Addr, Ipv6Addr, SocketAddr},
};

use quinn::{Connection, Endpoint, RecvStream, SendStream, VarInt};
use roamer_protocol::{
    frame::{self, FrameError, MAX_REPLY},
    identity::{Fingerprint, Identity},
    lanes,
    message::{
        App, AppId, Open, PairChallenge, PairFinish, Paired, Refusal, Request, Session, SessionId,
    },
    pairing::{ClientPairing, Code, Parties, Rejected},
    transport::{self, Expect, SERVER_NAME, TransportError},
};
use serde::de::DeserializeOwned;
use tokio::io::{AsyncRead, AsyncWrite, Join};

/// A byte stream to a session.
pub type Tunnel = Join<RecvStream, SendStream>;

/// The messages of a session.
pub struct Streaming {
    connection: Connection,
    end: (SendStream, RecvStream),
}

impl Streaming {
    /// Carries the messages between the session and a pipe until either side ends.
    /// Dropping this only disconnects.
    pub async fn carry(self, pipe: impl AsyncRead + AsyncWrite) -> io::Result<()> {
        lanes::carry(self.connection, self.end, pipe, lanes::LARGEST_FROM_HOST).await
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("could not find {address}: {source}")]
    Resolve { address: String, source: io::Error },
    #[error("could not open a network socket: {0}")]
    Socket(#[source] io::Error),
    #[error("could not reach the agent at {address}: {reason}")]
    Unreachable { address: String, reason: String },
    /// Either the agent was reinstalled, or someone pretends to be the host.
    #[error(
        "{address} is not the host you paired with: its certificate has changed. If you \
         reinstalled the agent there, forget the host and pair again"
    )]
    WrongHost { address: String },
    #[error(transparent)]
    Transport(#[from] TransportError),
    #[error(transparent)]
    Frame(FrameError),
    #[error("the connection was lost: {0}")]
    Lost(String),
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error(transparent)]
    Pairing(#[from] Rejected),
}

impl From<FrameError> for ClientError {
    fn from(error: FrameError) -> Self {
        match error {
            FrameError::Io(error) => Self::Lost(error.to_string()),
            other => Self::Frame(other),
        }
    }
}

/// An encrypted connection to a host.
#[derive(Debug)]
pub struct Client {
    connection: Connection,
    endpoint: Endpoint,
}

impl Client {
    /// Connects to a paired host. `address` is a name or IP address and a port.
    pub async fn connect(
        identity: &Identity,
        address: &str,
        pin: Fingerprint,
    ) -> Result<Self, ClientError> {
        Self::open(identity, address, Expect::Pinned(pin)).await
    }

    /// Pairs with a host. Returns the certificate to pin, and the host's name.
    pub async fn pair(
        identity: &Identity,
        address: &str,
        code: Code,
        client_name: String,
    ) -> Result<(Fingerprint, Paired), ClientError> {
        let client = Self::open(identity, address, Expect::Unknown).await?;
        let host = transport::peer_fingerprint(&client.connection)
            .ok_or_else(|| ClientError::Lost("the host has no certificate".to_owned()))?;
        let parties = Parties {
            client: identity.fingerprint(),
            host,
        };
        let (pairing, credential_request) = ClientPairing::start(code)?;
        let request = Request::Pair {
            client_name,
            credential_request,
        };
        let (mut send, mut receive) = client.start(&Open::Request(request)).await?;
        let challenge: PairChallenge = read_reply(&mut receive).await?;
        // From here on the host is known to have the code and this certificate.
        let credential_finalization = pairing.finish(&challenge.credential_response, parties)?;
        let finish = PairFinish {
            credential_finalization,
        };
        frame::write(&mut send, &finish).await?;
        let paired = read_reply(&mut receive).await?;
        client.disconnect().await;
        Ok((host, paired))
    }

    pub async fn apps(&self) -> Result<Vec<App>, ClientError> {
        self.request(Request::ListApps).await
    }

    /// `take_over` means that the user agreed to end someone else's use of the host.
    pub async fn launch(&self, app: AppId, take_over: bool) -> Result<Session, ClientError> {
        self.request(Request::Launch { app, take_over }).await
    }

    pub async fn sessions(&self) -> Result<Vec<Session>, ClientError> {
        self.request(Request::ListSessions).await
    }

    /// Ends the app. `discard_unsaved` means that the user agreed to lose
    /// unsaved work. To only disconnect, drop the [`Tunnel`].
    pub async fn close(
        &self,
        session: SessionId,
        discard_unsaved: bool,
    ) -> Result<(), ClientError> {
        let request = Request::Close {
            session,
            discard_unsaved,
        };
        self.request(request).await
    }

    /// Connects to a session's backend.
    pub async fn tunnel(&self, session: SessionId) -> Result<Tunnel, ClientError> {
        let (send, mut receive) = self.start(&Open::Tunnel { session }).await?;
        read_reply::<()>(&mut receive).await?;
        Ok(tokio::io::join(receive, send))
    }

    /// Connects to a session that offers [`stream`](roamer_protocol::stream). A client
    /// can do this only once, but the other requests still work.
    pub async fn stream(&self, session: SessionId) -> Result<Streaming, ClientError> {
        let (send, mut receive) = self.start(&Open::Stream { session }).await?;
        read_reply::<()>(&mut receive).await?;
        Ok(Streaming {
            connection: self.connection.clone(),
            end: (send, receive),
        })
    }

    /// Says goodbye, so that the host notices at once. Sessions keep running.
    pub async fn disconnect(self) {
        self.connection.close(VarInt::from_u32(0), b"");
        self.endpoint.wait_idle().await;
    }

    async fn open(identity: &Identity, address: &str, expect: Expect) -> Result<Self, ClientError> {
        let resolve = |source| ClientError::Resolve {
            address: address.to_owned(),
            source,
        };
        let found = tokio::net::lookup_host(address).await.map_err(resolve)?;
        let mut last = resolve(io::ErrorKind::NotFound.into());
        // A name often has an IPv6 and an IPv4 address, and one may not work.
        for candidate in found {
            match Self::open_one(identity, address, candidate, expect).await {
                Err(error @ ClientError::Unreachable { .. }) => last = error,
                result => return result,
            }
        }
        Err(last)
    }

    async fn open_one(
        identity: &Identity,
        address: &str,
        candidate: SocketAddr,
        expect: Expect,
    ) -> Result<Self, ClientError> {
        let (config, wrong_host) = transport::client_config(identity, expect)?;
        let any: SocketAddr = match candidate {
            SocketAddr::V4(_) => (Ipv4Addr::UNSPECIFIED, 0).into(),
            SocketAddr::V6(_) => (Ipv6Addr::UNSPECIFIED, 0).into(),
        };
        let endpoint = Endpoint::client(any).map_err(ClientError::Socket)?;
        let unreachable = |reason: String| ClientError::Unreachable {
            address: address.to_owned(),
            reason,
        };
        let connecting = endpoint
            .connect_with(config, candidate, SERVER_NAME)
            .map_err(|error| unreachable(error.to_string()))?;
        match connecting.await {
            Ok(connection) => Ok(Self {
                connection,
                endpoint,
            }),
            Err(_) if wrong_host.detected() => Err(ClientError::WrongHost {
                address: address.to_owned(),
            }),
            Err(error) => Err(unreachable(error.to_string())),
        }
    }

    async fn request<T: DeserializeOwned>(&self, request: Request) -> Result<T, ClientError> {
        let (_send, mut receive) = self.start(&Open::Request(request)).await?;
        read_reply(&mut receive).await
    }

    async fn start(&self, open: &Open) -> Result<(SendStream, RecvStream), ClientError> {
        let lost = |error: quinn::ConnectionError| ClientError::Lost(error.to_string());
        let (mut send, receive) = self.connection.open_bi().await.map_err(lost)?;
        frame::write(&mut send, open).await?;
        Ok((send, receive))
    }
}

async fn read_reply<T: DeserializeOwned>(receive: &mut RecvStream) -> Result<T, ClientError> {
    let reply: Result<T, Refusal> = frame::read(receive, MAX_REPLY).await?;
    Ok(reply?)
}
