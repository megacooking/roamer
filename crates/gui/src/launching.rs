//! Opens one app for its entry in the menu of the desktop.
//!
//! If all goes well, only the app shows. If it takes a while, a small window says so. Only
//! if the user has to know or to do something, the whole window of Roamer opens.
#![expect(
    clippy::result_large_err,
    reason = "there is one error for each start of the program"
)]

use std::{
    fs::File,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui_kit::{
    component::{ActiveTheme, h_flex, v_flex},
    prelude::*,
    *,
};
use roamer_core::client::{Client, ClientError, hosts::Host, viewer::ViewError};
use roamer_protocol::message::{App as RemoteApp, AppId, Session};

use crate::{
    client::{MENU, Me, Offered},
    dialogs::confirm,
    look::{self, button, waiting},
    open_roamer,
    roamer::Roamer,
    showing::Showing,
    work,
};

/// Most apps show earlier than this. Then a window that comes and goes would only be in the way.
const PATIENCE: Duration = Duration::from_secs(3);
/// An app that still has sent almost nothing by then works, but shows little.
const LONGEST: Duration = Duration::from_secs(10);

const LOOK_AGAIN: Duration = Duration::from_millis(50);

/// Why the app does not show, with what the window of Roamer needs to go on from there.
enum Stopped {
    /// The files of this computer cannot be read, and the window says so itself.
    Files,
    /// The entry in the menu will never work again. Says why.
    Gone(String),
    /// The page of the host says what to do.
    Host(ClientError),
    App {
        looked: (Arc<Client>, Offered),
        app: RemoteApp,
        error: ClientError,
    },
    View(Session, ViewError),
}

pub fn open(name: String, app: AppId, cx: &mut App) {
    Showing::global(cx).update(cx, |showing, _| showing.is_launching = true);
    say_what_takes_so_long(name.clone(), cx).detach();
    cx.spawn(async move |cx| {
        let stopped = show(&name, &app, cx).await;
        if let Err(stopped) = stopped {
            go_on(name, app, stopped, cx).await;
        }
        cx.update(|cx| {
            Showing::global(cx).update(cx, |showing, cx| {
                showing.is_launching = false;
                cx.notify();
            });
            Showing::quit_if_unused(cx);
        });
    })
    .detach();
}

fn is_late(cx: &mut AsyncApp) -> bool {
    cx.update(|cx| Showing::global(cx).read(cx).is_late())
}

/// Returns once the app does not show any more.
async fn show(name: &str, app: &AppId, cx: &mut AsyncApp) -> Result<(), Stopped> {
    let me = Me::open(None).map_err(|_| Stopped::Files)?;
    let host = me.hosts.get(name).map_err(|_| Stopped::Files)?;
    let host =
        host.ok_or_else(|| Stopped::Gone(format!("This computer is not paired with \"{name}\".")))?;
    let launch = launch(me.clone(), name.to_owned(), host.clone(), app.clone());
    let (session, guard) = work::run(launch).await?;
    cx.spawn(async move |cx| {
        let started = Instant::now();
        while started.elapsed() < LONGEST && is_late(cx) {
            cx.background_executor().timer(LOOK_AGAIN).await;
        }
        drop(guard);
    })
    .detach();
    let ended = cx.update(|cx| {
        Showing::global(cx).update(cx, |showing, cx| {
            showing.start(me, host, session.clone(), cx)
        })
    });
    match ended.await {
        Ok(Err(error)) => Err(Stopped::View(session, error)),
        _ => Ok(()),
    }
}

/// An app that runs already comes back, with all that is open in it. In the menu, nobody
/// sees that it was left running.
///
/// The file is for somebody who clicks twice. The second program waits until the first one
/// shows the app or drops it, and then takes the app over. It is only against a second start,
/// so the app also opens without it.
async fn launch(
    me: Me,
    name: String,
    host: Host,
    app: AppId,
) -> Result<(Session, Option<File>), Stopped> {
    let client = Arc::new(me.connect(&host).await.map_err(Stopped::Host)?);
    let hosts = me.hosts.clone();
    let guard = work::blocking(move || hosts.launching().ok()).await;
    let offered = me.offered(&name, &client).await.map_err(Stopped::Host)?;
    let Some(app) = offered.apps.iter().find(|known| known.id == app).cloned() else {
        return Err(Stopped::Gone(format!(
            "{name} does not share this app any more."
        )));
    };
    if let Some(session) = offered.running(&app) {
        return Ok((session.clone(), guard));
    }
    match client.launch(app.id.clone(), false).await {
        Err(error) => {
            let looked = (client, offered);
            Err(Stopped::App { looked, app, error })
        }
        Ok(session) => Ok((session, guard)),
    }
}

async fn go_on(name: String, app: AppId, stopped: Stopped, cx: &mut AsyncApp) {
    let opened = cx.update(|cx| open_roamer(None, None, cx)).await;
    let (window, roamer) = match opened {
        Ok(opened) => opened,
        Err(error) => return eprintln!("roamer-gui: could not open a window: {error:#}"),
    };
    let _ = window.update(cx, |_, window, cx| {
        let page = roamer.update(cx, |roamer, cx| {
            roamer.open_computer(name.clone(), window, cx)
        });
        match (stopped, page) {
            (Stopped::Gone(reason), _) => ask_to_remove(&roamer, name, app, reason, window, cx),
            (Stopped::Host(error), Some(page)) => {
                page.update(cx, |page, cx| page.keep(Err(error), cx));
            }
            (Stopped::App { looked, app, error }, Some(page)) => page.update(cx, |page, cx| {
                page.keep(Ok(looked), cx);
                page.launched(app, Err(error), window, cx);
            }),
            (Stopped::View(session, error), Some(page)) => {
                page.update(cx, |page, cx| page.not_shown(session, error, window, cx));
            }
            // Or somebody has just forgotten the host. The window shows what is left.
            (Stopped::Files, _) | (_, None) => {}
        }
    });
}

fn ask_to_remove(
    roamer: &Entity<Roamer>,
    name: String,
    app: AppId,
    reason: String,
    window: &mut Window,
    cx: &mut App,
) {
    let roamer = roamer.clone();
    confirm(
        "This app cannot open",
        format!("{reason} You can remove it from {MENU}."),
        "Remove",
        window,
        cx,
        move |window, cx| {
            roamer.update(cx, |roamer, cx| {
                roamer.remove_shortcut(&name, &app, window, cx)
            });
        },
    );
}

// ---- The small window ----

fn say_what_takes_so_long(name: String, cx: &App) -> Task<()> {
    cx.spawn(async move |cx| {
        cx.background_executor().timer(PATIENCE).await;
        if !is_late(cx) {
            return;
        }
        let opened = cx.update(|cx| {
            let bounds = Bounds::centered(None, size(px(380.), px(132.)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                is_resizable: false,
                ..crate::window_options()
            };
            gpui_kit::open_window(options, cx, move |window, cx| {
                look::follow_system(window, cx);
                window.on_window_should_close(cx, |_, cx| {
                    cx.quit();
                    true
                });
                cx.new(|_| Opening { name })
            })
        });
        // Without it, the user waits a little longer for the app or for an error.
        let Ok((window, _)) = opened.await else {
            return;
        };
        while is_late(cx) {
            cx.background_executor().timer(LOOK_AGAIN).await;
        }
        let _ = window.update(cx, |_, window, _| window.remove_window());
    })
}

struct Opening {
    name: String,
}

impl Render for Opening {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme();
        v_flex()
            .size_full()
            .overflow_hidden()
            .px_5()
            .py_3()
            .justify_between()
            .bg(colors.background)
            .text_color(colors.foreground)
            .child(waiting(format!("Opening an app of {}…", self.name), cx))
            .child(
                h_flex()
                    .justify_end()
                    .child(button("cancel", "Cancel").on_click(|_, _, cx| cx.quit())),
            )
    }
}
