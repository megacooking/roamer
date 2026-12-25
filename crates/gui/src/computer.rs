//! The page of another computer: its apps, and those that run.

use std::{collections::BTreeSet, rc::Rc, sync::Arc, time::Duration};

use gpui_kit::{
    component::{
        Disableable, IconName, WindowExt,
        button::{Button, ButtonVariants},
        h_flex,
        input::InputState,
        menu::{DropdownMenu, PopupMenu, PopupMenuItem},
        notification::Notification,
        v_flex,
    },
    prelude::*,
    *,
};
use roamer_core::client::{
    Client, ClientError,
    hosts::Host,
    logins::SavedLogin,
    viewer::{Backend, ViewError},
};
use roamer_protocol::message::{App as RemoteApp, AppId, Refusal, Session, SessionId};

use crate::{
    client::{MENU, Me, Offered},
    dialogs::{LoginForm, Then, confirm},
    look::{
        button, main_button, note, page, problem, quiet, row, search, section, sentence, title,
        waiting,
    },
    showing::{Showing, State},
    work,
};

const LOOK_AGAIN: Duration = Duration::from_secs(3);

pub struct Computer {
    me: Me,
    name: SharedString,
    host: Host,
    client: Option<Arc<Client>>,
    /// The last look at the host. `None` before the first one is done.
    offered: Option<Result<Offered, Trouble>>,
    starting: BTreeSet<AppId>,
    ending: BTreeSet<SessionId>,
    search: Entity<InputState>,
    on_forget: Then,
    /// Runs while the page is open.
    watching: Option<Task<()>>,
    _showing: Subscription,
    _search: Subscription,
}

/// Why a host cannot be used now, and what to do about it.
#[derive(Clone, PartialEq)]
struct Trouble {
    error: SharedString,
    advice: &'static str,
}

impl From<ClientError> for Trouble {
    fn from(error: ClientError) -> Self {
        let advice = match &error {
            ClientError::Refused(Refusal::NotPaired) => {
                "Its owner has removed this computer. Forget it here, and pair again with a \
                 new code."
            }
            ClientError::Resolve { .. }
            | ClientError::Unreachable { .. }
            | ClientError::Lost(_) => {
                "Roamer keeps trying. Check that the other computer is on and that its agent \
                 runs."
            }
            _ => "",
        };
        let error = error.to_string().into();
        Self { error, advice }
    }
}

impl Computer {
    pub fn new(
        me: Me,
        name: String,
        host: Host,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_forget: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search"));
        Self {
            me,
            name: name.into(),
            host,
            client: None,
            offered: None,
            starting: BTreeSet::new(),
            ending: BTreeSet::new(),
            on_forget: Rc::new(on_forget),
            watching: None,
            _showing: cx.observe(&Showing::global(cx), |_, _, cx| cx.notify()),
            _search: cx.observe(&search, |_, _, cx| cx.notify()),
            search,
        }
    }

    pub fn host(&self) -> &Host {
        &self.host
    }

    /// Looks at the host again and again, until [`Self::rest`].
    pub fn watch(&mut self, cx: &mut Context<Self>) {
        self.watching = Some(cx.spawn(async move |this, cx| {
            loop {
                let Ok(look) = this.update(cx, |this, _| this.look()) else {
                    return;
                };
                let looked = work::run(look).await;
                let kept = this.update(cx, |this, cx| this.keep(looked, cx));
                if kept.is_err() {
                    return;
                }
                cx.background_executor().timer(LOOK_AGAIN).await;
            }
        }));
    }

    /// Something has changed. Does nothing if the page has been left.
    fn look_now(&mut self, cx: &mut Context<Self>) {
        if self.watching.is_some() {
            self.watch(cx);
        }
    }

    pub fn rest(&mut self) {
        self.watching = None;
        self.client = None;
    }

    /// Uses the connection there is, and opens a new one if that is lost.
    fn look(
        &self,
    ) -> impl Future<Output = Result<(Arc<Client>, Offered), ClientError>> + Send + use<> {
        let (me, host, client) = (self.me.clone(), self.host.clone(), self.client.clone());
        let name = self.name.clone();
        async move {
            if let Some(client) = client {
                match me.offered(&name, &client).await {
                    Ok(offered) => return Ok((client, offered)),
                    Err(error @ ClientError::Refused(_)) => return Err(error),
                    Err(_) => {}
                }
            }
            let client = Arc::new(me.connect(&host).await?);
            let offered = me.offered(&name, &client).await?;
            Ok((client, offered))
        }
    }

