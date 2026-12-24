//! Questions, and the forms that answer them.

use std::{cell::Cell, rc::Rc, sync::Arc, time::Duration};

use gpui_kit::{
    component::{
        ActiveTheme, WindowExt,
        button::ButtonVariant,
        clipboard::Clipboard,
        dialog::{DialogButtonProps, DialogDescription, DialogFooter},
        h_flex,
        input::{Input, InputState},
        v_flex,
    },
    prelude::*,
    *,
};
use roamer_core::client::logins::{Login, SavedLogin};
use roamer_protocol::identity::Fingerprint;

use crate::{
    agent::{self, Agent, Pairing, ShownCode},
    client::Me,
    look::{button, dialog_title, field, main_button, problem, quiet},
    work,
};

/// What to do once a question has been answered.
pub type Then = Rc<dyn Fn(&mut Window, &mut App)>;
type OnPaired = Rc<dyn Fn(String, &mut Window, &mut App)>;

/// Asks before something that cannot be undone.
pub fn confirm(
    title: impl Into<SharedString>,
    text: impl Into<SharedString>,
    action: &'static str,
    window: &mut Window,
    cx: &mut App,
    on_confirm: impl Fn(&mut Window, &mut App) + 'static,
) {
    let (title, text) = (title.into(), text.into());
    let on_confirm = Rc::new(on_confirm);
    window.open_alert_dialog(cx, move |dialog, _, _| {
        let on_confirm = on_confirm.clone();
        dialog
            .title(dialog_title(title.clone()))
            .description(DialogDescription::new().child(text.clone()))
            .button_props(
                DialogButtonProps::default()
                    .ok_text(action)
                    .ok_variant(ButtonVariant::Danger)
                    .show_cancel(true),
            )
            .on_ok(move |_, window, cx| {
                on_confirm(window, cx);
                true
            })
    });
}

/// A form in a dialog. Enter does the same as its main button.
trait Form: Render {
    const TITLE: &'static str;
    fn first(&self) -> Entity<InputState>;
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>);
}

fn open_form<F: Form>(form: Entity<F>, window: &mut Window, cx: &mut App) {
    let first = form.read(cx).first();
    let focus_once = Cell::new(true);
    window.open_dialog(cx, move |dialog, window, cx| {
        if focus_once.replace(false) {
            first.focus_handle(cx).focus(window, cx);
        }
        let submit = form.clone();
        dialog
            .title(dialog_title(F::TITLE))
            .w(px(420.))
            .overlay_closable(false)
            .child(form.clone())
            .on_ok(move |_, window, cx| {
                submit.update(cx, |form, cx| form.submit(window, cx));
                false
            })
    });
}

fn footer(main: impl IntoElement) -> DialogFooter {
    let cancel = button("cancel", "Cancel").on_click(|_, window, cx| window.close_dialog(cx));
    DialogFooter::new().pt_2().child(cancel).child(main)
}

/// Pairs with a host. `on_paired` gets its name.
pub struct PairForm {
    me: Me,
    address: Entity<InputState>,
    code: Entity<InputState>,
    name: Entity<InputState>,
    problem: Option<SharedString>,
    working: bool,
    on_paired: OnPaired,
}

impl PairForm {
    pub fn open(
        me: Me,
        window: &mut Window,
        cx: &mut App,
        on_paired: impl Fn(String, &mut Window, &mut App) + 'static,
    ) {
        let mut input = |placeholder: &'static str, cx: &mut App| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let form = Self {
            me,
            address: input("192.168.1.20", cx),
            code: input("7KQ2-M9XD", cx),
            name: input("Its own name", cx),
            problem: None,
            working: false,
            on_paired: Rc::new(on_paired),
        };
        open_form(cx.new(|_| form), window, cx);
    }
}

impl Form for PairForm {
    const TITLE: &'static str = "Pair with a computer";

    fn first(&self) -> Entity<InputState> {
        self.address.clone()
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.working {
            return;
        }
        self.working = true;
        self.problem = None;
        cx.notify();
        let me = self.me.clone();
        let [address, code, name] =
            [&self.address, &self.code, &self.name].map(|input| input.read(cx).value());
        cx.spawn_in(window, async move |this, cx| {
            let pair = async move { me.pair(&address, &code, &name).await };
            let paired = work::run(pair).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.working = false;
                match paired {
                    Ok(name) => {
                        window.close_dialog(cx);
                        let on_paired = this.on_paired.clone();
                        window.defer(cx, move |window, cx| on_paired(name, window, cx));
                    }
                    Err(error) => this.problem = Some(format!("{error:#}").into()),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for PairForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let steps = "On the other computer, open Roamer, choose \"This computer\" and get a \
                     pairing code. Or run there: roamer-agent pair";
        let pair = main_button("pair", "Pair")
            .loading(self.working)
            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)));
        v_flex()
            .gap_4()
            .child(quiet(cx).child(steps))
            .child(field(
                "Address",
                Input::new(&self.address)
                    .id("address")
                    .aria_label("Address"),
                "",
                cx,
            ))
            .child(field(
                "Pairing code",
                Input::new(&self.code).id("code").aria_label("Pairing code"),
                "",
                cx,
            ))
            .child(field(
                "Name here (optional)",
                Input::new(&self.name).id("name").aria_label("Name here"),
                "",
                cx,
            ))
            .when_some(self.problem.clone(), |this, text| {
                this.child(problem(text, cx))
            })
            .child(footer(pair))
    }
}

/// Saves the login of a Windows host in the system's keychain.
pub struct LoginForm {
    host: Fingerprint,
    reason: SharedString,
    user: Entity<InputState>,
    password: Entity<InputState>,
    problem: Option<SharedString>,
    working: bool,
    on_saved: Then,
}

