//! Uses Windows' own Remote Desktop with RemoteApp, and if the owner allows it, also
//! Roamer's own way to show apps.
//!
//! Windows Pro has one session for all apps of an account, and it starts them
//! itself when the client connects over RDP. So there is at most one Roamer session, and
//! closing it signs the account out. Without RDP, closing it ends only the apps that
//! Roamer has started.

use std::{
    collections::BTreeMap,
    io,
    net::Ipv4Addr,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use async_trait::async_trait;
use roamer_protocol::{
    identity::Fingerprint,
    message::{App, AppId, Session, SessionId},
    rdp, stream,
};
use rustls::pki_types::CertificateDer;
use tokio::net::TcpStream;
use tracing::warn;

use crate::agent::{
    backend::{Backend, BackendError, Stream},
    store::Store,
};

pub mod account;
pub mod directory;
pub mod process;
mod registry;
pub mod service;
pub mod setup;
mod start_menu;
pub mod streaming;
pub mod system;

use account::Account;
pub use registry::has_remote_desktop;
use start_menu::Launcher;
use streaming::Streamed;
use system::SignedIn;

/// How long a client may take to connect after a launch. It may have to ask for
/// the password first.
const CONNECT_TIME: Duration = Duration::from_secs(10 * 60);

/// What this agent has started. It does not survive a restart of the agent.
#[derive(Clone)]
struct Started {
    id: SessionId,
    apps: Vec<App>,
    at: Instant,
    /// The account was signed in before. Its session holds more than our apps.
    joined: bool,
    /// The account has been signed in since the launch.
    connected: bool,
    /// The apps that nothing has started yet. With RDP, Windows does that.
    to_start: Vec<AppId>,
    over_rdp: bool,
    streamed: Option<Arc<Streamed>>,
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
            let text = "the host has no account for its apps yet. Run there: roamer agent account";
            BackendError::Failed(text.to_owned())
        })
    }

    /// The running session, after a look at who is signed in now.
    fn current(&self, mine: Option<&SignedIn>) -> MutexGuard<'_, Option<Started>> {
        let mut started = self.lock();
        *started = started.take().and_then(|s| s.after(mine.is_some()));
        started
    }

    fn describe(&self, started: &Started, account: &Account) -> Result<Session, BackendError> {
        let last = started.apps.last().ok_or(BackendError::UnknownSession)?;
        let names: Vec<_> = started.apps.iter().map(|app| app.name.as_str()).collect();
        let mut connections = Vec::new();
        let is_allowed = self.allows_streaming()?;
        let can_stream = is_allowed && roamer_windows_host::can_encode();
        if registry::remote_desktop_is_on() {
            match over_rdp(last, account) {
                Ok(details) => connections.push(details.into_connection()),
                Err(error) if can_stream => warn!(%error, "apps cannot be shown over RDP"),
                Err(error) => return Err(error),
            }
        }
        if can_stream {
            let details = stream::Details {
                version: stream::VERSION,
                on_request: !connections.is_empty(),
            };
            connections.push(details.into_connection());
        }
        if connections.is_empty() {
            let text = if is_allowed {
                "Remote Desktop is off on the host, and its Windows cannot encode video. Turn \
                 Remote Desktop on in Settings there, or install the Media Feature Pack"
            } else {
                "Remote Desktop is off on the host. Turn it on in Settings there"
            };
            return Err(BackendError::Failed(text.to_owned()));
        }
        Ok(Session {
            id: started.id.clone(),
            app: App {
                id: last.id.clone(),
                name: names.join(", "),
            },
            connection: connections.remove(0),
            also: connections,
        })
    }

    fn allows_streaming(&self) -> Result<bool, BackendError> {
        self.store.streaming().map_err(|error| {
            warn!(%error, "could not read whether apps can be used without a password");
            BackendError::Failed("the agent could not read its files".to_owned())
        })
    }
}

fn over_rdp(app: &App, account: &Account) -> Result<rdp::Details, BackendError> {
    let program = format!("||{}", registry::alias(&app.id));
    Ok(rdp::Details {
        certificates: certificates()?,
        program: program.try_into().map_err(|_| BackendError::UnknownApp)?,
        account: Some(account.to_string()),
    })
}

