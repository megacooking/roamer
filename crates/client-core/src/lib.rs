//! Everything a client does. It prints nothing and asks nothing, so that a
//! command line and a GUI can share it.

pub mod client;
pub mod hosts;
pub mod local;
pub mod logins;
pub mod viewer;
pub mod xfreerdp;

pub use client::{Client, ClientError};
