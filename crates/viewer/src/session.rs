//! What is done with the messages of the host, on every desktop.

use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

use roamer_protocol::{
    icon::{self, Icon},
    lanes::Message,
    pipe::Out,
    stream::{self, Area, Content, Edge, Hello, Shown, ToClient, ToHost},
};
use tracing::{debug, trace, warn};

use crate::{
    decoding::{Decoding, Made},
    speakers::Speakers,
};

/// Pictures may come before their window, but not this much.
const ORPHANED: Duration = Duration::from_secs(30);

/// The part that differs from one system to the next.
pub trait Desktop {
    type Window: Showing;

    fn replies(&self) -> &Out;
    fn speakers(&mut self) -> &mut Speakers;
    fn decoding(&self) -> &Decoding;
    fn windows(&mut self) -> &mut BTreeMap<u32, Self::Window>;
    fn icons(&mut self) -> &mut icon::Reader;
    /// A window is new or has changed.
    fn know(&mut self, window: stream::Window);
    /// Takes the window from the screen. It may still be in [`Desktop::windows`].
    fn hide(&mut self, id: u32);
    /// Makes the window, if it was only waiting for its first picture.
    fn show(&mut self, id: u32);
    /// Shows what is new in these areas.
    fn draw(&mut self, id: u32, areas: &[Area]);
    /// Lets the desktop drag the window, whose app has the click.
    fn start_move(&mut self, id: u32);
    fn start_resize(&mut self, id: u32, edge: Edge);
    /// These three come only if [`Hello::screens`] says something.
    fn obey_places(&mut self) {}
    /// Lets a window follow the pointer, which is here in it.
    fn hold(&mut self, _window: Option<(u32, i32, i32)>) {}
    fn preview(&mut self, _area: Option<[i32; 4]>) {}
    /// Gives the pointer to the game in this window, or takes it back.
    fn lock(&mut self, window: Option<u32>);
    /// The window is in [`Desktop::windows`], but may not be on the screen yet.
    fn give_icon(&mut self, id: u32, icon: Icon);
    /// See [`stream::CURSOR`].
    fn take_cursor(&mut self, message: &[u8]);
    /// An app of the host has copied something, or has forgotten what it had.
    fn copied_there(&mut self, contents: Vec<Content>);
    /// An app of the host pastes what is here.
    fn paste_there(&mut self, content: Content);
    /// The host has sent what an app here wants to paste.
    fn pasted_here(&mut self, answer: Vec<u8>);

    fn hello(&mut self, hello: Hello, has_clipboard: bool) {
        debug!(desktop = ?hello.desktop, hello.frames, "hello");
        self.replies().tell(&ToHost::Hello(hello));
        // From here on the host says what its apps copy.
        if has_clipboard {
            self.replies().tell(&ToHost::Copied(Vec::new()));
        }
    }

    fn message(&mut self, (lane, message): Message, arrived: Instant) {
        match lane {
            stream::CONTROL => match serde_json::from_slice(&message) {
                Ok(message) => self.follow(message),
                // A newer host may say more.
                Err(error) => warn!(%error, "ignored a message"),
            },
            stream::SOUND => {
                let length = u32::try_from(message.len()).unwrap_or(u32::MAX);
                self.replies().tell(&ToHost::Heard(length));
                self.speakers().play(message);
            }
            stream::CURSOR => self.take_cursor(&message),
            stream::CLIPBOARD => self.pasted_here(message),
            stream::ICON => match self.icons().read(&message, arrived) {
                Some((id, icon)) => {
                    let window = self.windows().entry(id);
                    window.or_insert_with(|| Self::Window::new(arrived));
                    self.give_icon(id, icon);
                    self.forget_orphans();
                }
                None => debug!("ignored an icon"),
            },
            window => self.decoding().take(window, message, arrived),
        }
    }

