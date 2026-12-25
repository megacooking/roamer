//! What a backend has to do. Adding one does not change the protocol.

use async_trait::async_trait;
use roamer_protocol::{
    message::{App, AppId, Session, SessionId},
    video::Codec,
};
use tokio::io::{AsyncRead, AsyncWrite};

/// A byte stream to a session's display server.
pub trait Stream: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Stream for T {}

#[derive(Debug, thiserror::Error)]
pub enum BackendError {
    #[error("no such app")]
    UnknownApp,
    #[error("no such session")]
    UnknownSession,
    /// Someone else is using the host, and the client did not agree to take over.
    #[error("{user} is signed in")]
    HostInUse { user: String },
    /// Goes to the client as it is, so it must not contain secrets.
    #[error("{0}")]
    Failed(String),
}

/// Something that encodes the video of apps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Encoder {
    pub name: String,
    /// The hardware that it needs.
    pub hardware: String,
    /// What keeps it from working here, with the settings of the owner.
    pub problem: Option<String>,
    /// It is only the settings. If this one is chosen, it works without them.
    pub only_settings: bool,
    /// What it encodes here with these settings, best first.
    pub codecs: Vec<Codec>,
}

/// Runs apps with an existing display server.
///
/// The agent checks pairing, the published list and confirmations before it
/// calls any of these.
#[async_trait]
pub trait Backend: Send + Sync {
    /// Every app the host could publish.
    async fn apps(&self) -> Result<Vec<App>, BackendError>;

    /// The owner has published an app. Some hosts have a list of their own.
    async fn publish(&self, _app: &AppId) -> Result<(), BackendError> {
        Ok(())
    }

    /// The owner has unpublished an app. It may be gone from the host.
    async fn unpublish(&self, _app: &AppId) -> Result<(), BackendError> {
        Ok(())
    }

    /// The encoders that the owner can choose from, best first, and whether they work
    /// with the settings of the owner. None if there is no choice.
    async fn encoders(&self) -> Result<Vec<Encoder>, BackendError> {
        Ok(Vec::new())
    }

    /// Starts an app, in a session of its own if the host can do that.
    async fn launch(&self, app: &AppId, take_over: bool) -> Result<Session, BackendError>;

    /// The sessions that are still running.
    async fn sessions(&self) -> Result<Vec<Session>, BackendError>;

    /// Connects to a session. Dropping the stream only disconnects: the app
    /// keeps running. A new stream may replace an earlier one.
    async fn attach(&self, session: &SessionId) -> Result<Box<dyn Stream>, BackendError>;

    /// Like [`Backend::attach`], but for the messages of
    /// [`stream`](roamer_protocol::stream). Only for sessions that offer them.
    async fn stream(&self, session: &SessionId) -> Result<Box<dyn Stream>, BackendError> {
        let detail = format!("{session} can only be shown over RDP");
        Err(BackendError::Failed(detail))
    }

    /// Ends a session and its app. Unsaved work is lost.
    async fn close(&self, session: &SessionId) -> Result<(), BackendError>;

    /// The agent is stopping. Ends whatever could not be reached afterwards.
    async fn stop(&self) {}
}
