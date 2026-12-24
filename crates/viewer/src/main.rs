//! Shows the windows of a Roamer session on a Wayland desktop.
//!
//! It never touches the network. The `roamer` client starts it and gives it one end of
//! a pipe as its standard input, which carries the messages in
//! `roamer_protocol::stream`.

#[cfg(target_os = "linux")]
mod clipboard;
#[cfg(target_os = "linux")]
mod contents;
#[cfg(target_os = "linux")]
mod desktop;
#[cfg(target_os = "linux")]
mod h264;
#[cfg(target_os = "linux")]
mod host;
#[cfg(target_os = "linux")]
mod input;
#[cfg(target_os = "linux")]
mod speakers;
#[cfg(target_os = "linux")]
mod window;

#[cfg(target_os = "linux")]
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
    // `roamer` shows the last line of what this says.
    std::panic::set_hook(Box::new(|failure| {
        eprintln!("{}", failure.to_string().replace('\n', " "));
    }));
    match action {
        Action::Check => desktop::check(),
        Action::Show { app } => desktop::show(app),
    }
}

#[cfg(not(target_os = "linux"))]
fn main() -> anyhow::Result<()> {
    anyhow::bail!("it runs only on Linux")
}
