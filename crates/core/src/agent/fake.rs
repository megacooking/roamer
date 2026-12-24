//! A backend without a display, for tests. A session repeats what it is sent.

use std::{
    collections::BTreeMap,
    sync::{Mutex, MutexGuard, PoisonError},
};

use async_trait::async_trait;
use roamer_protocol::{
    message::{App, AppId, Connection, Session, SessionId},
    stream,
};
use serde_json::json;
use tokio::io::AsyncWriteExt;

use crate::agent::backend::{Backend, BackendError, Stream};

pub const NAME: &str = "fake";

struct Running {
    session: Session,
    connections: u32,
}

/// Pretends that `apps` are installed and that `user` may be signed in.
#[derive(Default)]
pub struct FakeBackend {
    apps: Vec<App>,
    user: Option<String>,
    sessions: Mutex<BTreeMap<SessionId, Running>>,
}

impl FakeBackend {
    pub fn new(apps: &[(&str, &str)]) -> Self {
        let app = |&(id, name): &(&str, &str)| App {
            id: id.parse().expect("test IDs are valid"),
            name: name.to_owned(),
        };
        Self {
            apps: apps.iter().map(app).collect(),
            ..Self::default()
        }
    }

    pub fn in_use_by(mut self, user: &str) -> Self {
        self.user = Some(user.to_owned());
        self
    }

    fn running(&self) -> MutexGuard<'_, BTreeMap<SessionId, Running>> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[async_trait]
impl Backend for FakeBackend {
    async fn apps(&self) -> Result<Vec<App>, BackendError> {
        Ok(self.apps.clone())
    }

    async fn launch(&self, app: &AppId, take_over: bool) -> Result<Session, BackendError> {
        let found = self.apps.iter().find(|a| a.id == *app);
        let app = found.ok_or(BackendError::UnknownApp)?.clone();
        if let Some(user) = self.user.clone().filter(|_| !take_over) {
            return Err(BackendError::HostInUse { user });
        }
        let mut running = self.running();
        let id = format!("{}-{}", app.id, rand::random::<u32>());
        let id = SessionId::try_from(id).expect("an app ID and a number are valid");
        let connection = Connection {
            backend: NAME.to_owned(),
            details: json!({ "greeting": app.name }),
        };
        let session = Session {
            id: id.clone(),
            app,
            connection,
            also: vec![
                stream::Details {
                    version: 0,
                    on_request: false,
                }
                .into_connection(),
            ],
        };
        let new = Running {
            session: session.clone(),
            connections: 0,
        };
        running.insert(id, new);
        Ok(session)
    }

    async fn sessions(&self) -> Result<Vec<Session>, BackendError> {
        Ok(self.running().values().map(|r| r.session.clone()).collect())
    }

    async fn attach(&self, session: &SessionId) -> Result<Box<dyn Stream>, BackendError> {
        let number = {
            let mut running = self.running();
            let found = running.get_mut(session);
            let running = found.ok_or(BackendError::UnknownSession)?;
            running.connections += 1;
            running.connections
        };
        let (ours, theirs) = tokio::io::duplex(1024);
        tokio::spawn(async move {
            let (mut read, mut write) = tokio::io::split(ours);
            write
                .write_all(format!("connection {number}\n").as_bytes())
                .await?;
            tokio::io::copy(&mut read, &mut write).await?;
            write.shutdown().await
        });
        Ok(Box::new(theirs))
    }

    /// Repeats every message.
    async fn stream(&self, session: &SessionId) -> Result<Box<dyn Stream>, BackendError> {
        if !self.running().contains_key(session) {
            return Err(BackendError::UnknownSession);
        }
        let (ours, theirs) = tokio::io::duplex(1024);
        tokio::spawn(async move {
            let (mut read, mut write) = tokio::io::split(ours);
            tokio::io::copy(&mut read, &mut write).await
        });
        Ok(Box::new(theirs))
    }

    async fn close(&self, session: &SessionId) -> Result<(), BackendError> {
        let removed = self.running().remove(session);
        removed.map(drop).ok_or(BackendError::UnknownSession)
    }
}
