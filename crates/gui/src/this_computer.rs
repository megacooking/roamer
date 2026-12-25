//! The page of this computer: whether others can use it, who, and which apps.

use std::{collections::BTreeSet, path::PathBuf, rc::Rc, time::Duration};

use gpui_kit::{
    component::{
        ActiveTheme, Sizable, WindowExt,
        button::Button,
        h_flex,
        input::InputState,
        menu::{DropdownMenu, PopupMenuItem},
        notification::Notification,
        switch::Switch,
        v_flex,
    },
    prelude::*,
    *,
};
use roamer_core::agent::{
    backend::Encoder,
    store::{Client, Snapping},
};
use roamer_protocol::{
    computer_name,
    message::AppId,
    video::{COUNTS, Codec, Settings},
};

use crate::{
    agent::{self, Agent, Installed, Overview, Service},
    dialogs::{CodeView, Then, confirm},
    encoder_settings::{Changed, EncoderSettings},
    look::{
        button, main_button, note, page, problem, quiet, row, search, section, sentence, title,
        waiting,
    },
    work,
};

const LOOK_AGAIN: Duration = Duration::from_secs(3);
const ENCODER: &str = "Video encoder";
const SNAPPING: &str = "Who moves and snaps windows";

pub struct ThisComputer {
    state: Option<PathBuf>,
    agent: Option<Agent>,
    /// The last look at the agent. `None` before the first one is done.
    overview: Option<Result<Overview, SharedString>>,
    /// What can encode video here. `None` before all of them have been tried.
    encoders: Option<Result<Vec<Encoder>, SharedString>>,
    encoder_settings: Entity<EncoderSettings>,
    /// Whether they can be seen.
    shows_settings: bool,
    /// Tries the encoders. Done each time the page is opened, or the settings change.
    trying: Option<Task<()>>,
    /// The switches that have been flipped, until the next look.
    changing: BTreeSet<AppId>,
    /// How many changes are on their way. Nobody looks until they are stored.
    unfinished: usize,
    /// The service is being started or stopped.
    switching: bool,
    /// Opens the page that does it.
    set_up: Then,
    search: Entity<InputState>,
    /// Runs while the page is open.
    watching: Option<Task<()>>,
    _search: Subscription,
    _settings: Subscription,
}

