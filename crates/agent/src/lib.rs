//! The host side: pairing, the published list, and access to sessions.

pub mod backend;
pub mod directory;
pub mod fake;
#[cfg(target_os = "linux")]
pub mod linux;
pub mod server;
pub mod store;
#[cfg(windows)]
pub mod windows;
