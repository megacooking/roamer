//! What the agent and its clients agree on.
//!
//! - [`files`]: a directory that only this user can read.
//! - [`message`]: the five requests, their replies and errors.
//! - [`frame`]: how a message travels on a stream, including the version check.
//! - [`identity`]: the certificate each side is known by.
//! - [`transport`]: QUIC settings that pin those certificates.
//! - [`pairing`]: how a one-time code makes both sides trust each other.
//! - [`video`]: how the host encodes video, as its owner has set it.
//! - [`rate`]: how many pictures in a second a window gets.
//! - [`rdp`]: the connection details of the one backend there is so far.

pub mod files;
pub mod frame;
pub mod icon;
pub mod identity;
pub mod keys;
pub mod lanes;
pub mod message;
pub mod pairing;
pub mod pipe;
pub mod rate;
pub mod rdp;
pub mod stream;
pub mod transport;
pub mod video;

/// The protocol version this build speaks.
///
/// Raise it for every change that an older peer would misread.
pub const VERSION: u16 = 1;

/// What this computer calls itself, if it has a name.
pub fn computer_name() -> Option<String> {
    let file = std::fs::read_to_string("/etc/hostname").ok();
    let name = file.or_else(|| std::env::var("COMPUTERNAME").ok())?;
    let name = name.trim();
    (!name.is_empty()).then(|| name.to_owned())
}
