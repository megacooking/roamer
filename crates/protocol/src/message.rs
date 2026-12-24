//! The messages. Each stream starts with one [`Open`] from the client.

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The first message on every stream.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Open {
    Request(Request),
    /// Turns the stream into a byte pipe to a session's backend.
    ///
    /// It names a session and never an address, so a client cannot make the
    /// agent connect anywhere else.
    Tunnel {
        session: SessionId,
    },
    /// Turns the connection into one for the messages of a session, on
    /// [`lanes`](crate::lanes). Only for sessions that offer
    /// [`stream`](crate::stream), and once for each connection.
    Stream {
        session: SessionId,
    },
}

/// The five requests.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    /// Answered with a [`PairChallenge`]. The client then sends a
    /// [`PairFinish`] and gets a [`Paired`].
    Pair {
        client_name: String,
        #[serde(with = "hex")]
        credential_request: Vec<u8>,
    },
    /// Answered with a `Vec<App>`.
    ListApps,
    /// Answered with a [`Session`].
    Launch {
        app: AppId,
        /// The user agreed to sign out or disconnect whoever uses the host.
        take_over: bool,
    },
    /// Answered with a `Vec<Session>`.
    ListSessions,
    /// Answered with `()`. Ends the app. Disconnecting is not a request: the
    /// client only closes its tunnel, and the app keeps running.
    Close {
        session: SessionId,
        /// The user agreed that unsaved work can be lost.
        discard_unsaved: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairChallenge {
    #[serde(with = "hex")]
    pub credential_response: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairFinish {
    #[serde(with = "hex")]
    pub credential_finalization: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Paired {
    pub host_name: String,
}

/// An app that the host's owner has published.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct App {
    pub id: AppId,
    pub name: String,
}

/// A running app.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Session {
    pub id: SessionId,
    pub app: App,
    pub connection: Connection,
    /// Other ways to show it, for clients that know them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also: Vec<Connection>,
}

/// How to show a session.
///
/// Only the backend and the matching viewer in the client understand
/// `details`, so a new backend does not change the protocol.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Connection {
    pub backend: String,
    pub details: Value,
}

/// Why the agent refused.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    #[error("this client is not paired with the host")]
    NotPaired,
    /// Says nothing about which check failed.
    #[error("pairing failed: the code is wrong, expired or already used")]
    PairingRejected,
    #[error("the host does not publish an app called \"{app}\"")]
    UnknownApp { app: AppId },
    #[error("the host has no session \"{session}\"")]
    UnknownSession { session: SessionId },
    #[error("closing the session can lose unsaved work, and that was not confirmed")]
    CloseNotConfirmed,
    #[error("{user} is signed in on the host, and taking over was not confirmed")]
    HostInUse { user: String },
    #[error("the host did not understand the request: {detail}")]
    BadRequest { detail: String },
    #[error("the host could not do this: {detail}")]
    Failed { detail: String },
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("an ID needs 1 to 255 bytes, without slashes, backslashes or control characters")]
pub struct InvalidId;

fn check_id(id: &str) -> Result<(), InvalidId> {
    let bad = |c: char| c == '/' || c == '\\' || c.is_control();
    if id.is_empty() || id.len() > 255 || id.contains(bad) {
        return Err(InvalidId);
    }
    Ok(())
}

macro_rules! id_type {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl $name {
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl TryFrom<String> for $name {
            type Error = InvalidId;
            fn try_from(id: String) -> Result<Self, InvalidId> {
                check_id(&id)?;
                Ok(Self(id))
            }
        }

        impl std::str::FromStr for $name {
            type Err = InvalidId;
            fn from_str(id: &str) -> Result<Self, InvalidId> {
                id.to_owned().try_into()
            }
        }

        impl From<$name> for String {
            fn from(id: $name) -> String {
                id.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.pad(&self.0)
            }
        }
    };
}

id_type! {
    /// Names an app in the host's published list. It is only ever looked up,
    /// never used as a path or a command.
    AppId
}
id_type! {
    /// Names a running session. The agent makes it up.
    SessionId
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_cannot_look_like_paths() {
        for bad in ["", "../x", "a/b", "a\\b", "a\nb", &"x".repeat(256)] {
            assert_eq!(bad.parse::<AppId>(), Err(InvalidId), "{bad:?}");
        }
        assert!("org.gnome.TextEditor".parse::<AppId>().is_ok());
    }

    #[test]
    fn a_request_cannot_smuggle_extra_fields() {
        let good = r#"{"request":{"launch":{"app":"x","take_over":false}}}"#;
        assert!(serde_json::from_str::<Open>(good).is_ok());
        for bad in [
            r#"{"request":{"launch":{"app":"x","take_over":false,"command":"sh"}}}"#,
            r#"{"request":{"launch":{"app":"x","take_over":false,"args":["-c"]}}}"#,
            r#"{"request":{"launch":{"app":"/bin/sh","take_over":false}}}"#,
            r#"{"tunnel":{"session":"x","address":"10.0.0.1:22"}}"#,
        ] {
            assert!(serde_json::from_str::<Open>(bad).is_err(), "{bad}");
        }
    }
}