    fn follow(&mut self, message: ToClient) {
        match message {
            ToClient::Window(window) => self.know(window),
            ToClient::Gone(id) => {
                debug!(id, "a window is gone");
                self.hide(id);
                self.windows().remove(&id);
                self.decoding().forget(id);
            }
            ToClient::Move(id) => self.start_move(id),
            ToClient::Resize(id, edge) => self.start_resize(id, edge),
            ToClient::Lock(window) => self.lock(window),
            ToClient::Copied(contents) => self.copied_there(contents),
            ToClient::Paste(content) => self.paste_there(content),
            ToClient::Places => self.obey_places(),
            ToClient::Held(window) => self.hold(window),
            ToClient::Preview(area) => self.preview(area),
        }
    }

    /// Shows the pictures that are ready.
    fn show_pictures(&mut self) {
        while let Some(made) = self.decoding().made() {
            self.picture(made);
            self.decoding().drawn();
        }
    }

    fn picture(&mut self, made: Made) {
        let (id, frame, waited, took) = (made.window, made.frame, made.waited, made.took);
        let began = Instant::now();
        if let Some(cannot) = made.renew {
            self.replies().tell(&ToHost::Renew { window: id, cannot });
        }
        let window = self
            .windows()
            .entry(id)
            .or_insert_with(|| Self::Window::new(made.arrived));
        let is_new = !made.new.is_empty();
        let areas = window.take(made);
        if is_new {
            self.show(id);
            self.draw(id, &areas);
        } else {
            debug!(id, "a picture did not show anything new");
        }
        let micros = |time: Duration| u32::try_from(time.as_micros()).unwrap_or(u32::MAX);
        let shown = Shown {
            frame,
            waited: micros(waited),
            took: micros(took + began.elapsed()),
        };
        trace!(id, ?shown);
        self.replies().tell(&ToHost::Shown(shown));
        self.forget_orphans();
    }

    fn forget_orphans(&mut self) {
        // Either the host has never said what it is, or the window is gone and its last
        // picture or icon came later.
        let is_orphan =
            |it: &Self::Window| it.known().is_none() && it.since().elapsed() >= ORPHANED;
        let orphans = self.windows().iter().filter(|(_, it)| is_orphan(it));
        let orphans: Vec<_> = orphans.map(|(id, _)| *id).collect();
        for id in orphans {
            self.windows().remove(&id);
            self.decoding().forget(id);
        }
    }
}

/// A window of the host.
pub trait Showing {
    fn new(since: Instant) -> Self;
    fn since(&self) -> Instant;
    /// What the host has said about it. A picture may come first.
    fn known(&self) -> Option<&stream::Window>;
    /// Returns what is new to draw.
    fn take(&mut self, made: Made) -> Vec<Area>;
}

/// Tells who has started this that there is something to see.
pub fn announce(announced: &mut bool) {
    if !std::mem::replace(announced, true) {
        eprintln!("{}", stream::SHOWN);
    }
}

/// The window that a popup belongs to has the keyboard, not the popup.
pub fn toplevel_of<W: Showing>(windows: &BTreeMap<u32, W>, mut id: u32) -> u32 {
    // The host could name two popups as the owners of each other.
    for _ in 0..windows.len() {
        let known = windows.get(&id).and_then(W::known);
        match known.filter(|known| known.popup).and_then(|it| it.owner) {
            Some(owner) => id = owner,
            None => break,
        }
    }
    id
}

/// What the desktop wants of a window. It is the desktop that decides.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Wanted {
    pub size: (i32, i32),
    pub mode: stream::Mode,
    pub snapped: bool,
}

impl Default for Wanted {
    fn default() -> Self {
        Self {
            size: (0, 0),
            mode: stream::Mode::Normal,
            snapped: false,
        }
    }
}

/// How long the host gets to draw one size before it is asked for the next.
const RESIZING: Duration = Duration::from_millis(250);

/// What the host was asked for last, and when.
#[derive(Default)]
pub struct Asked(Option<(Wanted, Instant)>);

impl Asked {
    /// Whether the host was asked for this size and may still draw it.
    #[cfg(windows)]
    pub fn is(&self, size: (i32, i32)) -> bool {
        self.0.is_some_and(|(asked, _)| asked.size == size)
    }

