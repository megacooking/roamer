//! Runs each app in a compositor of its own, and never on the host's desktop.

use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use async_trait::async_trait;
use roamer_protocol::{
    message::{App, AppId, Session, SessionId},
    stream::HELLO,
    video::Settings,
};
use tokio::io::AsyncWriteExt;

use crate::{
    agent::{
        backend::{Backend, BackendError, Encoder, Stream},
        store::{Snapping, Store},
    },
    state::StoreError,
};

pub mod desktop;
mod encoder;
mod session;
pub mod setup;
mod sound;

use session::Running;

/// The compositor beside this program, or else the one in `PATH`.
pub fn compositor() -> PathBuf {
    const NAME: &str = "roamer-compositor";
    let beside = std::env::current_exe().map(|program| program.with_file_name(NAME));
    let found = beside.ok().filter(|program| program.exists());
    found.unwrap_or_else(|| NAME.into())
}

/// What the host's owner can choose when the agent starts.
#[derive(Debug, Clone)]
pub struct Options {
    /// The program `roamer-compositor`.
    pub compositor: PathBuf,
    /// What the compositor takes for `--gpu`.
    pub gpu: String,
    /// Otherwise the screen of the client decides, and FreeRDP gets 60.
    pub max_fps: Option<u32>,
    /// The size of text and, where the toolkit can do it, of everything else.
    pub scale_percent: u16,
}

/// What the host's owner can choose at any time. It counts for the apps that start
/// from then on.
struct Chosen {
    encoder: Option<String>,
    encoder_settings: Settings,
    snapping: Snapping,
}

impl Chosen {
    fn read(store: &Store) -> Result<Self, StoreError> {
        Ok(Self {
            encoder: store.encoder()?,
            encoder_settings: store.encoder_settings()?,
            snapping: store.snapping()?,
        })
    }
}

type Sessions = Arc<Mutex<BTreeMap<SessionId, Arc<Running>>>>;

pub struct LinuxBackend {
    options: Options,
    store: Store,
    sessions: Sessions,
}

impl LinuxBackend {
    pub fn new(options: Options, store: Store) -> Self {
        Self {
            options,
            store,
            sessions: Sessions::default(),
        }
    }

    fn get(&self, id: &SessionId) -> Result<Arc<Running>, BackendError> {
        let found = lock(&self.sessions).get(id).cloned();
        found.ok_or(BackendError::UnknownSession)
    }
}

fn lock(sessions: &Sessions) -> MutexGuard<'_, BTreeMap<SessionId, Arc<Running>>> {
    sessions.lock().unwrap_or_else(PoisonError::into_inner)
}

#[async_trait]
impl Backend for LinuxBackend {
    async fn apps(&self) -> Result<Vec<App>, BackendError> {
        let found = desktop::find(&desktop::application_directories());
        Ok(found.into_values().map(|launcher| launcher.app).collect())
    }

    async fn encoders(&self) -> Result<Vec<Encoder>, BackendError> {
        let chosen = Chosen::read(&self.store);
        let chosen = chosen.map_err(|error| BackendError::Failed(error.to_string()))?;
        let Options {
            compositor, gpu, ..
        } = &self.options;
        encoder::find(compositor, gpu, &chosen.encoder_settings).await
    }

    async fn launch(&self, app: &AppId, _take_over: bool) -> Result<Session, BackendError> {
        let mut found = desktop::find(&desktop::application_directories());
        let launcher = found.remove(app).ok_or(BackendError::UnknownApp)?;
        let chosen = Chosen::read(&self.store);
        let chosen = chosen.map_err(|error| BackendError::Failed(error.to_string()))?;
        let sessions = self.sessions.clone();
        let running = Running::start(&self.options, &chosen, launcher, sessions).await?;
        Ok(running.session().clone())
    }

    async fn sessions(&self) -> Result<Vec<Session>, BackendError> {
        let sessions = lock(&self.sessions);
        Ok(sessions.values().map(|r| r.session().clone()).collect())
    }

    async fn attach(&self, session: &SessionId) -> Result<Box<dyn Stream>, BackendError> {
        Ok(Box::new(self.get(session)?.attach().await?))
    }

    async fn stream(&self, session: &SessionId) -> Result<Box<dyn Stream>, BackendError> {
        let mut stream = self.get(session)?.attach().await?;
        // By this the compositor knows that no RDP follows.
        let greeted = stream.write_all(&[HELLO]).await;
        greeted.map_err(session::failed("connect to the session"))?;
        Ok(Box::new(stream))
    }

    async fn close(&self, session: &SessionId) -> Result<(), BackendError> {
        self.get(session)?.close().await;
        Ok(())
    }

    async fn stop(&self) {
        let all: Vec<_> = lock(&self.sessions).values().cloned().collect();
        for running in &all {
            running.ask_to_end();
        }
        for running in all {
            running.close().await;
        }
    }
}