impl ThisComputer {
    pub fn new(
        state: Option<PathBuf>,
        set_up: impl Fn(&mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search"));
        let encoder_settings = cx.new(|cx| EncoderSettings::new(window, cx));
        Self {
            state,
            agent: None,
            overview: None,
            encoders: None,
            _settings: cx.subscribe_in(
                &encoder_settings,
                window,
                |this, _, changed, window, cx| {
                    let Changed(settings) = changed;
                    this.set_encoder_settings(settings.clone(), window, cx);
                },
            ),
            encoder_settings,
            shows_settings: false,
            trying: None,
            changing: BTreeSet::new(),
            unfinished: 0,
            switching: false,
            set_up: Rc::new(set_up),
            watching: None,
            _search: cx.observe(&search, |_, _, cx| cx.notify()),
            search,
        }
    }

    /// Looks again and again, until [`Self::rest`]. The commands of the agent and
    /// other computers can change the same files.
    pub fn watch(&mut self, cx: &mut Context<Self>) {
        self.watching = Some(cx.spawn(async move |this, cx| {
            loop {
                let Ok((agent, state)) =
                    this.update(cx, |this, _| (this.agent.clone(), this.state.clone()))
                else {
                    return;
                };
                let looked = work::run(async move {
                    let agent = agent.map_or_else(|| Agent::open(state), Ok)?;
                    let overview = agent.look().await?;
                    anyhow::Ok((agent, overview))
                })
                .await;
                if this.update(cx, |this, cx| this.keep(looked, cx)).is_err() {
                    return;
                }
                cx.background_executor().timer(LOOK_AGAIN).await;
            }
        }));
    }

    pub fn rest(&mut self) {
        self.watching = None;
        self.trying = None;
    }

    fn keep(&mut self, looked: anyhow::Result<(Agent, Overview)>, cx: &mut Context<Self>) {
        let overview = match looked {
            Ok((agent, overview)) => {
                if let Some(Ok(old)) = &self.overview
                    && old.encoder_settings != overview.encoder_settings
                {
                    self.trying = None;
                }
                if self.trying.is_none() {
                    self.try_encoders(agent.clone(), cx);
                }
                self.agent = Some(agent);
                Ok(overview)
            }
            Err(error) => {
                self.agent = None;
                Err(format!("{error:#}").into())
            }
        };
        let waited = self.switching || !self.changing.is_empty();
        if waited || self.overview.as_ref() != Some(&overview) {
            self.switching = false;
            self.changing.clear();
            self.overview = Some(overview);
            cx.notify();
        }
    }

    fn try_encoders(&mut self, agent: Agent, cx: &mut Context<Self>) {
        self.trying = Some(cx.spawn(async move |this, cx| {
            let tried = work::run(async move { agent.encoders().await }).await;
            let _ = this.update(cx, |this, cx| {
                this.encoders = Some(tried.map_err(|error| format!("{error:#}").into()));
                cx.notify();
            });
        }));
    }

    /// Does something with the agent, and looks again.
    fn change(
        &mut self,
        change: impl Future<Output = anyhow::Result<()>> + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // An older look must not come in between.
        if self.watching.is_some() {
            self.watching = Some(Task::ready(()));
        }
        self.unfinished += 1;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let changed = work::run(change).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.unfinished -= 1;
                // Not if the page has been left.
                if this.unfinished == 0 && this.watching.is_some() {
                    this.watch(cx);
                }
                if let Err(error) = changed {
                    let note = Notification::error(sentence(format!("{error:#}")));
                    window.push_notification(note.autohide(false), cx);
                }
            });
        })
        .detach();
    }

    fn set_published(
        &mut self,
        app: AppId,
        published: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(agent) = self.agent.clone() else {
            return;
        };
        self.changing.insert(app.clone());
        let change = async move { agent.set_published(app, published).await };
        self.change(change, window, cx);
    }

    fn set_encoder(
        &mut self,
        encoder: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(agent) = self.agent.clone() {
            self.change(async move { agent.set_encoder(encoder) }, window, cx);
        }
    }

    fn set_encoder_settings(
        &mut self,
        settings: Settings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(agent) = self.agent.clone() {
            // Once they are stored, all encoders are tried with them.
            self.trying = None;
            if let Some(Ok(overview)) = &mut self.overview {
                overview.encoder_settings = settings.clone();
            }
            let change = async move { agent.set_encoder_settings(settings) };
            self.change(change, window, cx);
        }
    }

    fn set_snapping(&mut self, snapping: Snapping, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(agent) = self.agent.clone() {
            self.change(async move { agent.set_snapping(snapping) }, window, cx);
        }
    }

    fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.switching = true;
        self.change(agent::start(), window, cx);
    }

    fn ask_to_stop(&self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity();
        confirm(
            "Stop the agent?",
            "Apps that other computers run here end, and unsaved work in them is lost.",
            "Stop",
            window,
            cx,
            move |window, cx| {
                this.update(cx, |this, cx| {
                    this.switching = true;
                    this.change(agent::stop(), window, cx);
                });
            },
        );
    }

    fn ask_to_unpair(&self, client: &Client, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity();
        let client = client.clone();
        confirm(
            format!("Remove {}?", name_of(&client)),
            "It is disconnected at once, and needs a new code to come back. Its apps keep \
             running here.",
            "Remove",
            window,
            cx,
            move |window, cx| {
                let client = client.clone();
                this.update(cx, |this, cx| {
                    let Some(agent) = this.agent.clone() else {
                        return;
                    };
                    this.change(async move { agent.unpair(&client) }, window, cx);
                });
            },
        );
    }

    fn render_set_up(&self) -> Button {
        let set_up = self.set_up.clone();
        main_button("set-up", "Set up").on_click(move |_, window, cx| set_up(window, cx))
    }

    fn render_title(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let service = self.overview.as_ref().and_then(|o| o.as_ref().ok());
        let service = service.map(|overview| &overview.service);
        let (state, on) = match service {
            None => ("", false),
            Some(Service::Running) => ("Other computers can connect", true),
            Some(Service::Stopped) => ("The agent is stopped. Nobody can connect", false),
            Some(Service::NotInstalled) => ("Nobody can connect yet", false),
            Some(Service::Unknown(_)) => ("It is not known whether the agent runs", false),
        };
        let colors = cx.theme();
        let dot = div()
            .size_2()
            .border_1()
            .border_color(colors.muted_foreground)
            .when(on, |this| {
                this.bg(colors.foreground).border_color(colors.foreground)
            });
        let switch = match service {
            Some(Service::Running) => Some(
                button("stop", "Stop…")
                    .loading(self.switching)
                    .on_click(cx.listener(|this, _, window, cx| this.ask_to_stop(window, cx))),
            ),
            Some(Service::Stopped) => Some(
                main_button("start", "Start")
                    .loading(self.switching)
                    .on_click(cx.listener(|this, _, window, cx| this.start(window, cx))),
            ),
            Some(Service::NotInstalled) => Some(self.render_set_up()),
            _ => None,
        };
        let name = computer_name().unwrap_or_else(|| "This computer".to_owned());
        h_flex()
            .justify_between()
            .gap_4()
            .child(
                v_flex().min_w_0().child(title(name)).child(
                    h_flex()
                        .gap_2()
                        .h(px(18.))
                        .when(!state.is_empty(), |this| this.child(dot))
                        .child(quiet(cx).truncate().child(state)),
                ),
            )
            .children(switch)
    }

    fn render_client(&self, client: &Client, cx: &mut Context<Self>) -> impl IntoElement {
        let fingerprint = client.fingerprint.to_string();
        let remove = {
            let client = client.clone();
            let id = SharedString::from(format!("remove {fingerprint}"));
            button(id, "Remove…")
                .accessibility_label(format!("Remove {}", name_of(&client)))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.ask_to_unpair(&client, window, cx);
                }))
        };
        let short: String = fingerprint.chars().take(16).collect();
        let detail = format!("Fingerprint {short}…");
        row(name_of(client), Some(detail.into()), remove, cx)
    }

    fn render_app(&self, installed: &Installed, cx: &mut Context<Self>) -> impl IntoElement {
        let id = installed.app.id.clone();
        let flipped = self.changing.contains(&id);
        let switch = Switch::new(SharedString::from(format!("publish {id}")))
            .checked(installed.published != flipped)
            .accessibility_label(format!("Publish {}", installed.app.name))
            .on_change(cx.listener(move |this, published: &bool, window, cx| {
                this.set_published(id.clone(), *published, window, cx);
            }));
        let detail = (!installed.exists).then(|| "Published, but no longer installed".into());
        row(installed.app.name.clone(), detail, switch, cx)
    }

    fn render_encoder(&self, chosen: Option<&str>, cx: &mut Context<Self>) -> Div {
        let (picker, about) = match &self.encoders {
            // Windows has only one.
            Some(Ok(encoders)) if encoders.is_empty() => (None, note(what_for(&[]), cx)),
            None if cfg!(windows) => (None, note(what_for(&[]), cx)),
            None => (None, waiting("Trying the encoders…", cx)),
            Some(Err(error)) => (None, note(error.clone(), cx)),
            Some(Ok(encoders)) => {
                let (picker, about) = Self::render_encoders(encoders.clone(), chosen, cx);
                (Some(picker), note(about, cx))
            }
        };
        let shows = self.shows_settings;
        let label = if shows {
            "Hide the settings"
        } else {
            "Settings"
        };
        let settings = button("encoder-settings", label)
            .small()
            .on_click(cx.listener(|this, _, _, cx| {
                this.shows_settings = !this.shows_settings;
                cx.notify();
            }));
        let buttons = h_flex().gap_2().child(settings).children(picker);
        let content = v_flex()
            .child(about)
            .children(shows.then(|| self.encoder_settings.clone()));
        section(ENCODER, buttons, content, cx)
    }

    /// What to choose from, and what is good to know about it.
    fn render_encoders(
        encoders: Vec<Encoder>,
        chosen: Option<&str>,
        cx: &mut Context<Self>,
    ) -> (AnyElement, String) {
        let first = encoders.iter().find(|encoder| encoder.problem.is_none());
        let works = first.is_some();
        let first = first.or_else(|| encoders.iter().find(|encoder| encoder.only_settings));
        let first = first.map_or("none".to_owned(), |encoder| shown_name(&encoder.name));
        let mut problems = encoders.iter().filter_map(|encoder| {
            let problem = encoder.problem.as_ref()?;
            Some((encoder, shown_name(&encoder.name), problem))
        });
        let about = if works {
            let problem = problems.find(|(encoder, ..)| chosen == Some(&encoder.name));
            problem.map(|(encoder, name, problem)| {
                if encoder.only_settings {
                    format!("{name} does not take all settings, so those do not count: {problem}")
                } else {
                    format!("{name} does not work here, so {first} is used: {problem}")
                }
            })
        } else {
            // The CPU always works, so it is the settings.
            problems.next_back().map(|(.., problem)| {
                format!("No encoder takes all settings, so those do not count: {problem}")
            })
        };
        let used = encoders.iter().filter(|it| it.problem.is_none());
        let used = used
            .clone()
            .find(|it| chosen == Some(&it.name))
            .or(used.clone().next());
        let about = about.unwrap_or_else(|| what_for(used.map_or(&[], |it| &it.codecs)));
        let automatic = format!("Automatic ({first})");
        let label = chosen.map_or_else(|| automatic.clone(), shown_name);
        let chosen = chosen.map(str::to_owned);
        let this = cx.entity();
        let picker = button("encoder", label)
            .small()
            .dropdown_caret(true)
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                let item = |label: String, name: Option<String>| {
                    let this = this.clone();
                    PopupMenuItem::new(label).checked(chosen == name).on_click(
                        move |_, window, cx| {
                            let name = name.clone();
                            this.update(cx, |this, cx| this.set_encoder(name, window, cx));
                        },
                    )
                };
                let menu = menu.item(item(automatic.clone(), None));
                encoders.iter().fold(menu, |menu, encoder| {
                    let name = shown_name(&encoder.name);
                    let missing = encoder.problem.is_some() && !encoder.only_settings;
                    let ending = if missing { ", not available here" } else { "" };
                    let label = format!("{name}: {}{ending}", encoder.hardware);
                    menu.item(item(label, Some(encoder.name.clone())).disabled(missing))
                })
            });
        (picker.into_any_element(), about)
    }

    #[expect(clippy::unused_self, reason = "like the other sections")]
    fn render_snapping(&self, chosen: Snapping, cx: &mut Context<Self>) -> Div {
        let label = |snapping| match snapping {
            Snapping::Host => "Roamer",
            Snapping::Client => "The other computer's desktop",
        };
        let this = cx.entity();
        let picker = button("snapping", label(chosen))
            .small()
            .dropdown_caret(true)
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                [Snapping::Client, Snapping::Host]
                    .into_iter()
                    .fold(menu, |menu, snapping| {
                        let this = this.clone();
                        let item = PopupMenuItem::new(label(snapping)).checked(snapping == chosen);
                        menu.item(item.on_click(move |_, window, cx| {
                            this.update(cx, |this, cx| this.set_snapping(snapping, window, cx));
                        }))
                    })
            });
        let about = "When you drag a window of an app, or to an edge of the screen. Choose Roamer \
                     if the other computer's desktop does not snap windows. Roamer's own viewer \
                     always leaves it to the desktop if that uses Wayland. It counts for apps that \
                     start from now on.";
        section(SNAPPING, picker, note(about, cx), cx)
    }

    #[cfg(not(windows))]
    #[expect(clippy::unused_self, reason = "the other one uses it")]
    fn render_failure(&self, error: SharedString, cx: &mut Context<Self>) -> Div {
        problem(error, cx)
    }

    /// Without the rights of an administrator, nothing here can be seen.
    #[cfg(windows)]
    fn render_failure(&self, error: SharedString, cx: &mut Context<Self>) -> Div {
        let (about, action) = if agent::is_set_up() {
            let open = main_button("as-administrator", "Open as administrator");
            let open = open.on_click(cx.listener(|this, _, window, cx| {
                this.change(agent::open_as_administrator(), window, cx);
            }));
            let about = "Only an administrator can see and change what this PC shares.";
            (about, open)
        } else {
            let about = "Other computers can use the apps of this PC once it is set up.";
            (about, self.render_set_up())
        };
        let needs_rights = error.contains("administrator");
        v_flex()
            .gap_4()
            .when(!needs_rights, |this| this.child(problem(error, cx)))
            .child(quiet(cx).child(about))
            .child(h_flex().child(action))
    }

    fn render_overview(&self, overview: &Overview, cx: &mut Context<Self>) -> Div {
        let hint = match &overview.service {
            Service::NotInstalled => Some(SharedString::from(
                "Other computers can only connect while the agent runs. Roamer can set it up \
                 for you.",
            )),
            Service::Unknown(why) => Some(why.clone().into()),
            _ => None,
        };
        let clients: Vec<_> = overview
            .clients
            .iter()
            .map(|client| self.render_client(client, cx).into_any_element())
            .collect();
        let wanted = self.search.read(cx).value().trim().to_lowercase();
        let matching = overview.apps.iter();
        let apps: Vec<_> = matching
            .filter(|installed| installed.app.name.to_lowercase().contains(&wanted))
            .map(|installed| self.render_app(installed, cx).into_any_element())
            .collect();
        let published = overview.apps.iter().filter(|app| app.published).count();
        let agent = self.agent.clone();
        let pair =
            button("get-code", "Get a pairing code")
                .small()
                .on_click(move |_, window, cx| {
                    if let Some(agent) = agent.clone() {
                        CodeView::open(agent, window, cx);
                    }
                });

        let count = match published {
            0 => "None published".to_owned(),
            some => format!("{some} published"),
        };
        let account = overview.account.as_ref();
        v_flex()
            .gap_8()
            .when_some(hint, |this, hint| this.child(quiet(cx).child(hint)))
            .when(cfg!(windows), |this| {
                this.child(
                    quiet(cx).child(match account {
                        Some(account) => format!("Apps run as {account}."),
                        None => "No Windows account is chosen for the apps yet. Set up Roamer \
                             again to choose yours."
                            .to_owned(),
                    }),
                )
            })
            .child(section(
                "Computers that may connect",
                pair,
                v_flex()
                    .when(clients.is_empty(), |this| {
                        this.child(note("None yet. Pair one with a code.", cx))
                    })
                    .children(clients),
                cx,
            ))
            .child(self.render_encoder(overview.encoder.as_deref(), cx))
            .children(cfg!(not(windows)).then(|| self.render_snapping(overview.snapping, cx)))
            .child(section(
                "Apps they may start",
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .justify_end()
                    .gap_4()
                    .child(quiet(cx).flex_shrink_0().child(count))
                    .child(search(&self.search)),
                v_flex()
                    .when(apps.is_empty(), |this| {
                        this.child(note("No app has this name.", cx))
                    })
                    .children(apps),
                cx,
            ))
    }
}

