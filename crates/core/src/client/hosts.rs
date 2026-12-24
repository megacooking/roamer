//! The hosts this client is paired with.

use std::{
    collections::BTreeMap,
    net::Ipv6Addr,
    path::{Path, PathBuf},
};

use roamer_protocol::{
    files::{FileError, PrivateDirectory},
    identity::{Fingerprint, Identity, IdentityError},
};
use serde::{Deserialize, Serialize};

use crate::client::viewer::Backend;

/// The UDP port that agents listen on unless told otherwise.
pub const DEFAULT_PORT: u16 = 47600;

const HOSTS: &str = "hosts.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Host {
    pub address: String,
    /// The only certificate this host may show.
    pub fingerprint: Fingerprint,
    /// What shows its apps, if the user has chosen that.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<Backend>,
}

/// Paired hosts by the name the user gave them.
#[derive(Debug, Clone)]
pub struct Hosts(PrivateDirectory);

impl Hosts {
    pub fn open(directory: &Path) -> Result<Self, FileError> {
        Ok(Self(PrivateDirectory::open(directory)?))
    }

    pub fn identity(&self) -> Result<Identity, IdentityError> {
        self.0.identity()
    }

    pub fn all(&self) -> Result<BTreeMap<String, Host>, FileError> {
        self.0.read(HOSTS)
    }

    pub fn get(&self, name: &str) -> Result<Option<Host>, FileError> {
        Ok(self.all()?.remove(name))
    }

    pub fn save(&self, name: &str, host: Host) -> Result<(), FileError> {
        self.0.update(HOSTS, |hosts: &mut BTreeMap<String, Host>| {
            hosts.insert(name.to_owned(), host);
        })
    }

    /// Returns false if there was no such host.
    pub fn forget(&self, name: &str) -> Result<bool, FileError> {
        self.0.update(HOSTS, |hosts: &mut BTreeMap<String, Host>| {
            hosts.remove(name).is_some()
        })
    }
}

/// Where the client keeps its files, unless the user has chosen a place. Returns
/// `None` if this user has no home directory.
pub fn directory() -> Option<PathBuf> {
    let directories = directories::ProjectDirs::from("", "", "roamer")?;
    let state = directories.state_dir();
    Some(state.unwrap_or(directories.data_local_dir()).join("client"))
}

/// Adds the default port if the user typed none.
pub fn with_port(address: &str) -> String {
    if address.parse::<Ipv6Addr>().is_ok() {
        return format!("[{address}]:{DEFAULT_PORT}");
    }
    let after_brackets = address.rsplit(']').next().unwrap_or(address);
    if after_brackets.contains(':') {
        address.to_owned()
    } else {
        format!("{address}:{DEFAULT_PORT}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_port_is_added_only_if_missing() {
        for (typed, full) in [
            ("box", "box:47600"),
            ("box:1", "box:1"),
            ("10.0.0.2", "10.0.0.2:47600"),
            ("::1", "[::1]:47600"),
            ("[::1]", "[::1]:47600"),
            ("[::1]:1", "[::1]:1"),
        ] {
            assert_eq!(with_port(typed), full);
        }
    }
}