    /// The host wants the size that the desktop has now, so there is nothing to ask.
    #[cfg(windows)]
    pub fn agree(&mut self, wanted: Wanted) {
        self.0 = Some((wanted, Instant::now()));
    }

    /// The picture of a window has another size. If it had what the desktop wanted, the app
    /// has done that itself, and may keep it where the desktop leaves the size to it.
    #[cfg(not(windows))]
    pub fn follow(&self, wanted: &mut Wanted, old: (i32, i32), new: (i32, i32)) {
        let is_free = wanted.mode == stream::Mode::Normal && !wanted.snapped;
        if is_free && self.0.is_none() && wanted.size == old {
            wanted.size = new;
        }
    }

    /// Asks the host for the size that the desktop wants, one after the other. `now` is
    /// what it has. Returns when to ask again.
    pub fn ask(
        &mut self,
        id: u32,
        wanted: Wanted,
        now: ((i32, i32), stream::Mode),
        replies: &Out,
    ) -> Option<Duration> {
        let (size, mode) = now;
        // Without a size, the app chooses.
        if wanted.size.0 <= 0 || wanted.size.1 <= 0 {
            return None;
        }
        if wanted.size == size && wanted.mode == mode {
            self.0 = None;
            return None;
        }
        match self.0 {
            // An app may insist on another size.
            Some((asked, _)) if asked == wanted => None,
            Some((asked, at)) if asked.size != size && at.elapsed() < RESIZING => {
                Some(RESIZING.saturating_sub(at.elapsed()))
            }
            _ => {
                self.0 = Some((wanted, Instant::now()));
                replies.tell(&ToHost::Size(stream::Size {
                    window: id,
                    size: wanted.size,
                    mode: wanted.mode,
                    snapped: wanted.snapped,
                }));
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use stream::Mode;

    use super::*;

    #[test]
    fn the_host_draws_one_size_after_the_other() {
        let (to_host, asked_for) = mpsc::channel();
        let replies = Out::new(to_host);
        let mut asked = Asked::default();
        let wanted = |width| Wanted {
            size: (width, 100),
            ..Wanted::default()
        };
        let mut ask = |wanted, now| asked.ask(1, wanted, ((now, 100), Mode::Normal), &replies);
        assert_eq!(ask(wanted(0), 200), None);
        assert_eq!(ask(wanted(200), 200), None);
        assert!(asked_for.try_recv().is_err());
        assert_eq!(ask(wanted(210), 200), None);
        assert!(asked_for.try_recv().is_ok());
        // It is still drawing the last one.
        assert!(ask(wanted(220), 200).is_some());
        assert!(asked_for.try_recv().is_err());
        assert_eq!(ask(wanted(220), 210), None);
        assert!(asked_for.try_recv().is_ok());
        // It insists on another size.
        assert_eq!(ask(wanted(220), 215), None);
        assert!(asked_for.try_recv().is_err());
    }

    #[cfg(not(windows))]
    #[test]
    fn an_app_may_change_its_own_size_but_not_that_of_the_desktop() {
        let (to_host, _asked_for) = mpsc::channel();
        let replies = Out::new(to_host);
        let mut asked = Asked::default();
        let (old, new) = ((200, 100), (300, 100));
        let free = Wanted {
            size: old,
            ..Wanted::default()
        };
        let mut wanted = free;
        asked.follow(&mut wanted, old, new);
        assert_eq!(wanted.size, new);
        for mut fixed in [
            Wanted {
                snapped: true,
                ..free
            },
            Wanted {
                mode: Mode::Maximized,
                ..free
            },
        ] {
            asked.follow(&mut fixed, old, new);
            assert_eq!(fixed.size, old);
        }
        // The desktop has just asked for something, so this is only on the way there.
        let mut wanted = Wanted {
            size: (400, 100),
            ..free
        };
        asked.ask(1, wanted, (old, Mode::Normal), &replies);
        asked.follow(&mut wanted, old, new);
        assert_eq!(wanted.size, (400, 100));
    }
}
