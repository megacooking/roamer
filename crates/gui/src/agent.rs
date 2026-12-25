//! What the window needs of the agent on this computer: its files and its service.

use std::{net::UdpSocket, path::PathBuf, sync::Arc, time::SystemTime};

use anyhow::{Context, Result};
#[cfg(windows)]
use roamer_core::agent::windows::directory::prepare;
use roamer_core::{
    agent::{
        backend::{Backend, Encoder},
        store::{Client, Snapping, Store},
    },
    state::Side,
};
use roamer_protocol::{
    message::{App, AppId},
    pairing::Offer,
    video::Settings,
};

pub use roamer_core::agent::setup::{Choices, is_set_up, steps as setup_steps};
#[cfg(windows)]
pub use system::{has_remote_desktop, open_as_administrator};
pub use system::{set_up, undo_setup};

#[cfg_attr(windows, path = "agent/windows.rs")]
#[cfg_attr(not(windows), path = "agent/linux.rs")]
mod system;

/// The same files that the service and the commands of `roamer agent` use.
#[derive(Clone)]
pub struct Agent {
    store: Store,
    backend: Arc<dyn Backend>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Service {
    /// The agent may be missing, or its owner starts it in another way.
    NotInstalled,
    Stopped,
    Running,
    Unknown(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    pub app: App,
    pub published: bool,
    /// False for a published app that has been removed since.
    pub exists: bool,
}

#[derive(Clone, PartialEq)]
pub struct Overview {
    pub service: Service,
    pub apps: Vec<Installed>,
    pub clients: Vec<Client>,
    /// The chosen encoder for video. Without one, the first that works is used.
    pub encoder: Option<String>,
    pub encoder_settings: Settings,
    pub snapping: Snapping,
    /// Who runs the apps on Windows.
    pub account: Option<String>,
}

/// A code that this window has shown.
pub struct ShownCode {
    pub code: String,
    offer: Offer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pairing {
    Waiting,
    Paired,
    /// Expired, tried too often, or replaced by a newer code.
    Over,
}

impl Agent {
    /// On Windows only an administrator can open the agent's own directory.
    pub fn open(state: Option<PathBuf>) -> Result<Self> {
        #[cfg(windows)]
        let chosen = state.is_some();
        let state = state.or_else(|| Side::Agent.directory());
        let state = state.context("could not find your home directory")?;
        #[cfg(windows)]
        prepare(&state, chosen)?;
        let store = Store::open(&state)?;
        let backend = system::backend(&store);
        Ok(Self { store, backend })
    }

    pub async fn look(&self) -> Result<Overview> {
        let published = self.store.published()?;
        let mut apps: Vec<_> = self
            .backend
            .apps()
            .await?
            .into_iter()
            .map(|app| Installed {
                published: published.contains(&app.id),
                exists: true,
                app,
            })
            .collect();
        let gone = published
            .into_iter()
            .filter(|id| apps.iter().all(|installed| installed.app.id != *id));
        let gone: Vec<_> = gone
            .map(|id| Installed {
                app: App {
                    name: id.to_string(),
                    id,
                },
                published: true,
                exists: false,
            })
            .collect();
        apps.extend(gone);
        apps.sort_by_key(|installed| installed.app.name.to_lowercase());
        Ok(Overview {
            service: system::service().await,
            apps,
            clients: self.store.clients()?,
            encoder: self.store.encoder()?,
            encoder_settings: self.store.encoder_settings()?,
            snapping: self.store.snapping()?,
            account: system::account(&self.store)?,
        })
    }

    pub async fn set_published(&self, app: AppId, published: bool) -> Result<()> {
        if published {
            self.backend.publish(&app).await?;
            self.store.publish(app)?;
        } else {
            self.store.unpublish(&app)?;
            self.backend.unpublish(&app).await?;
        }
        Ok(())
    }

    /// Tries all of them, which takes a moment.
    pub async fn encoders(&self) -> Result<Vec<Encoder>> {
        Ok(self.backend.encoders().await?)
    }

    pub fn set_encoder(&self, encoder: Option<String>) -> Result<()> {
        Ok(self.store.set_encoder(encoder)?)
    }

    pub fn set_encoder_settings(&self, settings: Settings) -> Result<()> {
        Ok(self.store.set_encoder_settings(settings)?)
    }

    pub fn set_snapping(&self, snapping: Snapping) -> Result<()> {
        Ok(self.store.set_snapping(snapping)?)
    }

    pub fn unpair(&self, client: &Client) -> Result<()> {
        self.store.unpair(&client.fingerprint.to_string())?;
        Ok(())
    }

    pub fn offer_pairing(&self) -> Result<ShownCode> {
        let code = self.store.offer_pairing()?.show();
        let offer = self.store.offer()?.context("the code was used already")?;
        Ok(ShownCode { code, offer })
    }

    pub fn pairing(&self, shown: &ShownCode) -> Result<Pairing> {
        Ok(match self.store.offer()? {
            None => Pairing::Paired,
            Some(now) if now.is_same(&shown.offer) && now.is_usable(SystemTime::now()) => {
                Pairing::Waiting
            }
            Some(_) => Pairing::Over,
        })
    }
}

pub async fn start() -> Result<()> {
    system::start().await
}

/// Ends the apps that other computers run here.
pub async fn stop() -> Result<()> {
    system::stop().await
}

/// The address that others on the same network can reach.
pub fn local_address() -> Option<String> {
    // This sends nothing. It only asks which way the system would send.
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    let address = socket.local_addr().ok()?.ip();
    (!address.is_loopback()).then(|| address.to_string())
}

#[cfg(test)]
mod tests {
    use roamer_core::agent::fake::FakeBackend;
    use roamer_protocol::identity::Identity;

    use super::*;

    fn agent() -> (tempfile::TempDir, Agent) {
        let directory = tempfile::tempdir().unwrap();
        let agent = Agent {
            store: Store::open(&directory.path().join("agent")).unwrap(),
            backend: Arc::new(FakeBackend::new(&[("b", "beta"), ("a", "Alpha")])),
        };
        (directory, agent)
    }

    #[tokio::test]
    async fn a_removed_app_stays_in_the_list_until_it_is_unpublished() {
        let (_directory, agent) = agent();
        let id = |id: &str| AppId::try_from(id.to_owned()).unwrap();
        agent.set_published(id("a"), true).await.unwrap();
        agent.store.publish(id("gone")).unwrap();
        let list = async || {
            let apps = agent.look().await.unwrap().apps;
            let list = apps
                .into_iter()
                .map(|i| (i.app.name, i.published, i.exists));
            list.collect::<Vec<_>>()
        };
        let row = |name: &str, published, exists| (name.to_owned(), published, exists);
        let alpha = row("Alpha", true, true);
        let beta = row("beta", false, true);
        assert_eq!(
            list().await,
            [alpha.clone(), beta.clone(), row("gone", true, false)]
        );
        agent.set_published(id("gone"), false).await.unwrap();
        assert_eq!(list().await, [alpha, beta]);
    }

    #[test]
    fn a_code_is_waiting_until_it_is_used_or_replaced() {
        let (_directory, agent) = agent();
        let first = agent.offer_pairing().unwrap();
        assert_eq!(agent.pairing(&first).unwrap(), Pairing::Waiting);
        let second = agent.offer_pairing().unwrap();
        assert_eq!(agent.pairing(&first).unwrap(), Pairing::Over);
        let client = Client {
            fingerprint: Identity::generate().unwrap().fingerprint(),
            name: "laptop".to_owned(),
        };
        let used = agent.store.use_attempt().unwrap();
        agent.store.complete_pairing(&used, client).unwrap();
        assert_eq!(agent.pairing(&second).unwrap(), Pairing::Paired);
        let third = agent.offer_pairing().unwrap();
        while agent.store.use_attempt().is_ok() {}
        assert_eq!(agent.pairing(&third).unwrap(), Pairing::Over);
    }
}
