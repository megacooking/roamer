//! Runs each app in a compositor of its own, and never on the host's desktop.

use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use async_trait::async_trait;
use roamer_protocol::message::{App, AppId, Session, SessionId};

use crate::backend::{Backend, BackendError, Stream};

pub mod desktop;
mod session;
mod sound;

use session::Running;

/// What the host's owner can choose.
#[derive(Debug, Clone)]
pub struct Options {
    /// The program `roamer-compositor`.
    pub compositor: PathBuf,
    /// What the compositor takes for `--gpu`.
    pub gpu: String,
    pub max_fps: u32,
    /// The size of text and, where the toolkit can do it, of everything else.
    pub scale_percent: u16,
}

type Sessions = Arc<Mutex<BTreeMap<SessionId, Arc<Running>>>>;

pub struct LinuxBackend {
    options: Options,
    sessions: Sessions,
}

impl LinuxBackend {
    pub fn new(options: Options) -> Self {
        Self {
            options,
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

    async fn launch(&self, app: &AppId, _take_over: bool) -> Result<Session, BackendError> {
        let mut found = desktop::find(&desktop::application_directories());
        let launcher = found.remove(app).ok_or(BackendError::UnknownApp)?;
        let running = Running::start(&self.options, launcher, self.sessions.clone()).await?;
        Ok(running.session().clone())
    }

    async fn sessions(&self) -> Result<Vec<Session>, BackendError> {
        let sessions = lock(&self.sessions);
        Ok(sessions.values().map(|r| r.session().clone()).collect())
    }

    async fn attach(&self, session: &SessionId) -> Result<Box<dyn Stream>, BackendError> {
        Ok(Box::new(self.get(session)?.attach().await?))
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
