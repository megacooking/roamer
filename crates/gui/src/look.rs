//! The fonts, the colours and the pieces that every page is made of.

use std::borrow::Cow;

use gpui_kit::{
    component::{
        ActiveTheme, Sizable, StyledExt, Theme, ThemeRegistry,
        button::{Button, ButtonVariants},
        h_flex,
        input::{Input, InputState},
        spinner::Spinner,
        v_flex,
    },
    prelude::*,
    *,
};

/// Allo without any roundness, in the weights below.
const TEXT: &str = "Allo Sharp";
/// Allo in bold with all the roundness it has. Only for the wordmark.
const WORDMARK: &str = "Allo Round";

pub const BODY: FontWeight = FontWeight::NORMAL;
pub const CONTROL: FontWeight = FontWeight::MEDIUM;
pub const HEADING: FontWeight = FontWeight::SEMIBOLD;

/// The width that keeps a name and its buttons together in a wide window.
const PAGE_WIDTH: Pixels = px(760.);

/// Starts GPUI Kit with the fonts of this program. Without them in its theme it
/// looks for some of the system, and GPUI panics where it finds none that it knows.
pub fn init(cx: &mut App) {
    cx.text_system()
        .add_fonts(fonts())
        .expect("the fonts in this program are valid");
    let mut theme = Theme::default();
    theme.font_family = TEXT.into();
    theme.mono_font_family = TEXT.into();
    cx.set_global(theme);
    gpui_kit::init(cx);
    // It only does this for a theme that it made itself.
    let registry = ThemeRegistry::global(cx);
    let light = registry.default_light_theme().clone();
    let dark = registry.default_dark_theme().clone();
    let theme = Theme::global_mut(cx);
    theme.light_theme = light;
    theme.dark_theme = dark;
}

fn fonts() -> Vec<Cow<'static, [u8]>> {
    let fonts: [&'static [u8]; 4] = [
        include_bytes!("../fonts/AlloSharp-Regular.ttf"),
        include_bytes!("../fonts/AlloSharp-Medium.ttf"),
        include_bytes!("../fonts/AlloSharp-SemiBold.ttf"),
        include_bytes!("../fonts/AlloRound-Bold.ttf"),
    ];
    fonts.map(Cow::Borrowed).to_vec()
}

/// Light or dark, as the system is. The default theme is neutral already, except
/// for what is selected.
pub fn follow_system(window: &mut Window, cx: &mut App) {
    Theme::sync_system_appearance(Some(window), cx);
    Theme::update(cx, |theme| {
        theme.radius = px(0.);
        theme.radius_lg = px(0.);
        theme.selection = theme.foreground.opacity(0.2);
    });
}

pub fn wordmark() -> impl IntoElement {
    div()
        .font_family(WORDMARK)
        .font_weight(FontWeight::BOLD)
        .text_size(px(26.))
        .line_height(px(32.))
        .child("roamer")
}

/// A page that scrolls below its title.
pub fn page(title: impl IntoElement, content: impl IntoElement) -> impl IntoElement {
    let wide = || v_flex().w_full().max_w(PAGE_WIDTH).mx_auto().px_8();
    v_flex()
        .size_full()
        .child(wide().pt_6().pb_4().child(title))
        .child(
            div()
                .id("page")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(wide().pb_8().gap_8().child(content)),
        )
}

pub fn title(text: impl Into<SharedString>) -> Div {
    div()
        .font_weight(HEADING)
        .text_size(px(22.))
        .line_height(px(30.))
        .truncate()
        .child(text.into())
}

/// A heading, something for its right end, and rows.
pub fn section(
    heading: &'static str,
    end: impl IntoElement,
    rows: impl IntoElement,
    cx: &App,
) -> Div {
    v_flex()
        .w_full()
        .child(
            h_flex()
                .h_10()
                .gap_4()
                .border_b_1()
                .border_color(cx.theme().border)
                .child(
                    div()
                        .flex_shrink_0()
                        .font_weight(CONTROL)
                        .text_sm()
                        .child(heading),
                )
                .child(h_flex().flex_1().min_w_0().justify_end().gap_4().child(end)),
        )
        .child(rows)
}

