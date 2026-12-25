//! What the window needs of the client: the paired computers and connections.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::Arc,
};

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
    message::{App, AppId, Session},
    pairing::Code,
};
use tokio::sync::oneshot;

/// Where the desktop has its apps.
pub const MENU: &str = if cfg!(windows) {
    "your Start menu"
} else {
    "your menu"
};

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
    /// Those of the apps that are in the menu here.
    pub in_menu: BTreeSet<AppId>,
}

impl Offered {
    /// A Windows host has one session for all apps, with all their names. Nobody knows
    /// whether this one still runs in there, so it has to be launched again.
    pub fn running(&self, app: &App) -> Option<&Session> {
        self.sessions.iter().find(|session| session.app == *app)
    }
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

    pub async fn offered(&self, host: &str, client: &Client) -> Result<Offered, ClientError> {
        let (mut apps, sessions) = tokio::try_join!(client.apps(), client.sessions())?;
        apps.sort_by_key(|app| app.name.to_lowercase());
        let shortcuts = self.hosts.shortcuts().ok().flatten();
        // One that cannot be read counts as missing.
        let added = shortcuts.and_then(|shortcuts| shortcuts.all().ok());
        let added = added.unwrap_or_default();
        let is_in_menu = |app: &&App| added.iter().any(|it| it.starts(host, app.id.as_str()));
        let in_menu = apps.iter().filter(is_in_menu).map(|app| app.id.clone());
        Ok(Offered {
            in_menu: in_menu.collect(),
            apps,
            sessions,
        })
    }

    /// Adds an app to the menu of the desktop, or removes it.
    pub fn change_menu(&self, host: &str, app: &AppId, name: Option<&str>) -> Result<()> {
        let shortcuts = self.hosts.shortcuts()?;
        let shortcuts = shortcuts.context("the menu knows only the usual directory")?;
        match name {
            Some(name) => shortcuts.add(host, app.as_str(), name)?,
            None => shortcuts.remove(host, app.as_str())?,
        }
        Ok(())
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
    use roamer_protocol::message::Connection;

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

    #[test]
    fn only_an_app_that_surely_runs_comes_back() {
        let app = |id: &str, name: &str| App {
            id: id.parse().unwrap(),
            name: name.to_owned(),
        };
        let session = |id: &str, app: App| Session {
            id: id.parse().unwrap(),
            app,
            connection: Connection {
                backend: "stream".to_owned(),
                details: Default::default(),
            },
            also: Vec::new(),
        };
        let found = |sessions: &[Session], app| {
            let offered = Offered {
                sessions: sessions.to_vec(),
                ..Default::default()
            };
            offered.running(&app).map(|it| it.id.to_string())
        };
        let linux = [
            session("1", app("editor", "Editor")),
            session("2", app("paint", "Paint")),
        ];
        assert_eq!(found(&linux, app("paint", "Paint")).as_deref(), Some("2"));
        assert_eq!(found(&linux, app("game", "Game")), None);
        // Both were started, and Paint was the last.
        let windows = [session("1", app("paint", "Editor, Paint"))];
        assert_eq!(found(&windows, app("paint", "Paint")), None);
        assert_eq!(found(&windows, app("editor", "Editor")), None);
    }
}
