//! Where the two sides keep their files, and what can go wrong with those.
//!
//! Each side has a directory of its own, because each has a key of its own.

use std::{io, path::PathBuf};

use roamer_protocol::{files::FileError, identity::IdentityError, pairing::Rejected};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Client,
    Agent,
}

impl Side {
    /// The place for its files, unless the user has chosen one. Returns `None` if this
    /// user has no home directory.
    pub fn directory(self) -> Option<PathBuf> {
        // The service and the commands run as different users, so they need one place.
        // Only administrators can write here, so nobody else can prepare it.
        #[cfg(windows)]
        if self == Self::Agent
            && let Ok(programs) = crate::agent::windows::system::program_files()
        {
            return Some(programs.join("Roamer").join("state"));
        }
        let directories = directories::ProjectDirs::from("", "", "roamer")?;
        let state = directories.state_dir();
        let state = state.unwrap_or(directories.data_local_dir());
        Some(state.join(match self {
            Self::Client => "client",
            Self::Agent => "agent",
        }))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error(transparent)]
    File(#[from] FileError),
    #[error(transparent)]
    Identity(#[from] IdentityError),
    #[error("could not change the menu of your desktop: {0}")]
    Menu(#[source] io::Error),
    /// Only the agent checks codes.
    #[error(transparent)]
    Pairing(#[from] Rejected),
}