    pub fn keep(
        &mut self,
        looked: Result<(Arc<Client>, Offered), ClientError>,
        cx: &mut Context<Self>,
    ) {
        let offered = match looked {
            Ok((client, offered)) => {
                self.client = Some(client);
                Ok(offered)
            }
            Err(error) => {
                self.client = None;
                Err(error.into())
            }
        };
        if self.offered.as_ref() != Some(&offered) {
            self.offered = Some(offered);
            cx.notify();
        }
    }

    fn launch(
        &mut self,
        app: RemoteApp,
        take_over: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone() else {
            return;
        };
        if !self.starting.insert(app.id.clone()) {
            return;
        }
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let id = app.id.clone();
            let launch = async move { client.launch(id, take_over).await };
            let launched = work::run(launch).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.starting.remove(&app.id);
                cx.notify();
                this.launched(app, launched, window, cx);
            });
        })
        .detach();
    }

    pub fn launched(
        &mut self,
        app: RemoteApp,
        launched: Result<Session, ClientError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match launched {
            Ok(session) => {
                self.look_now(cx);
                self.show(session, window, cx);
            }
            Err(ClientError::Refused(Refusal::HostInUse { user })) => {
                self.ask_to_take_over(app, &user, window, cx);
            }
            Err(error) => {
                let text = format!("{} did not start: {error}", app.name);
                window.push_notification(Notification::error(text).autohide(false), cx);
            }
        }
    }

    /// Adds an app to the menu of the desktop, or removes it.
    fn change_menu(
        &self,
        app: RemoteApp,
        wanted: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (me, host) = (self.me.clone(), self.name.clone());
        cx.spawn_in(window, async move |this, cx| {
            let name = wanted.then_some(app.name);
            let change = move || me.change_menu(&host, &app.id, name.as_deref());
            let changed = work::blocking(change).await;
            let _ = this.update_in(cx, |this, window, cx| match changed {
                Ok(()) => this.look_now(cx),
                Err(error) => {
                    let note = Notification::error(sentence(error));
                    window.push_notification(note.autohide(false), cx);
                }
            });
        })
        .detach();
    }

    fn ask_to_take_over(
        &self,
        app: RemoteApp,
        user: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let this = cx.entity();
        confirm(
            format!("{user} is signed in on {}", self.name),
            "Taking over interrupts them.",
            "Take over",
            window,
            cx,
            move |window, cx| {
                this.update(cx, |this, cx| this.launch(app.clone(), true, window, cx));
            },
        );
    }

    fn show(&mut self, session: Session, window: &mut Window, cx: &mut Context<Self>) {
        let ended = Showing::global(cx).update(cx, |showing, cx| {
            let (me, host) = (self.me.clone(), self.host.clone());
            showing.start(me, host, session.clone(), cx)
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Err(error)) = ended.await else { return };
            let _ = this.update_in(cx, |this, window, cx| {
                this.not_shown(session, error, window, cx);
            });
        })
        .detach();
    }

    pub fn not_shown(
        &mut self,
        session: Session,
        error: ViewError,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = &self.name;
        match error {
            ViewError::LoginNeeded { account } => {
                let reason = format!("{name} runs apps as this user, and needs the password.");
                self.ask_login(reason, Some(account), Some(session), window, cx);
            }
            // Never tried again without the user. Windows locks an account after a
            // few wrong passwords.
            ViewError::LoginRefused => {
                let reason = format!(
                    "{name} refused the user name or the password. Too many wrong ones \
                     lock the account."
                );
                self.ask_login(reason, None, Some(session), window, cx);
            }
            #[cfg(windows)]
            ViewError::NotInstalled => self.ask_to_install(session, window, cx),
            error => {
                let text = format!(
                    "{} is not shown: {error}. It keeps running on {name}.",
                    session.app.name
                );
                window.push_notification(Notification::error(text).autohide(false), cx);
            }
        }
    }

    /// Shows `then` once there is a login. Without an account, it suggests the one
    /// that is saved.
    fn ask_login(
        &self,
        reason: String,
        account: Option<String>,
        then: Option<Session>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let this = cx.entity();
        let host = self.host.fingerprint;
        let on_saved = move |window: &mut Window, cx: &mut App| {
            if let Some(session) = then.clone() {
                this.update(cx, |this, cx| this.show(session, window, cx));
            }
        };
        cx.spawn_in(window, async move |_, cx| {
            let account = match account {
                Some(account) => Some(account),
                None => {
                    let saved = work::run(SavedLogin::of(host).load()).await;
                    saved.ok().flatten().map(|login| login.user)
                }
            };
            let _ = cx.update(|window, cx| {
                LoginForm::open(host, reason, account, window, cx, on_saved);
            });
        })
        .detach();
    }

    #[cfg(windows)]
    fn ask_to_install(&self, session: Session, window: &mut Window, cx: &mut Context<Self>) {
        use roamer_core::client::freerdp::install;

        let this = cx.entity();
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let (this, session) = (this.clone(), session.clone());
            dialog
                .title(crate::look::dialog_title("Install FreeRDP?"))
                .description(
                    "FreeRDP draws the windows, and this version of Roamer needs it. The \
                     download from msys2.org has about 180 MB.",
                )
                .ok_text("Install")
                .show_cancel(true)
                .on_ok(move |_, window, cx| {
                    let session = session.clone();
                    window.push_notification("Installing FreeRDP. This takes a while.", cx);
                    this.update(cx, |_, cx| {
                        cx.spawn_in(window, async move |this, cx| {
                            let installed = work::run(install(|_, _| ())).await;
                            let _ = this.update_in(cx, |this, window, cx| match installed {
                                Ok(_) => this.show(session, window, cx),
                                Err(error) => {
                                    let note = Notification::error(sentence(error));
                                    window.push_notification(note.autohide(false), cx);
                                }
                            });
                        })
                        .detach();
                    });
                    true
                })
        });
    }

    fn ask_to_end(&self, session: &Session, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity();
        let id = session.id.clone();
        confirm(
            format!("End {}?", session.app.name),
            "Unsaved work in it is lost. To only close its windows here, choose Disconnect.",
            "End",
            window,
            cx,
            move |window, cx| this.update(cx, |this, cx| this.end(id.clone(), window, cx)),
        );
    }

    fn end(&mut self, id: SessionId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.ending.insert(id.clone());
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let session = id.clone();
            let ended = work::run(async move { client.close(session, true).await }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.ending.remove(&id);
                this.look_now(cx);
                cx.notify();
                match ended {
                    // The host may leave the connection to the viewer open.
                    Ok(()) => Showing::global(cx).update(cx, |showing, cx| {
                        showing.stop(this.host.fingerprint, &id, cx);
                    }),
                    Err(error) => {
                        let note = Notification::error(sentence(error));
                        window.push_notification(note.autohide(false), cx);
                    }
                }
            });
        })
        .detach();
    }

    fn ask_to_forget(&self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity();
        confirm(
            format!("Forget {}?", self.name),
            "You need a new code to pair again. The other computer trusts this one until \
             you also remove it there.",
            "Forget",
            window,
            cx,
            move |window, cx| {
                this.update(cx, |this, cx| {
                    let (me, name, host) = (this.me.clone(), this.name.clone(), this.host.clone());
                    let on_forget = this.on_forget.clone();
                    cx.spawn_in(window, async move |_, cx| {
                        let forget = async move { me.forget(&name, &host).await };
                        let forgotten = work::run(forget).await;
                        let _ = cx.update(|window, cx| match forgotten {
                            Ok(()) => on_forget(window, cx),
                            Err(error) => {
                                window.push_notification(Notification::error(sentence(error)), cx)
                            }
                        });
                    })
                    .detach();
                });
            },
        );
    }

    /// What draws the windows.
    fn add_backends(this: &Entity<Self>, menu: PopupMenu, cx: &App) -> PopupMenu {
        let chosen = this.read(cx).host.backend;
        let choices = [
            ("Automatic", None),
            ("Roamer", Some(Backend::Stream)),
            ("FreeRDP", Some(Backend::Rdp)),
        ];
        let menu = menu.label("Show apps with");
        let menu = choices.into_iter().fold(menu, |menu, (label, backend)| {
            let this = this.clone();
            let item = PopupMenuItem::new(label).checked(chosen == backend);
            menu.item(item.on_click(move |_, window, cx| {
                this.update(cx, |this, cx| this.set_backend(backend, window, cx));
            }))
        });
        menu.separator()
    }

    fn set_backend(
        &mut self,
        backend: Option<Backend>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut host = self.host.clone();
        host.backend = backend;
        match self.me.hosts.save(&self.name, host.clone()) {
            Ok(()) => self.host = host,
            Err(error) => window.push_notification(Notification::error(sentence(error)), cx),
        }
        cx.notify();
    }

    fn render_title(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity();
        let more = Button::new("more")
            .icon(IconName::Ellipsis)
            .ghost()
            .tooltip("More")
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, cx| {
                let (login, forget) = (this.clone(), this.clone());
                let menu = Self::add_backends(&this, menu, cx);
                menu.item(
                    PopupMenuItem::new("Windows sign-in…").on_click(move |_, window, cx| {
                        login.update(cx, |this, cx| {
                            let reason = format!("Only {} gets this password.", this.name);
                            this.ask_login(reason, None, None, window, cx);
                        });
                    }),
                )
                .item(
                    PopupMenuItem::new("Forget this computer…").on_click(move |_, window, cx| {
                        forget.update(cx, |this, cx| this.ask_to_forget(window, cx));
                    }),
                )
            });
        h_flex()
            .justify_between()
            .gap_4()
            .child(
                v_flex()
                    .min_w_0()
                    .child(title(self.name.clone()))
                    .child(quiet(cx).truncate().child(self.host.address.clone())),
            )
            .child(more)
    }

    fn render_session(&self, session: &Session, cx: &mut Context<Self>) -> impl IntoElement {
        let host = self.host.fingerprint;
        let id = &session.id;
        let state = Showing::global(cx).read(cx).state(host, id);
        let ending = self.ending.contains(id);
        let element = |what: &str| SharedString::from(format!("{what} {id}"));
        let detail = match state {
            State::Hidden => "Not shown here",
            State::Starting => "Connecting…",
            State::Visible => "Shown on this computer",
        };
        let show_or_hide = if state == State::Hidden {
            let session = session.clone();
            button(element("show"), "Show")
                .accessibility_label(format!("Show {}", session.app.name))
                .disabled(ending)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.show(session.clone(), window, cx);
                }))
        } else {
            let id = id.clone();
            button(element("disconnect"), "Disconnect")
                .accessibility_label(format!("Disconnect {}", session.app.name))
                .on_click(cx.listener(move |_, _, _, cx| {
                    Showing::global(cx).update(cx, |showing, cx| showing.stop(host, &id, cx));
                }))
        };
        let end = {
            let session = session.clone();
            button(element("end"), "End…")
                .accessibility_label(format!("End {}", session.app.name))
                .loading(ending)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.ask_to_end(&session, window, cx);
                }))
        };
        let buttons = h_flex().gap_2().child(show_or_hide).child(end);
        row(session.app.name.clone(), Some(detail.into()), buttons, cx)
    }

    fn render_app(
        &self,
        app: &RemoteApp,
        is_in_menu: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let id = SharedString::from(format!("launch {}", app.id));
        let launch = {
            let app = app.clone();
            button(id, "Launch")
                .accessibility_label(format!("Launch {}", app.name))
                .loading(self.starting.contains(&app.id))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.launch(app.clone(), false, window, cx);
                }))
        };
        let more = {
            let (this, app) = (cx.entity(), app.clone());
            Button::new(SharedString::from(format!("more {}", app.id)))
                .icon(IconName::Ellipsis)
                .ghost()
                .tooltip("More")
                .accessibility_label(format!("More for {}", app.name))
                .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                    let (this, app) = (this.clone(), app.clone());
                    let label = if is_in_menu {
                        format!("Remove from {MENU}")
                    } else {
                        format!("Add to {MENU}")
                    };
                    menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
                        this.update(cx, |this, cx| {
                            this.change_menu(app.clone(), !is_in_menu, window, cx);
                        });
                    }))
                })
        };
        let detail = is_in_menu.then(|| format!("In {MENU}").into());
        row(
            app.name.clone(),
            detail,
            h_flex().gap_2().child(more).child(launch),
            cx,
        )
    }

    fn render_offered(&self, offered: &Offered, cx: &mut Context<Self>) -> Div {
        let wanted = self.search.read(cx).value().trim().to_lowercase();
        let sessions = offered.sessions.iter();
        let sessions: Vec<_> = sessions
            .map(|session| self.render_session(session, cx).into_any_element())
            .collect();
        let matching = offered.apps.iter();
        let apps: Vec<_> = matching
            .filter(|app| app.name.to_lowercase().contains(&wanted))
            .map(|app| {
                let is_in_menu = offered.in_menu.contains(&app.id);
                self.render_app(app, is_in_menu, cx).into_any_element()
            })
            .collect();
        let no_app = if offered.apps.is_empty() {
            "This computer has not published any app. Its owner chooses them there."
        } else {
            "No app has this name."
        };

        v_flex()
            .gap_8()
            .when(!sessions.is_empty(), |this| {
                this.child(section("Running", div(), v_flex().children(sessions), cx))
            })
            .child(section(
                "Apps",
                search(&self.search),
                v_flex()
                    .when(apps.is_empty(), |this| this.child(note(no_app, cx)))
                    .children(apps),
                cx,
            ))
    }
}

impl Render for Computer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content =
            match &self.offered {
                None => waiting("Connecting…", cx),
                Some(Ok(offered)) => self.render_offered(offered, cx),
                Some(Err(trouble)) => v_flex()
                    .gap_4()
                    .child(problem(trouble.error.clone(), cx))
                    .child(quiet(cx).child(trouble.advice))
                    .child(h_flex().child(main_button("retry", "Try again").on_click(
                        cx.listener(|this, _, _, cx| {
                            this.offered = None;
                            this.watch(cx);
                            cx.notify();
                        }),
                    ))),
            };
        page(self.render_title(cx), content)
    }
}
