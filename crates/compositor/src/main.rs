//! A Wayland compositor for one session of the Roamer agent.
//!
//! It has no screen. Every window of its apps becomes a window on an RDP client
//! that connects through the agent. It never listens on the network, and it does
//! not check who connects: the socket it inherits is in a private directory.

mod clipboard;
mod convert;
mod cursor;
mod flow;
mod focus;
mod gpu;
mod input;
mod keys;
mod lossy;
mod pace;
mod pixels;
mod planar;
mod play;
mod present;
mod rdp;
mod shown;
mod sound;
mod state;
mod title;
mod transfer;
mod video;
mod window;
mod xdg;
mod xwayland;

use std::{
    io::Write,
    os::{
        fd::{FromRawFd, OwnedFd, RawFd},
        unix::net::UnixListener,
    },
    path::PathBuf,
    sync::Arc,
};

use anyhow::Context;
use clap::Parser;
use smithay::{
    reexports::{
        calloop::{
            EventLoop, Interest, Mode, PostAction,
            channel::{self, Event},
            generic::Generic,
        },
        wayland_server::Display,
    },
    wayland::socket::ListeningSocketSource,
};
use tracing::warn;
use tracing_subscriber::EnvFilter;

use crate::{
    present::{Done, ToPresenter},
    rdp::FromClient,
    sound::Speakers,
    state::State,
};

/// Shows the windows of Linux apps on an RDP client. The Roamer agent starts it.
#[derive(Parser)]
#[command(version)]
struct Arguments {
    /// The number of an inherited file descriptor, a Unix socket that listens for RDP clients
    #[arg(long)]
    rdp_fd: RawFd,
    /// The certificate for RDP, as PEM
    #[arg(long)]
    certificate: PathBuf,
    /// The private key of the certificate, as PEM
    #[arg(long)]
    key: PathBuf,
    /// The name of the socket for Wayland apps, in $XDG_RUNTIME_DIR
    #[arg(long, default_value = "wayland-0")]
    socket: String,
    /// The most frames per second that a window can show
    #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u32).range(1..=1000))]
    max_fps: u32,
    /// Which GPU to use: auto, none, or the path of a render node
    #[arg(long, default_value = "auto")]
    gpu: String,
    /// A named pipe with the sound of the session: 44100 Hz, 16 bits, two channels
    #[arg(long)]
    sound: Option<PathBuf>,
}

fn main() -> anyhow::Result<()> {
    let filter = EnvFilter::try_from_default_env();
    tracing_subscriber::fmt()
        .with_env_filter(filter.unwrap_or_else(|_| EnvFilter::new("warn,roamer_compositor=info")))
        .with_writer(std::io::stderr)
        .init();
    let arguments = Arguments::parse();
    // Nobody else may connect to a socket that is made here.
    rustix::process::umask(rustix::fs::Mode::from_raw_mode(0o077));
    // SAFETY: the one who started this passed the descriptor for this purpose,
    // and nothing else here uses it.
    #[expect(unsafe_code)]
    let listener = unsafe { OwnedFd::from_raw_fd(arguments.rdp_fd) };
    let listener = UnixListener::from(listener);

    let mut events = EventLoop::<State>::try_new()?;
    let handle = events.handle();
    let display = Display::<State>::new()?;

    let (to_main, done) = channel::channel::<Done>();
    let gpu = match arguments.gpu.as_str() {
        "auto" => video::first_gpu(),
        "none" => None,
        path => Some(PathBuf::from(path)),
    };
    let (presenter, formats) = present::start(to_main, gpu.clone())?;
    let insert_failed = |error: &dyn std::fmt::Display| anyhow::anyhow!("event loop: {error}");
    handle
        .insert_source(done, |event, (), state| {
            if let Event::Msg(done) = event {
                state.presented(&done);
            }
        })
        .map_err(|error| insert_failed(&error))?;

    let mut state = State::new(
        handle.clone(),
        events.get_signal(),
        display.handle(),
        presenter.clone(),
        arguments.max_fps,
    )?;
    if let Some(gpu) = gpu.filter(|_| !formats.is_empty()) {
        state.share_gpu(&gpu, formats)?;
    }

    let socket = ListeningSocketSource::with_name(&arguments.socket)
        .context("open the socket for Wayland apps")?;
    handle
        .insert_source(socket, |stream, (), state| {
            let data = state::new_client_data();
            if let Err(error) = state.display.insert_client(stream, data) {
                warn!(%error, "could not accept an app");
            }
        })
        .map_err(|error| insert_failed(&error))?;
    handle
        .insert_source(
            Generic::new(display, Interest::READ, Mode::Level),
            |_, display, state| {
                // SAFETY: the display is not dropped while it is in use here.
                #[expect(unsafe_code)]
                let display = unsafe { display.get_mut() };
                display.dispatch_clients(state)?;
                Ok(PostAction::Continue)
            },
        )
        .map_err(|error| insert_failed(&error))?;

    let (to_main, from_client) = channel::channel::<FromClient>();
    handle
        .insert_source(from_client, |event, (), state| {
            if let Event::Msg(message) = event {
                state.client_message(message);
            }
        })
        .map_err(|error| insert_failed(&error))?;
    let shown = Arc::new(move |shown| {
        let _ = presenter.send(ToPresenter::Shown(shown));
    });
    let speakers = match &arguments.sound {
        Some(pipe) => {
            let speakers = Speakers::default();
            speakers.play(pipe).context("open the pipe with sound")?;
            Some(speakers)
        }
        None => None,
    };
    rdp::start(
        listener,
        &arguments.certificate,
        &arguments.key,
        to_main,
        shown,
        speakers,
    )?;

    // Whoever started this waits for a line with the X display, if there is one.
    let xwayland = xwayland::start(&handle, &state.display, |display| {
        match display {
            Some(number) => println!("ready :{number}"),
            None => println!("ready"),
        }
        let _ = std::io::stdout().flush();
    });
    // Ends on SIGTERM.
    events.run(None, &mut state, State::refresh)?;
    // This deletes the socket and the lock file of the X server.
    if let Some(xwayland) = xwayland {
        handle.remove(xwayland);
    }
    Ok(())
}
