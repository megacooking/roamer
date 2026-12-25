//! The apps whose windows this program shows.
//!
//! They stay when the window of Roamer is closed. The program ends with the last.

use std::collections::HashMap;

use gpui_kit::{App, Context, Entity, Global, prelude::*};
use roamer_core::client::{hosts::Host, viewer::ViewError};
use roamer_protocol::{
    identity::Fingerprint,
    message::{Session, SessionId},
};
use tokio::sync::oneshot;

use crate::{client::Me, work};

#[derive(Default)]
pub struct Showing {
    sessions: HashMap<(Fingerprint, SessionId), Shown>,
    started: u64,
    /// The menu of the desktop has started this program for one app, which has not ended yet.
    pub is_launching: bool,
}

struct Shown {
    number: u64,
    visible: bool,
    /// Dropping it disconnects.
    _stop: oneshot::Sender<()>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Hidden,
    Starting,
    Visible,
}

struct Current(Entity<Showing>);
impl Global for Current {}

impl Showing {
    pub fn init(cx: &mut App) {
        let showing = cx.new(|_| Self::default());
        cx.set_global(Current(showing));
        cx.on_window_closed(|cx, _| Self::quit_if_unused(cx))
            .detach();
    }

    pub fn global(cx: &App) -> Entity<Self> {
        cx.global::<Current>().0.clone()
    }

    pub fn quit_if_unused(cx: &mut App) {
        let this = Self::global(cx).read(cx);
        if cx.windows().is_empty() && this.sessions.is_empty() && !this.is_launching {
            cx.quit();
        }
    }

    /// Whether the user still waits for the app from the menu.
    pub fn is_late(&self) -> bool {
        self.is_launching && !self.sessions.values().any(|shown| shown.visible)
    }

    pub fn state(&self, host: Fingerprint, session: &SessionId) -> State {
        match self.sessions.get(&(host, session.clone())) {
            None => State::Hidden,
            Some(Shown { visible: false, .. }) => State::Starting,
            Some(_) => State::Visible,
        }
    }

    /// Disconnects. The app keeps running on the host.
    pub fn stop(&mut self, host: Fingerprint, session: &SessionId, cx: &mut Context<Self>) {
        self.sessions.remove(&(host, session.clone()));
        cx.notify();
    }

    /// Shows a session, and returns how that ended. On a Windows host all apps
    /// share a session, so this starts over to show one more of them.
    pub fn start(
        &mut self,
        me: Me,
        host: Host,
        session: Session,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Result<(), ViewError>> {
        let key = (host.fingerprint, session.id.clone());
        self.started += 1;
        let number = self.started;
        let (stop, stopped) = oneshot::channel();
        let (on_shown, shown) = oneshot::channel();
        let (end, ended) = oneshot::channel();
        let new = Shown {
            number,
            visible: false,
            _stop: stop,
        };
        self.sessions.insert(key.clone(), new);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let show = work::run(async move { me.show(&host, &session, on_shown, stopped).await });
            let mark = async {
                if shown.await.is_ok() {
                    let _ = this.update(cx, |this, cx| {
                        if let Some(shown) = this.of(&key, number) {
                            shown.visible = true;
                            cx.notify();
                        }
                    });
                }
            };
            let (result, ()) = tokio::join!(show, mark);
            let _ = this.update(cx, |this, cx| {
                if this.of(&key, number).is_some() {
                    this.sessions.remove(&key);
                    cx.notify();
                }
            });
            // Nobody listens any more if the window has been closed.
            let _ = end.send(result);
            cx.update(Self::quit_if_unused);
        })
        .detach();
        ended
    }

    /// The session, unless it has been started again since.
    fn of(&mut self, key: &(Fingerprint, SessionId), number: u64) -> Option<&mut Shown> {
        let shown = self.sessions.get_mut(key);
        shown.filter(|shown| shown.number == number)
    }
}