impl LoginForm {
    pub fn open(
        host: Fingerprint,
        reason: impl Into<SharedString>,
        account: Option<String>,
        window: &mut Window,
        cx: &mut App,
        on_saved: impl Fn(&mut Window, &mut App) + 'static,
    ) {
        let user = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("COMPUTER\\name")
                .default_value(account.unwrap_or_default())
        });
        let password = cx.new(|cx| InputState::new(window, cx).masked(true));
        let form = Self {
            host,
            reason: reason.into(),
            user,
            password,
            problem: None,
            working: false,
            on_saved: Rc::new(on_saved),
        };
        open_form(cx.new(|_| form), window, cx);
    }
}

impl Form for LoginForm {
    const TITLE: &'static str = "Sign in to Windows";

    fn first(&self) -> Entity<InputState> {
        self.password.clone()
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.working {
            return;
        }
        self.working = true;
        self.problem = None;
        cx.notify();
        let saved = SavedLogin::of(self.host);
        let login = Login {
            user: self.user.read(cx).value().trim().to_owned(),
            password: self.password.read(cx).value().to_string(),
        };
        cx.spawn_in(window, async move |this, cx| {
            let result = work::run(async move { saved.save(&login).await }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.working = false;
                match result {
                    Ok(()) => {
                        window.close_dialog(cx);
                        let on_saved = this.on_saved.clone();
                        window.defer(cx, move |window, cx| on_saved(window, cx));
                    }
                    Err(error) => this.problem = Some(error.to_string().into()),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for LoginForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let save = main_button("save", "Save")
            .loading(self.working)
            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)));
        v_flex()
            .gap_4()
            .child(quiet(cx).child(self.reason.clone()))
            .child(field(
                "User name",
                Input::new(&self.user).id("user").aria_label("User name"),
                "",
                cx,
            ))
            .child(field(
                "Password",
                Input::new(&self.password)
                    .id("password")
                    .aria_label("Password"),
                "Not the PIN. Roamer keeps it in this computer's keychain.",
                cx,
            ))
            .when_some(self.problem.clone(), |this, text| {
                this.child(problem(text, cx))
            })
            .child(footer(save))
    }
}

/// Shows a pairing code of this computer, and what becomes of it.
pub struct CodeView {
    agent: Agent,
    code: Result<ShownCode, SharedString>,
    pairing: Pairing,
    address: Option<String>,
    _watching: Task<()>,
}

impl CodeView {
    pub fn open(agent: Agent, window: &mut Window, cx: &mut App) {
        let view = cx.new(|cx| Self {
            code: new_code(&agent),
            pairing: Pairing::Waiting,
            address: agent::local_address(),
            _watching: Self::watch(cx),
            agent,
        });
        window.open_dialog(cx, move |dialog, _, _| {
            dialog
                .title(dialog_title("Let another computer in"))
                .w(px(420.))
                .overlay_closable(false)
                .child(view.clone())
        });
    }

    fn watch(cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let checked = this.update(cx, |this, cx| {
                    let Ok(code) = &this.code else { return };
                    // Once used, a code stays used. The file may be about a newer one.
                    if this.pairing != Pairing::Waiting {
                        return;
                    }
                    if let Ok(pairing) = this.agent.pairing(code)
                        && pairing != this.pairing
                    {
                        this.pairing = pairing;
                        cx.notify();
                    }
                });
                if checked.is_err() {
                    return;
                }
            }
        })
    }
}

fn new_code(agent: &Agent) -> Result<ShownCode, SharedString> {
    let code = agent.offer_pairing();
    code.map_err(|error| format!("{error:#}").into())
}

impl Render for CodeView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dead = self.code.is_err() || self.pairing == Pairing::Over;
        let done = if dead {
            button("done", "Done")
        } else {
            main_button("done", "Done")
        };
        let done = done.on_click(|_, window, cx| window.close_dialog(cx));
        let again = main_button("new-code", "New code").on_click(cx.listener(|this, _, _, cx| {
            this.code = new_code(&this.agent);
            this.pairing = Pairing::Waiting;
            cx.notify();
        }));
        let address = match &self.address {
            Some(address) => format!("Its address is {address}, if both are on the same network."),
            None => "This computer is not on a network now.".to_owned(),
        };
        let slashed_zero = FontFeatures(Arc::new(vec![("zero".to_owned(), 1)]));
        let content = match (&self.code, self.pairing) {
            (Err(error), _) => problem(error.clone(), cx),
            (_, Pairing::Paired) => div()
                .text_sm()
                .child("Paired. The other computer can now start the apps you publish."),
            (_, Pairing::Over) => div()
                .text_sm()
                .child("This code no longer works. It lasts 5 minutes and 3 attempts."),
            (Ok(shown), Pairing::Waiting) => v_flex()
                .gap_4()
                .child(quiet(cx).child(
                    "Type this code on the other computer. It works once, for 5 minutes \
                     and 3 attempts.",
                ))
                .child(
                    h_flex()
                        .justify_between()
                        .px_4()
                        .h_20()
                        .bg(cx.theme().muted)
                        .child(
                            div()
                                .id("pairing-code")
                                .role(Role::Label)
                                .aria_label(shown.code.clone())
                                .test_support()
                                .font_weight(crate::look::HEADING)
                                .text_size(px(34.))
                                .font_features(slashed_zero.clone())
                                .child(shown.code.clone()),
                        )
                        .child(
                            Clipboard::new("copy-code")
                                .value(shown.code.clone())
                                .tooltip("Copy"),
                        ),
                )
                .child(quiet(cx).child(address)),
        };

        v_flex().gap_4().child(content).child(
            DialogFooter::new()
                .pt_2()
                .child(done)
                .when(dead, |this| this.child(again)),
        )
    }
}
