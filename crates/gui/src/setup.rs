//! The page that sets this computer up, for either side of Roamer.

use std::{rc::Rc, time::Duration};

use gpui_kit::{
    component::{
        ActiveTheme, Disableable, IconName, Sizable, button::ButtonVariants, clipboard::Clipboard,
        h_flex, v_flex,
    },
    prelude::*,
    *,
};
use roamer_setup::{State, Step};

use crate::{
    agent::{self, Choices},
    dialogs::confirm,
    look::{BODY, CONTROL, button, main_button, page, problem, quiet, title, waiting},
    work,
};

/// The user can also change something while this is open, for example install a package.
const LOOK_AGAIN: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Client,
    Host,
}

/// What comes after the setup of a role.
pub type Next = Rc<dyn Fn(Role, &mut Window, &mut App)>;

pub struct Setup {
    role: Option<Role>,
    /// How to show the apps of this computer.
    choices: Choices,
    /// The user has chosen something else than what is set up.
    has_new_choices: bool,
    steps: Option<Result<Vec<Step>, SharedString>>,
    is_working: bool,
    failure: Option<SharedString>,
    next: Next,
    /// Runs while the page is open.
    watching: Option<Task<()>>,
}

impl Setup {
    pub fn new(next: Next) -> Self {
        Self {
            role: None,
            choices: Choices::default(),
            has_new_choices: false,
            steps: None,
            is_working: false,
            failure: None,
            next,
            watching: None,
        }
    }

    pub fn open(&mut self, role: Option<Role>, cx: &mut Context<Self>) {
        self.role = role;
        self.choices = Choices::default();
        self.has_new_choices = false;
        self.steps = None;
        self.failure = None;
        self.watch(cx);
        cx.notify();
    }

    pub fn rest(&mut self) {
        self.watching = None;
    }

    pub fn watch(&mut self, cx: &mut Context<Self>) {
        let Some(role) = self.role else {
            self.watching = None;
            return;
        };
        self.watching = Some(cx.spawn(async move |this, cx| {
            loop {
                let Ok(choices) = this.update(cx, |this, _| this.choices.clone()) else {
                    return;
                };
                let looked = work::blocking(move || match role {
                    Role::Client => roamer_setup::steps(),
                    Role::Host => agent::setup_steps(&choices),
                });
                let looked = looked.await.map_err(|error| error.to_string().into());
                let kept = this.update(cx, |this, cx| {
                    if this.steps.as_ref() != Some(&looked) {
                        this.steps = Some(looked);
                        cx.notify();
                    }
                });
                if kept.is_err() {
                    return;
                }
                cx.background_executor().timer(LOOK_AGAIN).await;
            }
        }));
    }

