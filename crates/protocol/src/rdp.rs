//! The connection details of the `rdp` backend, which Linux and Windows hosts share.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{identity::Fingerprint, message::Connection};

/// The name in [`Connection::backend`].
pub const BACKEND: &str = "rdp";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Details {
    /// The only certificates the RDP server may show. Windows has two for a
    /// moment when it renews its own.
    pub certificates: Vec<Fingerprint>,
    pub program: Program,
    /// The account to sign in with, if the RDP server wants a login. The
    /// password never goes through the agent's own messages.
    pub account: Option<String>,
}

impl Details {
    pub fn into_connection(self) -> Connection {
        Connection {
            backend: BACKEND.to_owned(),
            details: serde_json::to_value(self).unwrap_or(Value::Null),
        }
    }
}

/// The RemoteApp to ask for.
///
/// It ends up in the RDP client's options. The narrow alphabet stops a host
/// from adding options of its own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Program(String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a RemoteApp name has 1 to 100 letters, digits, dots, dashes and underscores")]
pub struct InvalidProgram;

impl Program {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Program {
    type Error = InvalidProgram;

    fn try_from(program: String) -> Result<Self, InvalidProgram> {
        // Windows marks the name of a published app with two bars.
        let name = program.strip_prefix("||").unwrap_or(&program);
        let fine = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_');
        if name.is_empty() || name.len() > 100 || !name.chars().all(fine) {
            return Err(InvalidProgram);
        }
        Ok(Self(program))
    }
}

impl From<Program> for String {
    fn from(program: Program) -> Self {
        program.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_cannot_add_options() {
        for bad in ["", "||", "a,cmd:b", "a\n/drive:x,/", "a b", "/x", "|a"] {
            assert_eq!(
                Program::try_from(bad.to_owned()),
                Err(InvalidProgram),
                "{bad:?}"
            );
        }
        for good in ["session", "||notepad", "||Word_2.0-x"] {
            assert!(Program::try_from(good.to_owned()).is_ok(), "{good:?}");
        }
    }
}
