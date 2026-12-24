//! Shows sessions. The host offers one or more ways, and there is a viewer for each.

use std::{fmt, io, net::SocketAddr};

use async_trait::async_trait;
use roamer_protocol::{
    identity::Fingerprint,
    message::{Connection, Session},
    rdp, stream,
};
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, copy},
    net::TcpStream,
};
use tracing::debug;

use crate::client::{
    Client, ClientError, connection::Tunnel, freerdp::FreeRdp, local::LocalPort, logins::LoginError,
};

/// More than a host sends before it has accepted the login, and less than the
/// first picture of an app.
const LOGIN_BYTES: u64 = 16 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum ViewError {
    #[error("the host shows this app with \"{0}\", which this client does not support")]
    UnsupportedBackend(String),
    #[error("the host cannot show this app with \"{0}\"")]
    NotOffered(Backend),
    #[error("the host sent connection details that this client cannot use: {0}")]
    BadDetails(String),
    #[error("could not open a local port: {0}")]
    LocalPort(io::Error),
    /// Save one with [`SavedLogin`](crate::client::logins::SavedLogin) and try again.
    #[error("this host needs the password of {account}")]
    LoginNeeded { account: String },
    #[error("the host refused the user name or the password")]
    LoginRefused,
    #[error(transparent)]
    Login(#[from] LoginError),
    /// Only on Windows, where [`install`](crate::client::freerdp::install) installs it.
    #[error("FreeRDP is not installed")]
    NotInstalled,
    #[error("{0}")]
    Viewer(String),
    #[error(transparent)]
    Client(#[from] ClientError),
}

/// The backends that the user can choose from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Backend {
    /// Roamer's own. Windows hosts have it only if their owner allows it.
    Stream,
    /// FreeRDP, for all.
    Rdp,
}

impl Backend {
    pub const ALL: [Self; 2] = [Self::Stream, Self::Rdp];

    pub fn name(self) -> &'static str {
        match self {
            Self::Stream => stream::BACKEND,
            Self::Rdp => rdp::BACKEND,
        }
    }
}

impl fmt::Display for Backend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

pub type OnShown = Box<dyn FnOnce() + Send>;

/// Shows one kind of backend, usually by running another program.
#[async_trait]
pub trait Viewer: Send + Sync {
    /// The backend name that the host uses in [`Connection::backend`].
    fn backend(&self) -> &str;

    /// Reports what is missing to show a session, such as a login.
    async fn ready(&self, connection: &Connection) -> Result<(), ViewError>;

    /// Shows the session until the user or the host ends the connection. Calls `shown`
    /// once there is a first picture. Has to stop if the future is dropped.
    async fn view(
        &self,
        client: &Client,
        session: &Session,
        connection: &Connection,
        shown: OnShown,
    ) -> Result<(), ViewError>;
}

/// All viewers for a host, the best one first. With `only`, there is no other.
pub fn viewers(host: Fingerprint, only: Option<Backend>) -> Vec<Box<dyn Viewer>> {
    let mut viewers: Vec<Box<dyn Viewer>> = Vec::new();
    #[cfg(any(target_os = "linux", windows))]
    viewers.push(Box::new(crate::client::streaming::Streaming {
        is_asked_for: only.is_some(),
    }));
    viewers.push(Box::new(FreeRdp::new(host)));
    viewers.retain(|viewer| only.is_none_or(|only| only.name() == viewer.backend()));
    viewers
}

struct Choice<'a> {
    viewer: &'a dyn Viewer,
    connection: &'a Connection,
    /// What a better one was missing.
    missing: Option<ViewError>,
}

/// Finds the first viewer that the host has a connection for and that is ready.
/// Otherwise it returns what the last one is missing.
async fn choose<'a>(
    session: &'a Session,
    viewers: &'a [Box<dyn Viewer>],
) -> Result<Choice<'a>, ViewError> {
    let mut missing = None;
    for viewer in viewers {
        let mut offered = std::iter::once(&session.connection).chain(&session.also);
        let Some(connection) = offered.find(|it| it.backend == viewer.backend()) else {
            continue;
        };
        match viewer.ready(connection).await {
            Ok(()) => {
                return Ok(Choice {
                    viewer: viewer.as_ref(),
                    connection,
                    missing,
                });
            }
            Err(error) => {
                debug!(%error, backend = viewer.backend(), "cannot use this");
                missing = Some(error);
            }
        }
    }
    if viewers.is_empty() {
        let text = "this computer can only show apps with \"rdp\"";
        return Err(ViewError::Viewer(text.to_owned()));
    }
    let chosen = match viewers {
        [only] => Backend::ALL
            .into_iter()
            .find(|it| it.name() == only.backend()),
        _ => None,
    };
    Err(missing.unwrap_or_else(|| match chosen {
        Some(backend) => ViewError::NotOffered(backend),
        None => ViewError::UnsupportedBackend(session.connection.backend.clone()),
    }))
}

/// Reports what [`show`] would find missing, without connecting.
pub async fn ready(session: &Session, viewers: &[Box<dyn Viewer>]) -> Result<(), ViewError> {
    choose(session, viewers).await.map(drop)
}