    fn change(
        &mut self,
        change: impl Future<Output = std::io::Result<()>> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        if self.is_working {
            return;
        }
        self.is_working = true;
        self.failure = None;
        self.watching = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let changed = work::run(change).await;
            let _ = this.update(cx, |this, cx| {
                this.is_working = false;
                this.has_new_choices &= changed.is_err();
                this.failure = changed.err().map(|error| error.to_string().into());
                this.watch(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn set_up(&mut self, role: Role, cx: &mut Context<Self>) {
        let choices = self.choices.clone();
        self.change(
            async move {
                match role {
                    Role::Client => work::blocking(roamer_setup::set_up).await,
                    Role::Host => agent::set_up(choices).await,
                }
            },
            cx,
        );
    }

    fn ask_to_undo(&self, role: Role, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity();
        let (question, text, action) = match role {
            Role::Client => (
                "Remove Roamer from your account?",
                "The programs go away, and so do Roamer and the apps of other computers in \
                 your menu. This window stays open until you close it. The computers that you have paired with are still known if you \
                 install Roamer again.",
                "Remove",
            ),
            Role::Host => (
                "Stop sharing this computer?",
                "The agent goes away, together with its key, the paired computers and your \
                 choice of apps. Apps that other computers run here end, and unsaved work in \
                 them is lost.",
                "Stop sharing",
            ),
        };
        confirm(question, text, action, window, cx, move |_, cx| {
            this.update(cx, |this, cx| {
                let undo = async move {
                    match role {
                        Role::Client => work::blocking(roamer_setup::undo).await,
                        Role::Host => agent::undo_setup().await,
                    }
                };
                this.change(undo, cx);
            });
        });
    }

    // ---- Views ----

    fn render_roles(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let role = |id, role: Role, name: &'static str, about: &'static str| {
            let choose = main_button(id, "Set up")
                .accessibility_label(name)
                .on_click(cx.listener(move |this, _, _, cx| this.open(Some(role), cx)));
            h_flex()
                .w_full()
                .py_5()
                .gap_8()
                .justify_between()
                .border_b_1()
                .border_color(cx.theme().border)
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(div().font_weight(CONTROL).child(name))
                        .child(quiet(cx).child(about)),
                )
                .child(choose)
        };
        v_flex()
            .child(role(
                "use",
                Role::Client,
                "Use apps from another computer",
                "They run there, and their windows show here.",
            ))
            .child(role(
                "share",
                Role::Host,
                "Let others use apps of this computer",
                "You choose the apps, and the computers that may use them.",
            ))
            .child(quiet(cx).pt_5().child(
                "You can do both, one after the other. The other computer needs Roamer, too.",
            ))
    }

    fn render_step(&self, step: &Step, cx: &mut Context<Self>) -> impl IntoElement {
        let (mark, command) = match &step.state {
            State::Done => ("Done", None),
            State::Open => ("", None),
            State::Yours(command) => ("Missing", command.clone()),
            State::Optional(command) => ("Optional", command.clone()),
        };
        v_flex()
            .w_full()
            .py_4()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().border.opacity(0.6))
            .child(
                h_flex()
                    .justify_between()
                    .gap_4()
                    .child(div().text_sm().font_weight(CONTROL).child(step.name))
                    .child(quiet(cx).flex_shrink_0().child(mark)),
            )
            .child(quiet(cx).max_w(px(600.)).child(step.about.clone()))
            .when_some(command, |this, command| {
                this.child(
                    h_flex()
                        .mt_2()
                        .px_3()
                        .py_2()
                        .gap_4()
                        .justify_between()
                        .bg(cx.theme().muted)
                        .child(
                            div()
                                .min_w_0()
                                .text_size(px(13.))
                                .font_weight(BODY)
                                .child(command.clone()),
                        )
                        .child(
                            Clipboard::new(SharedString::from(format!("copy {}", step.name)))
                                .value(command)
                                .tooltip("Copy the command"),
                        ),
                )
            })
    }

    fn render_steps(&self, role: Role, steps: &[Step], cx: &mut Context<Self>) -> Div {
        // Without all programs, there is nothing to copy.
        let is_whole = steps
            .first()
            .is_none_or(|step| !matches!(step.state, State::Yours(None)));
        let is_done = !self.has_new_choices && steps.iter().all(|step| step.state != State::Open);
        let is_missing = steps.iter().any(Step::is_missing);
        let is_there = steps.first().is_some_and(|step| step.state == State::Done);
        let next = self.next.clone();
        let go_on = match role {
            Role::Client => "Pair with a computer",
            Role::Host => "Choose apps and pair",
        };
        let action = if is_done && is_whole {
            let go_on = if is_missing {
                button("next", go_on)
            } else {
                main_button("next", go_on)
            };
            Some(go_on.on_click(move |_, window, cx| next(role, window, cx)))
        } else {
            is_whole.then(|| {
                main_button("set-up-now", "Set up")
                    .loading(self.is_working)
                    .disabled(role == Role::Host && !self.choices.are_enough())
                    .on_click(cx.listener(move |this, _, _, cx| this.set_up(role, cx)))
            })
        };
        let undo = is_there.then(|| {
            button("undo", "Undo…")
                .loading(self.is_working)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.ask_to_undo(role, window, cx);
                }))
        });
        let explained = match role {
            Role::Host if cfg!(windows) && !is_done => {
                "Windows asks you once whether Roamer may change this PC."
            }
            _ if !is_done => "This changes nothing outside of your account.",
            _ => "",
        };
        let rows: Vec<_> = steps
            .iter()
            .map(|step| self.render_step(step, cx).into_any_element())
            .collect();
        v_flex()
            .gap_5()
            .child(
                v_flex()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .children(rows),
            )
            .children(self.failure.clone().map(|failure| problem(failure, cx)))
            .child(
                h_flex()
                    .gap_3()
                    .children(action)
                    .children(undo)
                    .when(!explained.is_empty(), |this| {
                        this.child(quiet(cx).child(explained))
                    }),
            )
    }

    /// Only Windows has more than one way.
    #[cfg(windows)]
    fn render_choices(&self, cx: &mut Context<Self>) -> impl IntoElement {
        use gpui_kit::component::switch::Switch;

        let choice = |id: &'static str,
                      name: &'static str,
                      about: &'static str,
                      is_on: bool,
                      can_change: bool,
                      set: fn(&mut Choices, bool)| {
            let switch = Switch::new(id)
                .checked(is_on)
                .disabled(!can_change)
                .accessibility_label(name)
                .on_change(cx.listener(move |this, on: &bool, _, cx| {
                    set(&mut this.choices, *on);
                    this.has_new_choices = true;
                    this.watch(cx);
                    cx.notify();
                }));
            h_flex()
                .w_full()
                .py_4()
                .gap_8()
                .items_start()
                .justify_between()
                .border_b_1()
                .border_color(cx.theme().border.opacity(0.6))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(div().text_sm().font_weight(CONTROL).child(name))
                        .child(quiet(cx).max_w(px(600.)).child(about)),
                )
                .child(switch)
        };
        let has_rdp = agent::has_remote_desktop();
        v_flex()
            .child(
                div()
                    .font_weight(CONTROL)
                    .pb_2()
                    .child("How to show the apps"),
            )
            .child(choice(
                "with-password",
                "With Remote Desktop",
                if has_rdp {
                    "The other computer signs in with your Windows password. It works when \
                     nobody is signed in here, but nobody can work at this PC meanwhile."
                } else {
                    "This edition of Windows does not have it. Only Windows Pro does."
                },
                self.choices.remote_desktop,
                has_rdp,
                |choices, on| choices.remote_desktop = on,
            ))
            .child(choice(
                "without-password",
                "Without a password",
                "Paired computers can see and control the apps that you choose, without your \
                 Windows password. That includes windows of these apps that you have opened \
                 here yourself. It only works while you are signed in here and the screen is \
                 unlocked. The apps also show on this screen. This is new, and has not been \
                 tried on real PCs yet.",
                self.choices.stream,
                true,
                |choices, on| choices.stream = on,
            ))
    }

    #[cfg(not(windows))]
    #[expect(clippy::unused_self, reason = "the other one uses it")]
    fn render_choices(&self, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

impl Render for Setup {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(role) = self.role else {
            let heading = title("What do you want to do?");
            return page(heading, self.render_roles(cx)).into_any_element();
        };
        let back = button("back", "")
            .icon(IconName::ArrowLeft)
            .ghost()
            .small()
            .accessibility_label("Back")
            .on_click(cx.listener(|this, _, _, cx| this.open(None, cx)));
        let heading = h_flex().gap_2().child(back).child(title(match role {
            Role::Client => "Use apps from another computer",
            Role::Host => "Let others use apps of this computer",
        }));
        let steps = match &self.steps {
            None => waiting("Looking at this computer…", cx),
            Some(Err(error)) => problem(error.clone(), cx),
            Some(Ok(steps)) => self.render_steps(role, steps, cx),
        };
        let content = v_flex()
            .gap_6()
            .when(role == Role::Host && cfg!(windows), |this| {
                this.child(self.render_choices(cx))
            })
            .child(steps);
        page(heading, content).into_any_element()
    }
}
