//! What the window needs of the client: the paired computers and connections.

use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

use anyhow::{Context, Result, bail};
use roamer_core::{
    client::{
        Client, ClientError,
        hosts::{Host, Hosts, with_port},
        logins::SavedLogin,
        viewer::{ViewError, show, viewers},
    },
    state::Side,
};
use roamer_protocol::{
    computer_name,
    identity::{Fingerprint, Identity},
    message::{App, Session},
    pairing::Code,
};
use tokio::sync::oneshot;

/// This computer as a client.
#[derive(Clone)]
pub struct Me {
    pub hosts: Hosts,
    identity: Arc<Identity>,
}

/// What a host offers now.
#[derive(Clone, Default, PartialEq)]
pub struct Offered {
    pub apps: Vec<App>,
    pub sessions: Vec<Session>,
}

impl Me {
    pub fn open(state: Option<PathBuf>) -> Result<Self> {
        let state = state.or_else(|| Side::Client.directory());
        let hosts = Hosts::open(&state.context("could not find your home directory")?)?;
        let identity = Arc::new(hosts.identity()?);
        Ok(Self { hosts, identity })
    }

    pub async fn connect(&self, host: &Host) -> Result<Client, ClientError> {
        Client::connect(&self.identity, &host.address, host.fingerprint).await
    }

    /// Returns the name that the host has here from now on.
    pub async fn pair(&self, address: &str, code: &str, name: &str) -> Result<String> {
        let (address, name) = (address.trim(), name.trim());
        if address.is_empty() {
            bail!("Type the address of the other computer");
        }
        let code = Code::parse(code)?;
        let taken = |hosts: &BTreeMap<String, Host>| hosts.contains_key(name);
        // Before the code is used up.
        if taken(&self.hosts.all()?) {
            bail!("Another computer is already called \"{name}\"");
        }
        let address = with_port(address);
        let me = computer_name().unwrap_or_default();
        let (fingerprint, paired) = Client::pair(&self.identity, &address, code, me).await?;
        let name = match name {
            "" => free_name(&self.hosts.all()?, paired.host_name, fingerprint),
            chosen => chosen.to_owned(),
        };
        let host = Host {
            address,
            fingerprint,
            backend: None,
        };
        self.hosts.save(&name, host)?;
        Ok(name)
    }

    /// The host still trusts this computer until its owner removes it there.
    pub async fn forget(&self, name: &str, host: &Host) -> Result<()> {
        self.hosts.forget(name)?;
        // Most hosts have no login, and not every system has a keychain.
        let _ = SavedLogin::of(host.fingerprint).delete().await;
        Ok(())
    }

    /// Shows a session until the user or the host ends the connection, or until
    /// the sender of `stop` is dropped. The app keeps running.
    pub async fn show(
        &self,
        host: &Host,
        session: &Session,
        shown: oneshot::Sender<()>,
        stop: oneshot::Receiver<()>,
    ) -> Result<(), ViewError> {
        let client = self.connect(host).await?;
        let viewers = viewers(host.fingerprint, host.backend);
        let on_shown = move || {
            let _ = shown.send(());
        };
        let result = tokio::select! {
            result = show(&client, session, &viewers, on_shown) => result,
            _ = stop => Ok(()),
        };
        client.disconnect().await;
        result
    }
}

pub async fn offered(client: &Client) -> Result<Offered, ClientError> {
    let (mut apps, sessions) = tokio::try_join!(client.apps(), client.sessions())?;
    apps.sort_by_key(|app| app.name.to_lowercase());
    Ok(Offered { apps, sessions })
}

/// Keeps the name of a host that is paired again, and never takes another's.
fn free_name(hosts: &BTreeMap<String, Host>, wanted: String, fingerprint: Fingerprint) -> String {
    let known = hosts.iter().find(|(_, h)| h.fingerprint == fingerprint);
    if let Some((name, _)) = known {
        return name.clone();
    }
    let numbered = (2..).map(|number| format!("{wanted} {number}"));
    std::iter::once(wanted.clone())
        .chain(numbered)
        .find(|name| !hosts.contains_key(name))
        .unwrap_or(wanted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_host_never_takes_the_name_of_another() {
        let host = |identity: &Identity| Host {
            address: "box:47600".to_owned(),
            fingerprint: identity.fingerprint(),
            backend: None,
        };
        let [first, second] = [(); 2].map(|()| Identity::generate().unwrap());
        let mut hosts = BTreeMap::new();
        let name = |hosts: &_, of: &Identity| free_name(hosts, "box".to_owned(), of.fingerprint());
        assert_eq!(name(&hosts, &first), "box");
        hosts.insert("box".to_owned(), host(&first));
        assert_eq!(name(&hosts, &second), "box 2");
        hosts.insert("box 2".to_owned(), host(&second));
        assert_eq!(name(&hosts, &second), "box 2");
        hosts.remove("box");
        hosts.insert("study".to_owned(), host(&first));
        assert_eq!(name(&hosts, &first), "study");
    }
}
