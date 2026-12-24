//! The side that shows the apps of other computers.

pub mod connection;
pub mod freerdp;
pub mod hosts;
pub mod local;
pub mod logins;
#[cfg(any(target_os = "linux", windows))]
pub mod streaming;
pub mod viewer;

pub use connection::{Client, ClientError};
