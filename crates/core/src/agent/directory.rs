//! Where the agent keeps its files, unless its owner has chosen a place.

use std::path::PathBuf;

/// Returns `None` if this user has no home directory.
pub fn default() -> Option<PathBuf> {
    // The service and the commands run as different users, so they need one place.
    // Only administrators can write here, so nobody else can prepare it.
    #[cfg(windows)]
    if let Ok(programs) = crate::agent::windows::system::program_files() {
        return Some(programs.join("Roamer").join("state"));
    }
    let directories = directories::ProjectDirs::from("", "", "roamer")?;
    let state = directories.state_dir();
    Some(state.unwrap_or(directories.data_local_dir()).join("agent"))
}

/// Makes the directory, and keeps others out of it. Has to come before the first
/// file, because one is the agent's private key. Needs an administrator, except in
/// a directory that the user has chosen.
#[cfg(windows)]
pub fn prepare(state: &std::path::Path, chosen_by_user: bool) -> Result<(), NotPrepared> {
    use crate::agent::windows::{account::Account, system::restrict};

    // Someone who tries the agent in a directory of their own has to get in again.
    let user = Account::current().filter(|_| chosen_by_user);
    std::fs::create_dir_all(state)
        .and_then(|()| restrict(state, user.as_ref()))
        .map_err(|source| NotPrepared {
            directory: state.display().to_string(),
            source,
        })
}

#[cfg(windows)]
#[derive(Debug, thiserror::Error)]
#[error("could not make {directory} private. Start this as administrator")]
pub struct NotPrepared {
    directory: String,
    source: std::io::Error,
}
