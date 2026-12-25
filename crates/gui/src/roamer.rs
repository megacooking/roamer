//! The window: the computers at the left, and the page of one of them.

use std::{collections::BTreeMap, path::PathBuf, rc::Rc};

use gpui_kit::{
    component::{
        ActiveTheme, IconName, Selectable, Sizable, WindowExt,
        button::{Button, ButtonVariants},
        h_flex,
        notification::Notification,
        v_flex,
    },
    prelude::*,
    *,
};
use roamer_protocol::message::AppId;

use crate::{
    agent,
    client::Me,
    computer::Computer,
    dialogs::PairForm,
    look::{self, CONTROL, main_button, note, problem, quiet, sentence, wordmark},
    setup::{Role, Setup},
    this_computer::ThisComputer,
};

pub struct Roamer {
    /// An error if the client's files cannot be used.
    me: Result<Me, SharedString>,
    this_computer: Entity<ThisComputer>,
    setup: Entity<Setup>,
    computers: BTreeMap<String, Entity<Computer>>,
    page: Page,
    _appearance: Subscription,
}

#[derive(Clone, PartialEq, Eq)]
enum Page {
    ThisComputer,
    /// With the role to begin with.
    Setup(Option<Role>),
    Computer(String),
}

impl Roamer {
    pub fn new(
        state: Option<PathBuf>,
        agent_state: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let weak = cx.weak_entity();
        let set_up = move |window: &mut Window, cx: &mut App| {
            let _ = weak.update(cx, |this, cx| {
                this.open(Page::Setup(Some(Role::Host)), window, cx);
            });
        };
        let weak = cx.weak_entity();
        let next = move |role, window: &mut Window, cx: &mut App| {
            let _ = weak.update(cx, |this, cx| match role {
                Role::Client => this.pair(window, cx),
                Role::Host => this.open(Page::ThisComputer, window, cx),
            });
        };
        let mut this = Self {
            me: Me::open(state).map_err(|error| format!("{error:#}").into()),
            this_computer: cx.new(|cx| ThisComputer::new(agent_state, set_up, window, cx)),
            setup: cx.new(|_| Setup::new(Rc::new(next))),
            computers: BTreeMap::new(),
            page: Page::ThisComputer,
            _appearance: cx.observe_window_appearance(window, |_, window, cx| {
                look::follow_system(window, cx);
            }),
        };
        this.find_computers(window, cx);
        let first = this.computers.keys().next().cloned();
        let page = match first {
            Some(name) => Page::Computer(name),
            None if agent::is_set_up() => Page::ThisComputer,
            None => Page::Setup(None),
        };
        this.open(page, window, cx);
        this
    }

