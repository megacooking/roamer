//! The hosts this client is paired with.

use std::{collections::BTreeMap, fs::File, net::Ipv6Addr, path::Path};

use roamer_protocol::{
    files::PrivateDirectory,
    identity::{Fingerprint, Identity},
};
use roamer_setup::Shortcuts;
use serde::{Deserialize, Serialize};

use crate::{
    client::viewer::Backend,
    state::{Side, StoreError},
};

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
pub struct Hosts {
    files: PrivateDirectory,
    /// The directory is the one that Roamer uses if nobody chooses another.
    is_usual: bool,
}

impl Hosts {
    pub fn open(directory: &Path) -> Result<Self, StoreError> {
        Ok(Self {
            files: PrivateDirectory::open(directory)?,
            is_usual: Side::Client.directory().as_deref() == Some(directory),
        })
    }

    pub fn identity(&self) -> Result<Identity, StoreError> {
        Ok(self.files.identity()?)
    }

    pub fn all(&self) -> Result<BTreeMap<String, Host>, StoreError> {
        Ok(self.files.read(HOSTS)?)
    }

    pub fn get(&self, name: &str) -> Result<Option<Host>, StoreError> {
        Ok(self.all()?.remove(name))
    }

    pub fn save(&self, name: &str, host: Host) -> Result<(), StoreError> {
        Ok(self
            .files
            .update(HOSTS, |hosts: &mut BTreeMap<String, Host>| {
                hosts.insert(name.to_owned(), host);
            })?)
    }

    /// The apps of these hosts in the menu of the desktop. An entry there names only a host
    /// and an app, so it works only for the usual directory.
    pub fn shortcuts(&self) -> Result<Option<Shortcuts>, StoreError> {
        let shortcuts = self.is_usual.then(Shortcuts::for_user).transpose();
        shortcuts.map_err(StoreError::Menu)
    }

    /// Only one process at a time has this, and the others wait until it drops it. It looks
    /// what runs, and starts what does not.
    pub fn launching(&self) -> Result<File, StoreError> {
        Ok(self.files.lock("launching")?)
    }

    /// Also removes its apps from the menu. Returns false if there was no such host.
    pub fn forget(&self, name: &str) -> Result<bool, StoreError> {
        if let Some(shortcuts) = self.shortcuts()? {
            shortcuts.remove_host(name).map_err(StoreError::Menu)?;
        }
        Ok(self
            .files
            .update(HOSTS, |hosts: &mut BTreeMap<String, Host>| {
                hosts.remove(name).is_some()
            })?)
    }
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
