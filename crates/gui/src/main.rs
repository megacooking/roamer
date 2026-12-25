//! The `roamer-gui` program: one window for both sides of Roamer.

// Without this, Windows opens a terminal beside the window.
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::path::PathBuf;

use clap::{Parser, Subcommand};
use gpui_kit::{
    AnyWindowHandle, App, AppContext, Bounds, Entity, QuitMode, Task, WindowBounds,
    WindowDecorations, WindowOptions, assets::Assets, px, size,
};
use roamer::Roamer;
use roamer_protocol::message::AppId;
use showing::Showing;
use tracing_subscriber::EnvFilter;

mod agent;
mod client;
mod computer;
mod dialogs;
mod encoder_settings;
mod launching;
mod look;
mod roamer;
mod setup;
mod showing;
mod this_computer;
mod work;

/// Uses the apps of other computers, and shares those of this one.
#[derive(Parser)]
#[command(version)]
struct Arguments {
    /// Where the client keeps its key and its paired hosts
    #[arg(long, value_name = "DIRECTORY")]
    state: Option<PathBuf>,
    /// Where the agent keeps its key, its paired clients and its published apps
    #[arg(long, value_name = "DIRECTORY")]
    agent_state: Option<PathBuf>,
    /// Open the page of this computer first
    #[arg(long)]
    this_computer: bool,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Show one app and nothing else. The menu of the desktop uses this
    #[command(hide = true)]
    Launch { host: String, app: AppId },
}

fn window_options() -> WindowOptions {
    let mut options = WindowOptions {
        app_id: Some("roamer".to_owned()),
        window_decorations: Some(WindowDecorations::Server),
        ..Default::default()
    };
    if let Some(titlebar) = &mut options.titlebar {
        titlebar.title = Some("Roamer".into());
    }
    options
}

fn open_roamer(
    state: Option<PathBuf>,
    agent_state: Option<PathBuf>,
    cx: &mut App,
) -> Task<anyhow::Result<(AnyWindowHandle, Entity<Roamer>)>> {
    let bounds = Bounds::centered(None, size(px(960.), px(680.)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(680.), px(420.))),
        ..window_options()
    };
    gpui_kit::open_window(options, cx, move |window, cx| {
        look::follow_system(window, cx);
        cx.new(|cx| Roamer::new(state, agent_state, window, cx))
    })
}

fn main() {
    let arguments = Arguments::parse();
    let log = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("error"));
    tracing_subscriber::fmt()
        .with_env_filter(log)
        .with_writer(std::io::stderr)
        .log_internal_errors(false)
        .init();
    let application = gpui_kit::application()
        .with_assets(Assets)
        .with_quit_mode(QuitMode::Explicit);
    let Arguments {
        state,
        agent_state,
        this_computer,
        command,
    } = arguments;
    application.run(move |cx| {
        look::init(cx);
        Showing::init(cx);
        if let Some(Command::Launch { host, app }) = command {
            return launching::open(host, app, cx);
        }
        let opened = open_roamer(state, agent_state, cx);
        cx.spawn(async move |cx| match opened.await {
            Ok((window, roamer)) if this_computer => {
                let _ = window.update(cx, |_, window, cx| {
                    roamer.update(cx, |roamer, cx| roamer.open_this_computer(window, cx));
                });
            }
            Ok(_) => {}
            Err(error) => {
                eprintln!("roamer-gui: could not open a window: {error:#}");
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_name_from_the_menu_is_an_option() {
        for (host, app) in [
            ("box", "editor"),
            ("--state", "--help"),
            ("--", "--"),
            ("a b", "-x"),
        ] {
            let line = ["roamer-gui", "launch", "--", host, app];
            let read = Arguments::try_parse_from(line).unwrap();
            let Some(Command::Launch { host: h, app: a }) = read.command else {
                panic!("it does not launch");
            };
            assert_eq!((h.as_str(), a.as_str()), (host, app));
            assert_eq!(read.state, None);
        }
    }
}
