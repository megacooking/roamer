//! A Wayland compositor for one session of the Roamer agent.
//!
//! It has no screen. Every window of its apps becomes a window on an RDP client
//! that connects through the agent. It never listens on the network, and it does
//! not check who connects: the socket it inherits is in a private directory.

mod clipboard;
mod convert;
mod cursor;
mod drag;
mod flow;
mod focus;
mod gpu;
mod hand;
mod icons;
mod input;
mod keys;
mod link;
mod lossy;
mod pace;
mod pixels;
mod planar;
mod play;
mod present;
mod preview;
mod rdp;
mod shown;
mod snap;
mod sound;
mod state;
mod stream;
mod sync;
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
use clap::{Args, Parser, Subcommand};
use roamer_protocol::video::Settings;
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
    drag::Snapping,
    present::{FromPresenter, ToPresenter},
    rdp::FromClient,
    sound::Speakers,
    state::State,
    video::Choice,
};

/// Shows the windows of Linux apps on an RDP client. The Roamer agent starts it.
#[derive(Parser)]
#[command(
    version,
    subcommand_negates_reqs = true,
    args_conflicts_with_subcommands = true
)]
struct Program {
    #[command(subcommand)]
    question: Option<Question>,
    #[command(flatten)]
    arguments: Option<Arguments>,
}

#[derive(Subcommand)]
enum Question {
    /// List the encoders for video, best first: a name, what it needs, why it does not
    /// work here, `settings` if that is only because of these, and the codecs that it
    /// encodes with commas in between, with tabs between all of that
    Encoders {
        /// Which GPU to use: auto, none, or the path of a render node
        #[arg(long, default_value = "auto")]
        gpu: String,
        /// What they have to take. See the other option with this name
        #[arg(long, default_value = "{}", value_parser = Settings::from_argument)]
        encoder_settings: Settings,
    },
}

#[derive(Args)]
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
    /// The most frames per second that a window can show [default: what the screen of the
    /// client shows, or 60 for FreeRDP]
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..=1000))]
    max_fps: Option<u32>,
    /// Which GPU to use: auto, none, or the path of a render node
    #[arg(long, default_value = "auto")]
    gpu: String,
    /// Which encoder to use for video [default: the first that works]
    #[arg(long)]
    encoder: Option<Choice>,
    /// How to encode, as JSON. The agent writes this
    #[arg(long, default_value = "{}", value_parser = Settings::from_argument)]
    encoder_settings: Settings,
    /// Who moves windows that the user drags, and snaps them to the edges of the screen.
    /// On a Wayland desktop, Roamer's own viewer always leaves that to the desktop
    #[arg(long, default_value = "client")]
    snapping: Snapping,
    /// The icon of the app that is started, as in its desktop entry. For windows that have none
    #[arg(long)]
    icon: Option<String>,
    /// A named pipe with the sound of the session: 44100 Hz, 16 bits, two channels
    #[arg(long)]
    sound: Option<PathBuf>,
}

fn find_gpu(chosen: &str) -> Option<PathBuf> {
    match chosen {
        "auto" => video::first_gpu(),
        "none" => None,
        path => Some(PathBuf::from(path)),
    }
}

fn list_encoders(gpu: &str, settings: &Settings) {
    for encoder in video::list(find_gpu(gpu).as_deref(), settings) {
        let help = encoder.name.get_help().map(ToString::to_string);
        let problem = encoder.works.err().map(|error| format!("{error:#}"));
        let [help, problem] = [help, problem].map(Option::unwrap_or_default);
        let only = if encoder.only_settings {
            "settings"
        } else {
            ""
        };
        let codecs = encoder.codecs.iter().map(|it| it.name());
        let codecs = codecs.collect::<Vec<_>>().join(",");
        let name = encoder.name.get_name();
        println!("{name}\t{help}\t{problem}\t{only}\t{codecs}");
    }
}

fn main() -> anyhow::Result<()> {
    let filter = EnvFilter::try_from_default_env();
    tracing_subscriber::fmt()
        .with_env_filter(filter.unwrap_or_else(|_| EnvFilter::new("warn,roamer_compositor=info")))
        .with_writer(std::io::stderr)
        .init();
    let program = Program::parse();
    if let Some(Question::Encoders {
        gpu,
        encoder_settings,
    }) = program.question
    {
        list_encoders(&gpu, &encoder_settings);
        return Ok(());
    }
    let arguments = program.arguments.context("nothing to do")?;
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

    let (to_main, done) = channel::channel::<FromPresenter>();
    let gpu = find_gpu(&arguments.gpu);
    let present::Started {
        presenter,
        formats,
        can_encode,
    } = present::start(
        to_main,
        gpu.clone(),
        arguments.encoder,
        arguments.encoder_settings,
    )?;
    let insert_failed = |error: &dyn std::fmt::Display| anyhow::anyhow!("event loop: {error}");
    handle
        .insert_source(done, |event, (), state| match event {
            Event::Msg(FromPresenter::Begun(window, held)) => state.begun(window, held),
            Event::Msg(FromPresenter::Done(window)) => state.presented(window),
            Event::Msg(FromPresenter::Seen(window)) => state.seen_by_client(window),
            Event::Closed => {}
        })
        .map_err(|error| insert_failed(&error))?;

    let (to_main, found) = channel::channel();
    let icons = icons::start(arguments.icon, to_main).context("start looking for icons")?;
    handle
        .insert_source(found, |event, (), state| {
            if let Event::Msg(message) = event {
                state.icon_message(message);
            }
        })
        .map_err(|error| insert_failed(&error))?;

    let mut state = State::new(
        handle.clone(),
        events.get_signal(),
        display.handle(),
        presenter.clone(),
        icons,
        arguments.max_fps,
        arguments.snapping,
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

    // Whoever started this waits for a line with the X display, if there is one. The line
    // also says so if Roamer's own viewer would get nothing, because that is all video.
    let xwayland = xwayland::start(&handle, &state.display, move |display| {
        let display = display.map(|number| format!(" :{number}"));
        let video = if can_encode { "" } else { " no-video" };
        println!("ready{}{video}", display.unwrap_or_default());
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