    pub fn open_this_computer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open(Page::ThisComputer, window, cx);
    }

    /// Returns nothing if no paired host has this name.
    pub fn open_computer(
        &mut self,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<Computer>> {
        self.find_computers(window, cx);
        let computer = self.computers.get(&name)?.clone();
        self.open(Page::Computer(name), window, cx);
        Some(computer)
    }

    pub fn remove_shortcut(
        &self,
        host: &str,
        app: &AppId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Ok(me) = &self.me else { return };
        if let Err(error) = me.change_menu(host, app, None) {
            window.push_notification(Notification::error(sentence(error)), cx);
        }
    }

    /// Makes the pages fit the paired hosts.
    fn find_computers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(me) = self.me.clone() else { return };
        let hosts = match me.hosts.all() {
            Ok(hosts) => hosts,
            Err(error) => {
                self.me = Err(error.to_string().into());
                return;
            }
        };
        let this = cx.weak_entity();
        let mut before = std::mem::take(&mut self.computers);
        for (name, host) in hosts {
            let known = before.remove(&name);
            let known = known.filter(|computer| *computer.read(cx).host() == host);
            let computer = known.unwrap_or_else(|| {
                let (me, name, this) = (me.clone(), name.clone(), this.clone());
                cx.new(|cx| {
                    Computer::new(me, name, host, window, cx, move |window, cx| {
                        let _ = this.update(cx, |this, cx| {
                            this.open(Page::ThisComputer, window, cx);
                        });
                    })
                })
            });
            self.computers.insert(name, computer);
        }
        cx.notify();
    }

    /// Only the open page keeps looking at its computer.
    fn open(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        // The command `roamer` changes the same list.
        self.find_computers(window, cx);
        self.this_computer.update(cx, |page, _| page.rest());
        self.setup.update(cx, |page, _| page.rest());
        for computer in self.computers.values() {
            computer.update(cx, |page, _| page.rest());
        }
        match &page {
            Page::ThisComputer => self.this_computer.update(cx, ThisComputer::watch),
            Page::Setup(role) => {
                let role = *role;
                self.setup.update(cx, |page, cx| page.open(role, cx));
            }
            Page::Computer(name) => {
                if let Some(computer) = self.computers.get(name) {
                    computer.update(cx, Computer::watch);
                }
            }
        }
        self.page = page;
        cx.notify();
    }

    fn pair(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(me) = self.me.clone() else { return };
        let this = cx.weak_entity();
        PairForm::open(me, window, cx, move |name, window, cx| {
            let _ = this.update(cx, |this, cx| {
                this.open(Page::Computer(name), window, cx);
            });
        });
    }

    fn render_link(
        &self,
        id: &'static str,
        name: impl Into<SharedString>,
        page: Page,
        cx: &mut Context<Self>,
    ) -> Button {
        let name = name.into();
        Button::new(SharedString::from(format!("{id} {name}")))
            .ghost()
            .w_full()
            .font_weight(CONTROL)
            .accessibility_label(name.clone())
            .selected(match (&self.page, &page) {
                (Page::Setup(_), Page::Setup(_)) => true,
                (open, link) => open == link,
            })
            .child(div().flex_1().min_w_0().truncate().text_sm().child(name))
            .on_click(cx.listener(move |this, _, window, cx| this.open(page.clone(), window, cx)))
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let links: Vec<_> = self
            .computers
            .keys()
            .map(|name| {
                self.render_link("computer", name.clone(), Page::Computer(name.clone()), cx)
            })
            .collect();
        let pair = Button::new("add")
            .icon(IconName::Plus)
            .ghost()
            .small()
            .tooltip("Pair with a computer")
            .on_click(cx.listener(|this, _, window, cx| this.pair(window, cx)));
        let content = match &self.me {
            Err(error) => v_flex().px_2().py_4().child(problem(error.clone(), cx)),
            Ok(_) if links.is_empty() => v_flex()
                .px_2p5()
                .child(note("Use the apps of another computer from here.", cx))
                .child(
                    main_button("pair-first", "Pair with a computer")
                        .on_click(cx.listener(|this, _, window, cx| this.pair(window, cx))),
                ),
            Ok(_) => v_flex().gap_0p5().children(links),
        };
        let colors = cx.theme();
        v_flex()
            .w(px(232.))
            .h_full()
            .flex_shrink_0()
            .px_3()
            .bg(colors.sidebar)
            .text_color(colors.sidebar_foreground)
            .border_r_1()
            .border_color(colors.sidebar_border)
            .child(div().px_2p5().pt_5().pb_5().child(wordmark()))
            .child(self.render_link("here", "This computer", Page::ThisComputer, cx))
            .child(self.render_link("setup", "Set up Roamer", Page::Setup(None), cx))
            .child(
                h_flex()
                    .pl_2p5()
                    .pt_6()
                    .pb_1()
                    .justify_between()
                    .child(quiet(cx).font_weight(CONTROL).child("Other computers"))
                    .child(pair),
            )
            .child(
                div()
                    .id("computers")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .pb_4()
                    .child(content),
            )
    }
}

impl Render for Roamer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = match &self.page {
            Page::Computer(name) => self.computers.get(name).cloned().map(AnyView::from),
            Page::Setup(_) => Some(self.setup.clone().into()),
            Page::ThisComputer => None,
        };
        let page = page.unwrap_or_else(|| self.this_computer.clone().into());
        let colors = cx.theme();
        h_flex()
            .size_full()
            .items_start()
            .bg(colors.background)
            .text_color(colors.foreground)
            .child(self.render_sidebar(cx))
            .child(div().flex_1().h_full().min_w_0().child(page))
    }
}
