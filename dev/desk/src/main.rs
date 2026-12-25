//! A small Wayland desktop for the tests of Roamer's viewer.
//!
//! It has no screen. dev/e2e/desk.py moves its pointer, presses its keys, and asks where
//! the windows are and what they show. As on real desktops, it draws title bars if an app
//! wants that, windows are moved and resized with the pointer, and snap to the edges.
//!
//!     roamer-test-desk SOCKET WIDTH HEIGHT
//!
//! Every line on the standard input is a command, and has one line as its answer. Only
//! the picture has its pixels after that.

mod handlers;
mod state;
mod window;

use std::{
    io::{BufRead, Write},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use anyhow::Context;
use smithay::{
    reexports::{
        calloop::{
            EventLoop, Interest, Mode, PostAction,
            channel::{self, Event},
            generic::Generic,
            timer::{TimeoutAction, Timer},
        },
        wayland_server::Display,
    },
    wayland::socket::ListeningSocketSource,
};

use crate::{handlers::ClientState, state::State};

/// How often the screen shows something new, and apps may draw.
const FRAME: Duration = Duration::from_nanos(1_000_000_000 / 60);

fn main() -> anyhow::Result<()> {
    let mut arguments = std::env::args().skip(1);
    let mut next = || {
        arguments
            .next()
            .context("roamer-test-desk SOCKET WIDTH HEIGHT")
    };
    let (socket, width, height) = (next()?, next()?.parse()?, next()?.parse()?);
    let mut events = EventLoop::<State>::try_new()?;
    let handle = events.handle();
    let display = Display::<State>::new()?;
    let mut state = State::new(display.handle(), (width, height).into())?;

    let failed = |error: &dyn std::fmt::Display| anyhow::anyhow!("{error}");
    let socket = ListeningSocketSource::with_name(&socket)?;
    handle
        .insert_source(socket, |stream, (), state| {
            let _ = state
                .display
                .insert_client(stream, Arc::new(ClientState::default()));
        })
        .map_err(|error| failed(&error))?;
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
        .map_err(|error| failed(&error))?;
    let timer = Timer::from_duration(FRAME);
    handle
        .insert_source(timer, |due, (), state| {
            state.draw_again();
            // A late one does not move those after it, but nothing is made up for.
            TimeoutAction::ToInstant((due + FRAME).max(Instant::now()))
        })
        .map_err(|error| failed(&error))?;

    let (commands, incoming) = channel::channel();
    thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            let _ = commands.send(line);
        }
    });
    let stop = events.get_signal();
    handle
        .insert_source(incoming, move |event, (), state| match event {
            Event::Msg(line) => {
                let answer = state.command(&line);
                let mut out = std::io::stdout().lock();
                if out.write_all(&answer).and_then(|()| out.flush()).is_err() {
                    stop.stop();
                }
            }
            // Whoever has started this is gone.
            Event::Closed => stop.stop(),
        })
        .map_err(|error| failed(&error))?;

    println!("ready");
    std::io::stdout().flush()?;
    events.run(None, &mut state, |state| {
        state.popups.cleanup();
        let _ = state.display.flush_clients();
    })?;
    Ok(())
}
