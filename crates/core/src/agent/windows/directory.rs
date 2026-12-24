//! Keeps others out of the agent's files on Windows. On Linux, the store does that.

use super::{account::Account, system::restrict};

/// Makes the directory, and keeps others out of it. Has to come before the first
/// file, because one is the agent's private key. Needs an administrator, except in
/// a directory that the user has chosen.
pub fn prepare(state: &std::path::Path, chosen_by_user: bool) -> Result<(), NotPrepared> {
    // Someone who tries the agent in a directory of their own has to get in again.
    let user = Account::current().filter(|_| chosen_by_user);
    std::fs::create_dir_all(state)
        .and_then(|()| restrict(state, user.as_ref()))
        .map_err(|source| NotPrepared {
            directory: state.display().to_string(),
            source,
        })
}

#[derive(Debug, thiserror::Error)]
#[error("could not make {directory} private. Start this as administrator")]
pub struct NotPrepared {
    directory: String,
    source: std::io::Error,
}
