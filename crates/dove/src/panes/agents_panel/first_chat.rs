//! The first chat after setup (145946's "The first chat after setup"): the
//! project the first launch opened greets in its Agents panel with what
//! was set up (the project and its files, the models, who does what and
//! the daily limit) and a few first things to try, until a task starts or
//! New task is pressed.

use std::path::{Path, PathBuf};

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::*;

use crate::{kit::Control as _, project::Project, settings::store, theme::Tokens};

/// What a new user can ask first.
pub(super) const TRIES: [&str; 3] = ["Explain how this project is laid out", "Where are settings loaded?", "Find and fix the failing test"];

/// The project whose panel greets, until it is done.
#[derive(Default)]
struct FirstChat(Option<PathBuf>);

impl Global for FirstChat {}

/// The first launch opened `root`: its Agents panel greets.
pub fn welcome(root: PathBuf, cx: &mut App) {
    cx.default_global::<FirstChat>().0 = Some(root);
}

/// Whether the panel of the project at `root` greets.
pub(super) fn shown_for(root: &Path, cx: &App) -> bool {
    cx.try_global::<FirstChat>().and_then(|first| first.0.as_deref()).is_some_and(|known| dove_os::paths::same_path(known, root))
}

/// A task started, or New task: the greeting is over.
pub(super) fn done(cx: &mut App) {
    if cx.try_global::<FirstChat>().is_some_and(|first| first.0.is_some()) {
        cx.default_global::<FirstChat>().0 = None;
    }
}

/// "Anthropic and Ollama", "A, B and C".
fn joined(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// "$5", "$2.50".
fn dollars(amount: f64) -> String {
    if amount.fract() == 0. { format!("${amount:.0}") } else { format!("${amount:.2}") }
}

/// What was set up, a line each.
fn lines(project: &Project, cx: &App) -> Vec<String> {
    let name = project.name();
    let mut lines = vec![if project.is_indexing() {
        format!("Opened {name} · reading its files")
    } else {
        format!("Opened {name} · {} files read", crate::first_run::thousands(project.files().len()))
    }];
    let connected: Vec<String> = crate::ai::providers::connected(cx).into_iter().map(|(_, name, ..)| name.to_string()).collect();
    if !connected.is_empty() {
        lines.push(format!("{} connected", joined(&connected)));
        let limit: f64 = store::get("spend.daily_limit", None);
        lines.push(if limit > 0. {
            format!("Who does what is set · {} a day limit", dollars(limit))
        } else {
            "Who does what is set".to_string()
        });
    }
    lines
}

/// The greeting over the panel's box; `on_try` starts one of the tries.
pub(super) fn render(
    project: &Project,
    on_try: impl Fn(&'static str, &mut Window, &mut App) + Clone + 'static,
    t: &Tokens,
    cx: &App,
) -> AnyElement {
    let done = lines(project, cx).into_iter().fold(v_flex().gap(px(5.)), |column, line| {
        column.child(
            h_flex()
                .gap(px(7.))
                .child(Icon::new(IconName::Check).size(px(14.)).text_color(t.green))
                .child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.text_secondary).child(line)),
        )
    });
    let tries = TRIES.iter().enumerate().fold(v_flex().gap(px(6.)), |column, (ix, text)| {
        let on_try = on_try.clone();
        column.child(
            h_flex()
                .id(("first-chat-try", ix))
                .control(accesskit::Role::Button, *text, t)
                .gap(px(7.))
                .py(px(7.))
                .px(px(10.))
                .rounded(px(8.))
                .bg(t.surface_subtle)
                .border_1()
                .border_color(t.border_subtle)
                .cursor_pointer()
                .hover(|this| this.bg(t.surface_hover))
                .on_click(move |_, window, cx| on_try(text, window, cx))
                .child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(t.purple))
                .child(div().text_size(px(12.5)).line_height(px(15.)).text_color(t.text).child(*text)),
        )
    });
    v_flex()
        .id("first-chat")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .w_full()
        .max_w(super::COLUMN_WIDTH)
        .mx_auto()
        .gap(px(12.))
        .pt(px(14.))
        .px(px(14.))
        .pb(px(12.))
        .child(
            div()
                .text_size(px(13.5))
                .line_height(px(16.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.text)
                .child(format!("{} is ready.", project.name())),
        )
        .child(done)
        .child(
            div()
                .text_size(px(12.))
                .line_height(px(15.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.text_secondary)
                .child("Some first things to try"),
        )
        .child(tries)
        .child(div().text_size(px(11.5)).line_height(px(16.)).text_color(t.text_muted).child(format!(
                "{} finds any file or command. Tasks you start here run in the Agents tab.",
                crate::palette::keys_for(&crate::actions::CommandPalette, cx)
                    .unwrap_or_else(|| crate::actions::keys_name(crate::actions::secondary!("k")))
            )))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn says_what_was_set_up() {
        assert_eq!(joined(&["Anthropic".into(), "Ollama".into()]), "Anthropic and Ollama");
        assert_eq!(joined(&["A".into(), "B".into(), "C".into()]), "A, B and C");
        assert_eq!(dollars(5.), "$5");
        assert_eq!(dollars(2.5), "$2.50");
    }
}