/// A line of a list: a name, something small about it, and its buttons.
pub fn row(
    name: impl Into<SharedString>,
    detail: Option<SharedString>,
    buttons: impl IntoElement,
    cx: &App,
) -> Div {
    h_flex()
        .w_full()
        .min_h_12()
        .py_2()
        .gap_4()
        .justify_between()
        .border_b_1()
        .border_color(cx.theme().border.opacity(0.6))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_sm()
                        .font_weight(BODY)
                        .truncate()
                        .child(name.into()),
                )
                .when_some(detail, |this, detail| {
                    this.child(quiet(cx).truncate().child(detail))
                }),
        )
        .child(h_flex().flex_shrink_0().gap_2().child(buttons))
}

/// A setting: its name, what it does, and something to change it with.
pub fn choice(
    name: &'static str,
    about: impl Into<SharedString>,
    control: impl IntoElement,
    cx: &App,
) -> Div {
    h_flex()
        .w_full()
        .py_2()
        .gap_4()
        .justify_between()
        .border_b_1()
        .border_color(cx.theme().border.opacity(0.6))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(div().text_sm().font_weight(BODY).child(name))
                .child(quiet(cx).child(about.into())),
        )
        .child(h_flex().flex_shrink_0().child(control))
}

/// Small text for what is good to know.
pub fn quiet(cx: &App) -> Div {
    div()
        .font_weight(BODY)
        .text_size(px(13.))
        .line_height(px(18.))
        .text_color(cx.theme().muted_foreground)
}

/// Says that a list is empty, or what to do about it.
pub fn note(text: impl Into<SharedString>, cx: &App) -> Div {
    quiet(cx).py_4().child(text.into())
}

/// Errors come from the libraries, which start them with a small letter.
pub fn sentence(text: impl std::fmt::Display) -> String {
    let text = text.to_string();
    let mut characters = text.chars();
    let first = characters.next().map(|first| first.to_uppercase());
    first.into_iter().flatten().chain(characters).collect()
}

pub fn problem(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .w_full()
        .font_weight(BODY)
        .text_sm()
        .text_color(cx.theme().danger)
        .child(sentence(text.into()))
}

pub fn waiting(text: impl Into<SharedString>, cx: &App) -> Div {
    h_flex()
        .py_4()
        .gap_2()
        .child(Spinner::new().small().color(cx.theme().muted_foreground))
        .child(quiet(cx).flex_1().min_w_0().child(text.into()))
}

pub fn button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Button {
    Button::new(id).label(label).outline().font_weight(CONTROL)
}

/// The one thing to do on a page or in a dialog.
pub fn main_button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Button {
    Button::new(id).label(label).primary().font_weight(CONTROL)
}

/// Narrows a list of apps down.
pub fn search(state: &Entity<InputState>) -> impl IntoElement {
    let input = Input::new(state)
        .id("search")
        .aria_label("Search the apps")
        .small()
        .cleanable(true);
    div().flex_1().min_w_0().max_w(px(200.)).child(input)
}

/// The name of a field, and the field.
pub fn field(label: &'static str, input: impl IntoElement, hint: &'static str, cx: &App) -> Div {
    v_flex()
        .gap_1p5()
        .child(div().text_sm().font_weight(CONTROL).child(label))
        .child(input)
        .when(!hint.is_empty(), |this| this.child(quiet(cx).child(hint)))
}

pub fn dialog_title(text: impl Into<SharedString>) -> Div {
    div().font_semibold().text_size(px(17.)).child(text.into())
}

// The build with GNU's tools is for Wine, which cannot find a font by its family.
#[cfg(all(test, not(all(windows, target_env = "gnu"))))]
mod tests {
    use gpui_kit::{Font, FontRun, FontWeight, font, platform, px};

    use super::{BODY, CONTROL, HEADING, TEXT, WORDMARK, fonts};

    /// Where the system does not find a font by these names, the window silently shows
    /// one of the system.
    #[test]
    fn the_system_finds_every_font() {
        // A platform without windows has no fonts on Windows. On Linux it has, and this
        // stays away from the desktop.
        let platform = platform::current_platform(cfg!(not(windows)));
        let system = platform.text_system();
        system.add_fonts(fonts()).unwrap();
        let width = |family: &'static str, weight| {
            let font = Font {
                weight,
                ..font(family)
            };
            let font_id = system.font_id(&font).unwrap();
            let text = "Use the apps of another computer";
            let run = FontRun {
                len: text.len(),
                font_id,
            };
            system.layout_line(text, px(100.), &[run]).width
        };
        width(WORDMARK, FontWeight::BOLD);
        // The bolder Allo is, the wider.
        let widths = [BODY, CONTROL, HEADING].map(|weight| width(TEXT, weight));
        assert!(widths.is_sorted_by(|a, b| a < b), "{widths:?}");
    }
}
