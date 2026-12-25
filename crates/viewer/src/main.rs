//! Shows the windows of a Roamer session on this desktop.
//!
//! It never touches the network. The `roamer` client starts it. The messages in
//! `roamer_protocol::stream` come through its standard input, and its own go to its
//! standard output.

// Otherwise Windows opens a console for it.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(any(target_os = "linux", windows))]
mod contents;
#[cfg(any(target_os = "linux", windows))]
mod decoders;
#[cfg(any(target_os = "linux", windows))]
mod decoding;
#[cfg(target_os = "linux")]
#[path = "linux/mod.rs"]
mod desktop;
#[cfg(windows)]
#[path = "windows/mod.rs"]
mod desktop;
#[cfg(any(target_os = "linux", windows))]
mod pacing;
#[cfg(any(target_os = "linux", windows))]
mod session;
#[cfg(any(target_os = "linux", windows))]
mod speakers;
#[cfg(any(target_os = "linux", windows))]
mod video;

#[cfg(any(target_os = "linux", windows))]
fn main() -> anyhow::Result<()> {
    use clap::{Parser, Subcommand};
    use tracing_subscriber::EnvFilter;

    /// Shows the windows of a Roamer session. `roamer` starts it.
    #[derive(Parser)]
    #[command(version)]
    struct Program {
        #[command(subcommand)]
        action: Action,
    }

    #[derive(Subcommand)]
    enum Action {
        /// See whether this desktop can show the windows.
        Check,
        /// Test the decoders, and list the ones that work.
        Decoders,
        /// Show the session that comes through the standard input.
        Show {
            /// The desktop finds the icon with it.
            app: String,
        },
    }

    let action = Program::parse().action;
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_env("ROAMER_LOG"))
        .with_writer(std::io::stderr)
        .init();
    // `roamer` shows the last line of what this says. Rust would say more if Windows had
    // called the code that failed.
    std::panic::set_hook(Box::new(|failure| {
        eprintln!("{}", failure.to_string().replace('\n', " "));
        std::process::exit(101);
    }));
    match action {
        Action::Check => desktop::check(),
        Action::Decoders => {
            decoders::test();
            Ok(())
        }
        Action::Show { app } => desktop::show(app),
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
fn main() -> anyhow::Result<()> {
    anyhow::bail!("it runs only on Linux and Windows")
}
