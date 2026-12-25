//! How the encoder works: a line for each setting that there is.

use std::{collections::BTreeMap, time::Duration};

use gpui_kit::{
    component::{
        Disableable, Sizable,
        button::Button,
        h_flex,
        input::{Input, InputEvent, InputState},
        menu::{DropdownMenu, PopupMenuItem},
        v_flex,
    },
    prelude::*,
    *,
};
use roamer_protocol::video::{self, Kind, Setting, Settings};

use crate::look::{button, choice, problem};

/// Somebody who types is not done with each letter.
const TYPING: Duration = Duration::from_millis(500);

/// The owner has changed something.
pub struct Changed(pub Settings);

struct Field {
    setting: &'static Setting,
    input: Entity<InputState>,
    /// What is wrong with what was typed.
    problem: Option<SharedString>,
    _typing: Subscription,
}

pub struct EncoderSettings {
    /// As they are stored, or will be in a moment.
    settings: Settings,
    fields: BTreeMap<&'static str, Field>,
    /// Stores what was typed. Until then nothing else changes the fields.
    storing: Option<Task<()>>,
}

impl EventEmitter<Changed> for EncoderSettings {}

impl EncoderSettings {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let settings = Settings::default();
        let typed = video::settings().filter(|it| !matches!(it.kind, Kind::Choice(_)));
        let fields = typed.map(|setting| {
            let value = settings.get(setting);
            let input = cx.new(|cx| InputState::new(window, cx).default_value(value));
            let field = Field {
                setting,
                _typing: cx.subscribe(&input, |this, _, event: &InputEvent, cx| match event {
                    InputEvent::Change => this.store_soon(cx),
                    InputEvent::PressEnter { .. } | InputEvent::Blur => this.store(cx),
                    InputEvent::Focus => {}
                }),
                input,
                problem: None,
            };
            (setting.name, field)
        });
        Self {
            fields: fields.collect(),
            settings,
            storing: None,
        }
    }

    /// Takes what is stored now. A command may have changed it.
    pub fn follow(&mut self, stored: &Settings, window: &mut Window, cx: &mut Context<Self>) {
        if self.storing.is_none() && self.settings != *stored {
            self.settings = stored.clone();
            self.fill(window, cx);
        }
    }

    fn fill(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for field in self.fields.values_mut() {
            let value = self.settings.get(field.setting);
            field.problem = None;
            field.input.update(cx, |input, cx| {
                if input.value().trim() != value {
                    input.set_value(value, window, cx);
                }
            });
        }
        cx.notify();
    }

    fn store_soon(&mut self, cx: &mut Context<Self>) {
        self.storing = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TYPING).await;
            let _ = this.update(cx, |this, cx| this.store(cx));
        }));
    }

    /// Stores what is right in the fields, and says what is wrong in the others.
    fn store(&mut self, cx: &mut Context<Self>) {
        self.storing = None;
        let mut settings = self.settings.clone();
        for field in self.fields.values_mut() {
            let set = settings.set(field.setting, &field.input.read(cx).value());
            field.problem = set.err().map(SharedString::from);
        }
        self.change(settings, cx);
    }

    fn change(&mut self, settings: Settings, cx: &mut Context<Self>) {
        if self.settings != settings {
            self.settings = settings.clone();
            cx.emit(Changed(settings));
        }
        cx.notify();
    }

    fn choose(&mut self, setting: &'static Setting, name: &str, cx: &mut Context<Self>) {
        let mut settings = self.settings.clone();
        if settings.set(setting, name).is_ok() {
            self.change(settings, cx);
        }
    }

    fn reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.storing = None;
        self.change(Settings::default(), cx);
        self.fill(window, cx);
    }

    fn render_menu(
        &self,
        setting: &'static Setting,
        choices: &'static [(&'static str, &'static str)],
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let chosen = self.settings.get(setting);
        let label = choices.iter().find(|(name, _)| *name == chosen);
        let label = label.map_or("", |(_, label)| *label);
        let this = cx.entity();
        button(setting.name, label)
            .small()
            .accessibility_label(format!("{}: {label}", setting.title))
            .dropdown_caret(true)
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                choices.iter().fold(menu, |menu, (name, label)| {
                    let this = this.clone();
                    let item = PopupMenuItem::new(*label).checked(*name == chosen);
                    menu.item(item.on_click(move |_, _, cx| {
                        this.update(cx, |this, cx| this.choose(setting, name, cx));
                    }))
                })
            })
    }

    fn render_setting(&self, setting: &'static Setting, cx: &mut Context<Self>) -> Div {
        let Some(field) = self.fields.get(setting.name) else {
            let Kind::Choice(choices) = setting.kind else {
                unreachable!("everything else has a field")
            };
            let menu = self.render_menu(setting, choices, cx);
            return choice(setting.title, setting.help, menu, cx);
        };
        let width = if setting.kind == Kind::Text {
            260.
        } else {
            90.
        };
        let input = Input::new(&field.input)
            .id(setting.name)
            .aria_label(setting.title)
            .small();
        let line = choice(
            setting.title,
            setting.help,
            div().w(px(width)).child(input),
            cx,
        );
        match &field.problem {
            Some(wrong) => v_flex().child(line.border_b_0()).child(
                problem(wrong.clone(), cx)
                    .id(format!("problem {}", setting.name))
                    .role(Role::Label)
                    .aria_label(wrong.clone())
                    .test_support()
                    .pb_2(),
            ),
            None => line,
        }
    }

    fn render_reset(&self, cx: &mut Context<Self>) -> Button {
        button("reset-encoder", "Use the defaults")
            .small()
            .disabled(self.settings == Settings::default())
            .on_click(cx.listener(|this, _, window, cx| this.reset(window, cx)))
    }
}

impl Render for EncoderSettings {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let counting = video::settings().filter(|it| it.counts(&self.settings));
        let lines: Vec<_> = counting.map(|it| self.render_setting(it, cx)).collect();
        v_flex()
            .w_full()
            .children(lines)
            .child(h_flex().pt_4().justify_end().child(self.render_reset(cx)))
    }
}
