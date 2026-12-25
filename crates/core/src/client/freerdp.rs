//! Shows `rdp` sessions with FreeRDP, which has one program for X11 and another
//! one that can show single windows on Windows.

#[cfg(windows)]
mod install;

use std::{
    net::SocketAddr,
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use async_trait::async_trait;
use roamer_protocol::{
    identity::Fingerprint,
    message::{Connection, Session},
    rdp,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
};
use tracing::debug;

#[cfg(windows)]
pub use install::{InstallError, install};

use crate::client::{
    Client,
    logins::{Login, SavedLogin},
    viewer::{OnShown, ViewError, Viewer, through_local_port},
};

#[cfg(not(windows))]
const PROGRAM: &str = "xfreerdp3";
#[cfg(not(windows))]
const HINT: &str = ". On Debian it is in the package freerdp3-x11";

#[cfg(windows)]
const PROGRAM: &str = "sdl-freerdp.exe";
#[cfg(windows)]
const HINT: &str = "";

/// If it fails within this time without a picture, it could not show the app.
const STARTUP: Duration = Duration::from_secs(2);

/// Its exit statuses for a login that did not work, from `xfreerdp.h`:
/// authentication failure, logon failure and wrong password.
const LOGIN_REFUSED: [i32; 3] = [132, 134, 154];

#[derive(Debug)]
pub struct FreeRdp {
    login: SavedLogin,
}

/// Finds the program on the search path.
#[cfg(not(windows))]
fn program() -> Result<Command, ViewError> {
    Ok(Command::new(PROGRAM))
}

/// Finds the program where [`install`] puts it, and nowhere else.
#[cfg(windows)]
fn program() -> Result<Command, ViewError> {
    let place = install::place().filter(|place| install::is_complete(place));
    let place = place.ok_or(ViewError::NotInstalled)?;
    let mut command = Command::new(place.join(PROGRAM));
    command
        // FreeRDP then does the login itself, as it does on Linux. For that,
        // OpenSSL needs its module `legacy.dll`.
        .env("WINPR_NATIVE_SSPI", "0")
        .env("OPENSSL_MODULES", &place)
        // Another program may have set this for all. There is no such file here.
        .env("OPENSSL_CONF", place.join("openssl.cnf"));
    Ok(command)
}

impl FreeRdp {
    pub fn new(host: Fingerprint) -> Self {
        Self {
            login: SavedLogin::of(host),
        }
    }

    /// Returns all that is needed to show the session.
    async fn prepare(
        &self,
        connection: &Connection,
    ) -> Result<(Command, rdp::Details, Option<Login>), ViewError> {
        let details = serde_json::from_value(connection.details.clone());
        let details: rdp::Details =
            details.map_err(|error| ViewError::BadDetails(error.to_string()))?;
        let command = program()?;
        let login = match &details.account {
            None => None,
            Some(account) => {
                let needed = || ViewError::LoginNeeded {
                    account: account.clone(),
                };
                Some(self.login.load().await?.ok_or_else(needed)?)
            }
        };
        Ok((command, details, login))
    }

    /// Connects to `local` and shows the session until the user leaves it.
    async fn run(
        &self,
        connection: &Connection,
        local: SocketAddr,
        is_shown: &AtomicBool,
    ) -> Result<(), ViewError> {
        let (mut command, details, login) = self.prepare(connection).await?;
        command
            .arg("/args-from:stdin")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = command.spawn().map_err(|error| {
            ViewError::Viewer(format!("could not start {PROGRAM}: {error}{HINT}"))
        })?;
        let options = options(&details, login.as_ref(), local).join("\n") + "\n";
        if let Some(mut stdin) = child.stdin.take() {
            // If it is already gone, its exit status says more than this error.
            let _ = stdin.write_all(options.as_bytes()).await;
        }
        // It reports harmless things as errors, so they only go to the log.
        if let Some(stderr) = child.stderr.take() {
            let mut lines = BufReader::new(stderr).lines();
            tokio::spawn(async move {
                while let Ok(Some(line)) = lines.next_line().await {
                    debug!("{line}");
                }
            });
        }
        let started = Instant::now();
        let failed = |error| ViewError::Viewer(format!("lost track of {PROGRAM}: {error}"));
        let status = child.wait().await.map_err(failed)?;
        debug!(%status, "{PROGRAM} ended");
        if login.is_some()
            && status
                .code()
                .is_some_and(|code| LOGIN_REFUSED.contains(&code))
        {
            return Err(ViewError::LoginRefused);
        }
        // It also reports failure when a session that worked has ended, for example because
        // another program shows the app now.
        let has_worked = is_shown.load(Ordering::Relaxed) || started.elapsed() >= STARTUP;
        if !status.success() && !has_worked {
            let hint = "Set RUST_LOG=roamer_core=debug to see why";
            let text = format!("{PROGRAM} could not show the app ({status}). {hint}");
            return Err(ViewError::Viewer(text));
        }
        Ok(())
    }
}

#[async_trait]
impl Viewer for FreeRdp {
    fn backend(&self) -> &str {
        rdp::BACKEND
    }

    async fn ready(&self, connection: &Connection) -> Result<(), ViewError> {
        self.prepare(connection).await.map(drop)
    }

    async fn view(
        &self,
        client: &Client,
        session: &Session,
        connection: &Connection,
        shown: OnShown,
    ) -> Result<(), ViewError> {
        let is_shown = Arc::new(AtomicBool::new(false));
        let mark = is_shown.clone();
        let shown = Box::new(move || {
            mark.store(true, Ordering::Relaxed);
            shown();
        });
        let run = |local| self.run(connection, local, &is_shown);
        through_local_port(client, session, shown, run).await
    }
}

/// One option per line, as `/args-from` wants it. Other users can see the
/// arguments of a program, and this way there are none to see.
fn options(details: &rdp::Details, login: Option<&Login>, local: SocketAddr) -> Vec<String> {
    let pins = details.certificates.iter();
    let pins = pins.map(|pin| format!(",fingerprint:sha256:{pin}"));
    let (security, user, password) = match login {
        // Windows checks the login before it shows anything.
        Some(login) => ("nla", login.user.as_str(), login.password.as_str()),
        // The agent has already decided that this client may connect.
        None => ("tls", "session", ""),
    };
    let mut options = vec![
        format!("/v:{local}"),
        format!("/app:program:{}", details.program.as_str()),
        // Refuses every other certificate, and never asks.
        format!("/cert:deny{}", pins.collect::<String>()),
        format!("/sec:{security}"),
        format!("/u:{user}"),
        format!("/p:{password}"),
        "+clipboard".to_owned(),
        "/sound".to_owned(),
        // For games that take the pointer. Without both, it stops at the edge.
        "/mouse:relative:on,grab:on".to_owned(),
        // It would open a UDP connection beside the encrypted one.
        "-multitransport".to_owned(),
        "/log-level:ERROR".to_owned(),
    ];
    if cfg!(windows) {
        // It would show an error there and wait for a click.
        options.push("-sdl-connection-dialog".to_owned());
    }
    options
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_the_certificate_and_keeps_to_the_local_port() {
        let (one, two) = ("ab".repeat(32), "cd".repeat(32));
        let json = serde_json::json!({ "certificates": [one, two], "program": "session" });
        let details: rdp::Details = serde_json::from_value(json).unwrap();
        let options = options(&details, None, "127.0.0.1:5000".parse().unwrap());
        assert!(options.contains(&"/v:127.0.0.1:5000".to_owned()));
        let pin = format!("/cert:deny,fingerprint:sha256:{one},fingerprint:sha256:{two}");
        assert!(options.contains(&pin));
        assert!(options.contains(&"/sec:tls".to_owned()));
        assert!(options.contains(&"-multitransport".to_owned()));
        assert!(options.iter().all(|option| !option.contains('\n')));
    }

    #[test]
    fn a_login_is_passed_on_as_it_is() {
        let json = serde_json::json!({
            "certificates": ["ab".repeat(32)], "program": "||roamer-x", "account": "PC\\me",
        });
        let details: rdp::Details = serde_json::from_value(json).unwrap();
        let login = Login {
            user: "PC\\me".to_owned(),
            password: " a,b:\"c' %1 ".to_owned(),
        };
        let options = options(&details, Some(&login), "127.0.0.1:5000".parse().unwrap());
        for expected in [
            "/sec:nla",
            "/u:PC\\me",
            "/p: a,b:\"c' %1 ",
            "/app:program:||roamer-x",
        ] {
            assert!(
                options.iter().any(|option| option == expected),
                "{expected}"
            );
        }
    }
}
