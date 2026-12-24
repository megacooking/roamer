//! Everything a client does. It prints nothing and asks nothing, so that a
//! command line and a GUI can share it.

pub mod client;
pub mod freerdp;
pub mod hosts;
pub mod local;
pub mod logins;
#[cfg(target_os = "linux")]
pub mod streaming;
pub mod viewer;

pub use client::{Client, ClientError};
