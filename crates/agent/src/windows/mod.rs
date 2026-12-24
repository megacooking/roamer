//! Uses Windows' own Remote Desktop with RemoteApp.
//!
//! Windows Pro has one session for all apps of an account, and it starts them
//! itself when the client connects. So there is at most one Roamer session, and
//! closing it signs the account out.

use std::{
    collections::BTreeMap,
    io,
    net::Ipv4Addr,
    sync::{Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use async_trait::async_trait;
use roamer_protocol::{
    identity::Fingerprint,
    message::{App, AppId, Session, SessionId},
    rdp,
};
use rustls::pki_types::CertificateDer;
use schannel::{cert_context::HashAlgorithm, cert_store::CertStore};
use tokio::net::TcpStream;
use tracing::warn;

use crate::{
    backend::{Backend, BackendError, Stream},
    store::Store,
};

pub mod account;
mod registry;
pub mod service;
mod start_menu;
pub mod system;

use account::Account;
use start_menu::Launcher;
use system::SignedIn;

/// How long a client may take to connect after a launch. It may have to ask for
/// the password first.
const CONNECT_TIME: Duration = Duration::from_secs(10 * 60);

/// What this agent has started. It does not survive a restart of the agent.
#[derive(Debug, Clone)]
struct Started {
    id: SessionId,
    apps: Vec<App>,
    at: Instant,
    /// The account was signed in before. Its session holds more than our apps.
    joined: bool,
    /// The account has been signed in since the launch.
    connected: bool,
}

pub struct WindowsBackend {
    store: Store,
    started: Mutex<Option<Started>>,
}

impl WindowsBackend {
    pub fn new(store: Store) -> Self {
        Self {
            store,
            started: Mutex::default(),
        }
    }

    fn account(&self) -> Result<Account, BackendError> {
        let account = self.store.account().map_err(|error| {
            warn!(%error, "could not read the account");
            BackendError::Failed("the agent could not read its files".to_owned())
        })?;
        account.ok_or_else(|| {
            let text = "the host has no account for its apps yet. Run there: roamer-agent account";
            BackendError::Failed(text.to_owned())
        })
    }

    /// The running session, after a look at who is signed in now.
    fn current(&self, mine: Option<&SignedIn>) -> MutexGuard<'_, Option<Started>> {
        let mut started = self.started.lock().unwrap_or_else(PoisonError::into_inner);
        *started = started.take().and_then(|s| s.after(mine.is_some()));
        started
    }

    fn describe(&self, started: &Started, account: &Account) -> Result<Session, BackendError> {
        let last = started.apps.last().ok_or(BackendError::UnknownSession)?;
        let names: Vec<_> = started.apps.iter().map(|app| app.name.as_str()).collect();
        let program = format!("||{}", registry::alias(&last.id));
        let details = rdp::Details {
            certificates: certificates()?,
            program: program.try_into().map_err(|_| BackendError::UnknownApp)?,
            account: Some(account.to_string()),
        };
        Ok(Session {
            id: started.id.clone(),
            app: App {
                id: last.id.clone(),
                name: names.join(", "),
            },
            connection: details.into_connection(),
            also: Vec::new(),
        })
    }
}

impl Started {
    /// Returns `None` once the session has ended.
    fn after(mut self, signed_in: bool) -> Option<Self> {
        self.connected |= signed_in;
        let waiting = !self.connected && self.at.elapsed() < CONNECT_TIME;
        (signed_in || waiting).then_some(self)
    }
}

/// Splits the people who are signed in into the account for the apps and others.
fn look_around(account: &Account) -> Result<(Option<SignedIn>, Vec<SignedIn>), BackendError> {
    let everyone = system::signed_in().map_err(failed("see who is signed in"))?;
    let is_mine = |person: &SignedIn| person.account.is_same(account);
    let (mut mine, others): (Vec<_>, _) = everyone.into_iter().partition(is_mine);
    Ok((mine.pop(), others))
}

fn failed(what: &'static str) -> impl Fn(io::Error) -> BackendError {
    move |error| BackendError::Failed(format!("could not {what}: {error}"))
}

/// The certificates that Remote Desktop may show.
fn certificates() -> Result<Vec<Fingerprint>, BackendError> {
    let could_not = failed("read the Remote Desktop certificate");
    let chosen = registry::chosen_certificate();
    // Windows keeps the ones that it has made for itself in a store of their own.
    let store = if chosen.is_some() {
        "My"
    } else {
        "Remote Desktop"
    };
    let store = CertStore::open_local_machine(store).map_err(&could_not)?;
    let is_chosen = |certificate: &schannel::cert_context::CertContext| {
        let hash = certificate.fingerprint(HashAlgorithm::sha1()).ok();
        chosen.is_none() || chosen == hash
    };
    let fingerprints: Vec<_> = store
        .certs()
        .filter(is_chosen)
        .map(|certificate| Fingerprint::of(&CertificateDer::from(certificate.to_der())))
        .collect();
    if fingerprints.is_empty() {
        return Err(could_not(io::Error::other("there is none")));
    }
    Ok(fingerprints)
}

fn in_start_menu() -> Result<BTreeMap<AppId, Launcher>, BackendError> {
    start_menu::find(&start_menu::directories()).map_err(failed("read the Start menu"))
}

fn installed() -> Result<Vec<Launcher>, BackendError> {
    let mut found = in_start_menu()?;
    // The service runs as the system, which cannot see a user's own Start menu.
    for launcher in registry::published() {
        found.insert(launcher.app.id.clone(), launcher);
    }
    Ok(found.into_values().collect())
}

/// Runs something that blocks, or that has to stay on one thread.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, BackendError> + Send + 'static,
) -> Result<T, BackendError> {
    let done = tokio::task::spawn_blocking(work).await;
    done.unwrap_or_else(|error| Err(BackendError::Failed(error.to_string())))
}