/// Shows a session until the user or the host ends the connection. Calls `shown`
/// once there is a first picture.
///
/// Returning, or dropping this, only disconnects. The app keeps running.
pub async fn show(
    client: &Client,
    session: &Session,
    viewers: &[Box<dyn Viewer>],
    shown: impl FnOnce() + Send + 'static,
) -> Result<(), ViewError> {
    let Choice {
        viewer,
        connection,
        missing,
    } = choose(session, viewers).await?;
    debug!(backend = viewer.backend(), "showing");
    let viewed = viewer.view(client, session, connection, Box::new(shown));
    match (viewed.await, missing) {
        // Perhaps the user would rather repair the better one.
        (Err(ViewError::Viewer(failure)), Some(missing)) => {
            let text = format!("{failure}\nA better way to show it did not work: {missing}");
            Err(ViewError::Viewer(text))
        }
        (viewed, _) => viewed,
    }
}

/// For a viewer that can only connect to an address. `view` gets one and shows the
/// session until the user leaves it.
pub async fn through_local_port<V: Future<Output = Result<(), ViewError>>>(
    client: &Client,
    session: &Session,
    shown: OnShown,
    view: impl FnOnce(SocketAddr) -> V,
) -> Result<(), ViewError> {
    let port = LocalPort::open().await.map_err(ViewError::LocalPort)?;
    let address = port.address().map_err(ViewError::LocalPort)?;
    let viewing = view(address);
    let carrying = async {
        let local = port.accept().await.map_err(ViewError::LocalPort)?;
        let tunnel = client.tunnel(session.id.clone()).await?;
        // Either side can hang up at any time, so an error here means only that.
        let _ = carry(local, tunnel, shown).await;
        Ok(())
    };
    tokio::pin!(viewing, carrying);
    tokio::select! {
        viewed = &mut viewing => viewed,
        carried = &mut carrying => {
            // The viewer has lost its connection and is about to stop.
            let viewed = viewing.await;
            carried.and(viewed)
        }
    }
}

/// Copies both ways until both sides have ended.
async fn carry(mut local: TcpStream, tunnel: Tunnel, shown: OnShown) -> io::Result<()> {
    let (mut from_host, mut to_host) = tunnel.into_inner();
    let (mut from_viewer, mut to_viewer) = local.split();
    let show = async {
        let mut login = (&mut from_host).take(LOGIN_BYTES);
        if copy(&mut login, &mut to_viewer).await? == LOGIN_BYTES {
            shown();
            copy(&mut from_host, &mut to_viewer).await?;
        }
        to_viewer.shutdown().await
    };
    let control = async {
        copy(&mut from_viewer, &mut to_host).await?;
        to_host.shutdown().await
    };
    tokio::try_join!(show, control)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use roamer_protocol::message::App;
    use serde_json::Value;

    use super::*;

    struct Fake(&'static str, bool);

    #[async_trait]
    impl Viewer for Fake {
        fn backend(&self) -> &str {
            self.0
        }

        async fn ready(&self, _: &Connection) -> Result<(), ViewError> {
            match self.1 {
                true => Ok(()),
                false => Err(ViewError::Viewer(self.0.to_owned())),
            }
        }

        async fn view(
            &self,
            _: &Client,
            _: &Session,
            _: &Connection,
            _: OnShown,
        ) -> Result<(), ViewError> {
            unreachable!()
        }
    }

    async fn chosen(offered: &[&str], viewers: &[(&'static str, bool)]) -> String {
        let connection = |name: &&str| Connection {
            backend: (*name).to_owned(),
            details: Value::Null,
        };
        let session = Session {
            id: "editor-1".parse().unwrap(),
            app: App {
                id: "editor".parse().unwrap(),
                name: "Editor".to_owned(),
            },
            connection: connection(&offered[0]),
            also: offered[1..].iter().map(connection).collect(),
        };
        let viewer = |it: &(&'static str, bool)| Box::new(Fake(it.0, it.1)) as Box<dyn Viewer>;
        let viewers: Vec<_> = viewers.iter().map(viewer).collect();
        match choose(&session, &viewers).await {
            Ok(choice) => {
                assert_eq!(choice.viewer.backend(), choice.connection.backend);
                let missing = choice.missing.map(|missing| format!(" without {missing}"));
                choice.viewer.backend().to_owned() + &missing.unwrap_or_default()
            }
            Err(error) => error.to_string(),
        }
    }

    #[tokio::test]
    async fn the_best_viewer_that_works_is_chosen() {
        let both = [("stream", true), ("rdp", true)];
        assert_eq!(chosen(&["rdp", "stream"], &both).await, "stream");
        // An older host, or Windows.
        assert_eq!(chosen(&["rdp"], &both).await, "rdp");
        // For example no Wayland.
        let broken = [("stream", false), ("rdp", true)];
        let choice = chosen(&["rdp", "stream"], &broken).await;
        assert_eq!(choice, "rdp without stream");
    }

    #[tokio::test]
    async fn without_a_viewer_the_reason_is_told() {
        let missing = [("stream", true), ("rdp", false)];
        assert_eq!(chosen(&["rdp"], &missing).await, "rdp");
        let only = [("stream", true)];
        let told = chosen(&["rdp"], &only).await;
        assert_eq!(told, "the host cannot show this app with \"stream\"");
        let told = chosen(&["vnc"], &[("stream", true), ("rdp", true)]).await;
        assert!(told.contains("\"vnc\""), "{told}");
    }
}
