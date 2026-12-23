//! Shows sessions. Each backend has a viewer, and the host names the backend.

use std::{io, net::SocketAddr};

use async_trait::async_trait;
use roamer_protocol::message::Session;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, copy},
    net::TcpStream,
};

use crate::{Client, ClientError, client::Tunnel, local::LocalPort, logins::LoginError};

/// More than a host sends before it has accepted the login, and less than the
/// first picture of an app.
const LOGIN_BYTES: u64 = 16 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum ViewError {
    #[error("the host shows this app with \"{0}\", which this client does not support")]
    UnsupportedBackend(String),
    #[error("the host sent connection details that this client cannot use: {0}")]
    BadDetails(String),
    #[error("could not open a local port: {0}")]
    LocalPort(io::Error),
    /// Save one with [`SavedLogin`](crate::logins::SavedLogin) and try again.
    #[error("this host needs the password of {account}")]
    LoginNeeded { account: String },
    #[error("the host refused the user name or the password")]
    LoginRefused,
    #[error(transparent)]
    Login(#[from] LoginError),
    /// Only on Windows, where [`install`](crate::freerdp::install) installs it.
    #[error("FreeRDP is not installed")]
    NotInstalled,
    #[error("{0}")]
    Viewer(String),
    #[error(transparent)]
    Client(#[from] ClientError),
}

/// Shows one kind of backend, usually by running another program.
#[async_trait]
pub trait Viewer: Send + Sync {
    /// The backend name that the host uses in [`Session::connection`].
    fn backend(&self) -> &'static str;

    /// Reports what is missing to show the session, such as a login.
    async fn ready(&self, session: &Session) -> Result<(), ViewError>;

    /// Connects to `local` and shows the session until the user leaves it.
    /// Has to stop showing it if the future is dropped.
    async fn view(&self, session: &Session, local: SocketAddr) -> Result<(), ViewError>;
}

fn viewer_of<'a>(
    session: &Session,
    viewers: &[&'a dyn Viewer],
) -> Result<&'a dyn Viewer, ViewError> {
    let backend = &session.connection.backend;
    let viewer = viewers.iter().find(|viewer| viewer.backend() == backend);
    let viewer = viewer.ok_or_else(|| ViewError::UnsupportedBackend(backend.clone()))?;
    Ok(*viewer)
}

/// Reports what [`show`] would find missing, without connecting.
pub async fn ready(session: &Session, viewers: &[&dyn Viewer]) -> Result<(), ViewError> {
    viewer_of(session, viewers)?.ready(session).await
}

/// Shows a session until the user or the host ends the connection. Calls `shown`
/// once the host has accepted the login and has sent the first picture.
///
/// Returning, or dropping this, only disconnects. The app keeps running.
pub async fn show(
    client: &Client,
    session: &Session,
    viewers: &[&dyn Viewer],
    shown: impl FnOnce() + Send,
) -> Result<(), ViewError> {
    let viewer = viewer_of(session, viewers)?;
    let port = LocalPort::open().await.map_err(ViewError::LocalPort)?;
    let address = port.address().map_err(ViewError::LocalPort)?;
    let viewing = viewer.view(session, address);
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
async fn carry(mut local: TcpStream, tunnel: Tunnel, shown: impl FnOnce()) -> io::Result<()> {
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
