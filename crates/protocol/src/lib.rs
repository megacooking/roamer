//! What the agent and its clients agree on.
//!
//! - [`files`]: a directory that only this user can read.
//! - [`message`]: the five requests, their replies and errors.
//! - [`frame`]: how a message travels on a stream, including the version check.
//! - [`identity`]: the certificate each side is known by.
//! - [`transport`]: QUIC settings that pin those certificates.
//! - [`pairing`]: how a one-time code makes both sides trust each other.
//! - [`rdp`]: the connection details of the one backend there is so far.

pub mod files;
pub mod frame;
pub mod identity;
pub mod message;
pub mod pairing;
pub mod rdp;
pub mod transport;

/// The protocol version this build speaks.
///
/// Raise it for every change that an older peer would misread.
pub const VERSION: u16 = 1;
