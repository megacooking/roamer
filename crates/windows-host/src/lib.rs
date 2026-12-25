//! Sends the windows of apps on this Windows desktop to Roamer's own viewer, and does
//! what the viewer says.
//!
//! The agent runs this as the user who is signed in, once for each connection. The
//! messages of [`roamer_protocol::stream`] go through its pipes. The desktop
//! is the one that the user sees, so both share its pointer and its keyboard. What does
//! not belong to the apps is never sent, and gets no input.

#![cfg(windows)]

mod apps;
mod camera;
mod cursor;
mod icons;
mod input;
mod pictures;
mod session;
mod sound;
mod window;

pub use self::{apps::Apps, pictures::can_encode, session::run};
