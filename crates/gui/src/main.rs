//! The `roamer-gui` program: one window for both sides of Roamer.

// Without this, Windows opens a terminal beside the window.
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::path::PathBuf;

use clap::Parser;
use gpui_kit::{
    AppContext, Bounds, QuitMode, WindowBounds, WindowDecorations, WindowOptions, assets::Assets,
    px, size,
};
use roamer::Roamer;
use showing::Showing;
use tracing_subscriber::EnvFilter;

mod agent;
mod client;
mod computer;
mod dialogs;
mod encoder_settings;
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
    } = arguments;
    application.run(move |cx| {
        look::init(cx);
        Showing::init(cx);
        let bounds = Bounds::centered(None, size(px(960.), px(680.)), cx);
        let mut options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(680.), px(420.))),
            app_id: Some("roamer".to_owned()),
            window_decorations: Some(WindowDecorations::Server),
            ..Default::default()
        };
        if let Some(titlebar) = &mut options.titlebar {
            titlebar.title = Some("Roamer".into());
        }
        let opened = gpui_kit::open_window(options, cx, move |window, cx| {
            look::follow_system(window, cx);
            cx.new(|cx| {
                let mut roamer = Roamer::new(state, agent_state, window, cx);
                if this_computer {
                    roamer.open_this_computer(window, cx);
                }
                roamer
            })
        });
        cx.spawn(async move |cx| {
            if let Err(error) = opened.await {
                eprintln!("roamer-gui: could not open a window: {error:#}");
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
    });
}