#[async_trait]
impl Backend for WindowsBackend {
    async fn apps(&self) -> Result<Vec<App>, BackendError> {
        let installed = blocking(installed).await?;
        Ok(installed.into_iter().map(|launcher| launcher.app).collect())
    }

    async fn publish(&self, app: &AppId) -> Result<(), BackendError> {
        // The Start menu first, because an update may have moved the program.
        let mut found = blocking(in_start_menu).await?;
        let mut published = registry::published().into_iter();
        let old = || published.find(|old| old.app.id == *app);
        let launcher = found.remove(app).or_else(old);
        let launcher = launcher.ok_or(BackendError::UnknownApp)?;
        registry::publish(&launcher)
            .map_err(|error| failed("publish the app in the registry")(error.into()))
    }

    async fn unpublish(&self, app: &AppId) -> Result<(), BackendError> {
        registry::unpublish(app)
            .map_err(|error| failed("remove the app from the registry")(error.into()))
    }

    async fn launch(&self, app: &AppId, take_over: bool) -> Result<Session, BackendError> {
        let account = self.account()?;
        if !registry::remote_desktop_is_on() {
            let text = "Remote Desktop is off on the host. Turn it on in Settings there";
            return Err(BackendError::Failed(text.to_owned()));
        }
        let mut published = registry::published().into_iter();
        let launcher = published.find(|launcher| launcher.app.id == *app);
        let app = launcher.ok_or(BackendError::UnknownApp)?.app;
        let (mine, others) = look_around(&account)?;
        if !others.is_empty() && !take_over {
            let names: Vec<_> = others.iter().map(|o| o.account.to_string()).collect();
            let user = names.join(", ");
            return Err(BackendError::HostInUse { user });
        }
        let mut current = self.current(mine.as_ref());
        let mut started = match current.take() {
            Some(started) => started,
            None => Started {
                id: SessionId::try_from(format!("{:08x}", rand::random::<u32>()))
                    .expect("hexadecimal digits are valid"),
                apps: Vec::new(),
                at: Instant::now(),
                joined: mine.is_some(),
                connected: false,
            },
        };
        started.apps.retain(|other| other.id != app.id);
        started.apps.push(app);
        let session = self.describe(&started, &account);
        *current = Some(started);
        session
    }

    async fn sessions(&self) -> Result<Vec<Session>, BackendError> {
        // Without an account nothing can have been started.
        let Ok(account) = self.account() else {
            return Ok(Vec::new());
        };
        let (mine, _) = look_around(&account)?;
        let current = self.current(mine.as_ref()).clone();
        let session = current.map(|started| self.describe(&started, &account));
        session.into_iter().collect()
    }

    async fn attach(&self, session: &SessionId) -> Result<Box<dyn Stream>, BackendError> {
        self.find(session)?;
        // Windows itself disconnects whoever was connected before.
        let address = (Ipv4Addr::LOCALHOST, registry::remote_desktop_port());
        let stream = TcpStream::connect(address).await;
        Ok(Box::new(
            stream.map_err(failed("connect to Remote Desktop"))?,
        ))
    }

    async fn close(&self, session: &SessionId) -> Result<(), BackendError> {
        let (started, mine) = self.find(session)?;
        if let Some(mine) = mine {
            if started.joined {
                let text = format!(
                    "{} was signed in before Roamer connected, so other work may be open. \
                     Close the app itself, or sign out on the host",
                    mine.account
                );
                return Err(BackendError::Failed(text));
            }
            let sign_out = move || system::sign_out(mine.session);
            blocking(move || sign_out().map_err(failed("sign the account out"))).await?;
        }
        *self.started.lock().unwrap_or_else(PoisonError::into_inner) = None;
        Ok(())
    }
}

impl WindowsBackend {
    fn find(&self, session: &SessionId) -> Result<(Started, Option<SignedIn>), BackendError> {
        let (mine, _) = look_around(&self.account()?)?;
        let started = self.current(mine.as_ref()).clone();
        let started = started.filter(|started| started.id == *session);
        Ok((started.ok_or(BackendError::UnknownSession)?, mine))
    }
}

/// Says in the log what is unusual about this host.
pub fn check_settings() {
    if !registry::remote_desktop_is_on() {
        warn!("Remote Desktop is off. Apps cannot start until it is on");
    }
    if registry::allows_unlisted_programs() {
        warn!("a policy lets Remote Desktop start every program. Roamer does not need it");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn started(age: Duration, connected: bool) -> Started {
        Started {
            id: "1".parse().unwrap(),
            apps: Vec::new(),
            at: Instant::now().checked_sub(age).unwrap(),
            joined: false,
            connected,
        }
    }

    #[test]
    fn a_session_lasts_until_the_account_signs_out() {
        let short = Duration::from_secs(1);
        // Launched, and the client is still asking for the password.
        assert!(started(short, false).after(false).is_some());
        // Nobody ever connected.
        assert!(started(CONNECT_TIME, false).after(false).is_none());
        // Connected, and signed out later.
        let connected = started(short, false).after(true).unwrap();
        assert!(connected.connected);
        assert!(connected.after(false).is_none());
        // A long session.
        assert!(started(CONNECT_TIME, true).after(true).is_some());
    }

    /// Only a real Windows can fail this. In Wine the answer comes from a file.
    #[test]
    fn windows_says_who_is_signed_in() {
        system::signed_in().unwrap();
    }
}