impl Started {
    /// Returns `None` once the session has ended.
    fn after(mut self, signed_in: bool) -> Option<Self> {
        if let Some(streamed) = &self.streamed
            && self.to_start.is_empty()
            && !self.over_rdp
        {
            // The account was there before, and stays when the apps have ended.
            return (signed_in && streamed.runs()).then_some(self);
        }
        self.connected |= signed_in && (self.over_rdp || !self.joined);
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
    let found = system::certificates(store, chosen.as_deref()).map_err(&could_not)?;
    let fingerprints: Vec<_> = found
        .into_iter()
        .map(|certificate| Fingerprint::of(&CertificateDer::from(certificate)))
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
        let mut started = match current.clone() {
            Some(started) => started,
            None => Started {
                id: SessionId::try_from(format!("{:08x}", rand::random::<u32>()))
                    .expect("hexadecimal digits are valid"),
                apps: Vec::new(),
                at: Instant::now(),
                joined: mine.is_some(),
                connected: false,
                to_start: Vec::new(),
                over_rdp: false,
                streamed: None,
            },
        };
        started.apps.retain(|other| other.id != app.id);
        started.to_start.retain(|other| *other != app.id);
        started.to_start.push(app.id.clone());
        started.apps.push(app);
        let session = self.describe(&started, &account)?;
        *current = Some(started);
        Ok(session)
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
        if let Some(started) = self.lock().as_mut() {
            started.over_rdp = true;
            started.to_start.clear();
        }
        // Windows itself disconnects whoever was connected before.
        let address = (Ipv4Addr::LOCALHOST, registry::remote_desktop_port());
        let stream = TcpStream::connect(address).await;
        Ok(Box::new(
            stream.map_err(failed("connect to Remote Desktop"))?,
        ))
    }

    async fn stream(&self, session: &SessionId) -> Result<Box<dyn Stream>, BackendError> {
        if !self.allows_streaming()? {
            let text = "the owner of the host allows apps only with the Windows password";
            return Err(BackendError::Failed(text.to_owned()));
        }
        let (_, mine) = self.find(session)?;
        let Some(mine) = mine.filter(|mine| mine.active) else {
            let text = format!(
                "{} has to be signed in at the host for this, and to have the screen there",
                self.account()?
            );
            return Err(BackendError::Failed(text));
        };
        let (streamed, to_start) = {
            let mut started = self.lock();
            let started = started.as_mut().ok_or(BackendError::UnknownSession)?;
            let streamed = match &started.streamed {
                Some(streamed) => streamed.clone(),
                None => Arc::new(Streamed::new(self.store.clone(), mine.session)?),
            };
            started.streamed = Some(streamed.clone());
            (streamed, std::mem::take(&mut started.to_start))
        };
        for launcher in streaming::launchers(&to_start, registry::published()) {
            streamed.start(&launcher)?;
        }
        Ok(Box::new(streamed.show().await?))
    }

    async fn close(&self, session: &SessionId) -> Result<(), BackendError> {
        let (started, mine) = self.find(session)?;
        let streamed = started.streamed.as_ref();
        let left = streamed.map_or(Ok(Vec::new()), |it| it.end());
        let left = left.map_err(failed("end the apps"))?;
        if !left.is_empty() {
            *self.lock() = None;
            let text = format!(
                "{} was open on the host before, or runs there outside of Roamer. So it \
                 was not ended, and Roamer only forgets the session",
                left.join(", ")
            );
            return Err(BackendError::Failed(text));
        }
        // Before a client connects over RDP, nothing of ours runs in the session, and who is
        // signed in did that without us.
        if let Some(mine) = mine.filter(|_| started.over_rdp) {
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
        *self.lock() = None;
        Ok(())
    }

    async fn stop(&self) {
        // The apps stay, because the user can see them on the host.
        if let Some(streamed) = self.lock().as_ref().and_then(|it| it.streamed.as_ref()) {
            streamed.disconnect();
        }
    }
}

impl WindowsBackend {
    fn lock(&self) -> MutexGuard<'_, Option<Started>> {
        self.started.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn find(&self, session: &SessionId) -> Result<(Started, Option<SignedIn>), BackendError> {
        let (mine, _) = look_around(&self.account()?)?;
        let started = self.current(mine.as_ref()).clone();
        let started = started.filter(|started| started.id == *session);
        Ok((started.ok_or(BackendError::UnknownSession)?, mine))
    }
}

/// Says in the log what is unusual about this host.
pub fn check_settings(store: &Store) {
    if !registry::remote_desktop_is_on() && !store.streaming().unwrap_or_default() {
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
            to_start: Vec::new(),
            over_rdp: true,
            streamed: None,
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
