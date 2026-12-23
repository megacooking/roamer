//! Logins for hosts whose apps need one, in the system's keychain.
//!
//! On Linux that is the Secret Service, for example KWallet or GNOME Keyring. On
//! Windows it is the Credential Manager.
//! Nothing here writes a password anywhere else.

use std::fmt;

use keyring::{Entry, Error};
use roamer_protocol::identity::Fingerprint;
use serde::{Deserialize, Serialize};

const SERVICE: &str = "Roamer";

/// The account to use on the host.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Login {
    pub user: String,
    pub password: String,
}

// Without the password, so that it cannot get into a log.
impl fmt::Debug for Login {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Login")
            .field("user", &self.user)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LoginError {
    #[error("could not use the system's keychain: {0}")]
    Keychain(Error),
    #[error("a user name and a password must not be empty or have line breaks")]
    Invalid,
}

/// The saved login of one host. The key is the host's certificate, so another
/// host that takes over a name does not get the password.
#[derive(Debug, Clone, Copy)]
pub struct SavedLogin(Fingerprint);

impl SavedLogin {
    pub fn of(host: Fingerprint) -> Self {
        Self(host)
    }

    pub async fn load(self) -> Result<Option<Login>, LoginError> {
        let secret = self.with_entry(|entry| entry.get_password()).await;
        match secret {
            // One that cannot be read counts as missing. The user is asked again.
            Ok(json) => Ok(serde_json::from_str(&json).ok()),
            Err(Error::NoEntry) => Ok(None),
            Err(error) => Err(LoginError::Keychain(error)),
        }
    }

    pub async fn save(self, login: &Login) -> Result<(), LoginError> {
        // FreeRDP reads one option per line.
        let broken = |text: &str| text.is_empty() || text.contains(['\n', '\r', '\0']);
        if broken(&login.user) || broken(&login.password) {
            return Err(LoginError::Invalid);
        }
        let json = serde_json::to_string(login).map_err(|_| LoginError::Invalid)?;
        let saved = self.with_entry(move |entry| entry.set_password(&json));
        saved.await.map_err(LoginError::Keychain)
    }

    /// Does nothing if there is no login.
    pub async fn delete(self) -> Result<(), LoginError> {
        match self.with_entry(|entry| entry.delete_credential()).await {
            Ok(()) | Err(Error::NoEntry) => Ok(()),
            Err(error) => Err(LoginError::Keychain(error)),
        }
    }

    /// The keychain can wait for the user to unlock it, so this has its own thread.
    async fn with_entry<T: Send + 'static>(
        self,
        action: impl FnOnce(Entry) -> keyring::Result<T> + Send + 'static,
    ) -> keyring::Result<T> {
        let work = move || action(Entry::new(SERVICE, &self.0.to_string())?);
        let done = tokio::task::spawn_blocking(work).await;
        done.unwrap_or_else(|panic| Err(Error::PlatformFailure(Box::new(panic))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_password_is_not_in_debug_output() {
        let login = Login {
            user: "me".to_owned(),
            password: "hunter2".to_owned(),
        };
        let shown = format!("{login:?}");
        assert!(
            shown.contains("me") && !shown.contains("hunter2"),
            "{shown}"
        );
    }

    #[tokio::test]
    async fn line_breaks_never_reach_the_keychain() {
        let host = Fingerprint::of(&vec![1, 2, 3].into());
        for password in ["", "a\n/drive:x,/", "a\rb"] {
            let login = Login {
                user: "me".to_owned(),
                password: password.to_owned(),
            };
            let saved = SavedLogin::of(host).save(&login).await;
            assert!(matches!(saved, Err(LoginError::Invalid)), "{password:?}");
        }
    }
}