/// `codecs` are those that the encoder has here.
fn what_for(codecs: &[Codec]) -> String {
    let newer = codecs.iter().filter(|it| **it != Codec::H264);
    let newer: Vec<_> = newer.map(|it| it.title()).collect();
    if newer.is_empty() {
        return format!("For the video of apps, which is H.264. {COUNTS}");
    }
    let newer = newer.join(" or ");
    format!(
        "For the video of apps, which is {newer} for clients that can show it, and H.264 for \
         the others. {COUNTS}"
    )
}

/// Most encoders are called by an abbreviation.
fn shown_name(encoder: &str) -> String {
    match encoder {
        "x264" => encoder.to_owned(),
        other => other.to_uppercase(),
    }
}

/// The client has chosen this itself, and it may be empty.
fn name_of(client: &Client) -> String {
    if client.name.trim().is_empty() {
        "A computer without a name".to_owned()
    } else {
        client.name.clone()
    }
}

impl Render for ThisComputer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(Ok(overview)) = &self.overview {
            let stored = &overview.encoder_settings;
            self.encoder_settings
                .update(cx, |settings, cx| settings.follow(stored, window, cx));
        }
        let content = match &self.overview {
            None => waiting("Looking at the agent…", cx),
            Some(Ok(overview)) => self.render_overview(overview, cx),
            Some(Err(error)) => self.render_failure(error.clone(), cx),
        };
        page(self.render_title(cx), content)
    }
}
