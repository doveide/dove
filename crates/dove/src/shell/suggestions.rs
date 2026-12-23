//! Suggestions as you type, from the status bar ("Ask AI inside the editor"
//! › Suggestions settings): the bar's "✦ Suggestions" item and its popover
//! (on or off, which model, what a suggestion costs, the files they're off
//! in, pause for an hour, all settings).

use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    ai::{self, ui::Job},
    lsp::suggest,
    settings::store::{self, Scope},
    shell::popups::ShellPopups,
    theme::{Tokens, tokens},
};

/// The popover's width.
pub const WIDTH: f32 = 320.;
/// The setting that turns them on.
const ON: &str = "editor.ai_suggestions";
/// Tokens one suggestion takes, about (the code around the caret and the
/// answer), for its cost.
const TOKENS: f64 = 2_000.;

/// "Add" under Off in shows the choices for the front file.
#[derive(Default)]
struct Adding(bool);

impl Global for Adding {}

/// The front file, if a file pane is in front.
fn front_file(cx: &App) -> Option<PathBuf> {
    let workspace = cx.try_global::<crate::panes::PaneDeps>()?.workspace.upgrade()?;
    let file = workspace.read(cx).active_file()?;
    Some(file.read(cx).path().to_path_buf())
}

/// What the status bar item says: "Suggestions" while they show, else
/// why not. Its words and whether they're on.
pub fn status(cx: &App) -> (&'static str, bool) {
    if !store::get::<bool>(ON, None) {
        return ("Suggestions off", false);
    }
    if suggest::paused(cx) {
        return ("Suggestions paused", false);
    }
    let entries = store::get::<Vec<String>>(suggest::OFF_IN, None);
    if front_file(cx).is_some_and(|path| suggest::off_in(&path, language(&path), &entries)) {
        return ("Suggestions off here", false);
    }
    ("Suggestions", true)
}

fn language(path: &Path) -> &'static str {
    crate::panes::language_label(crate::panes::language_for(path))
}

/// What Off in can take for `path`: its language, and its kind of file
/// (".env files" for a dot file, "*.rs" else); those not in yet.
pub(crate) fn add_choices(path: &Path, entries: &[String]) -> Vec<String> {
    let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let kind = if let Some(rest) = name.strip_prefix('.') {
        Some(format!(".{} files", rest.split('.').next().unwrap_or(rest)))
    } else {
        path.extension().map(|ext| format!("*.{}", ext.to_string_lossy()))
    };
    let language = language(path);
    std::iter::once(language.to_owned())
        .filter(|language| !language.is_empty() && language != "Plain Text")
        .chain(kind)
        .filter(|choice| !entries.iter().any(|entry| entry.eq_ignore_ascii_case(choice)))
        .collect()
}

/// What one suggestion costs on the model with `price` (USD per million
/// input tokens; `None` on this computer).
pub(crate) fn cost_words(price: Option<f64>) -> (String, bool) {
    match price {
        None => ("free · on this computer".into(), true),
        Some(price) if price <= 0. => ("free".into(), true),
        Some(price) => {
            let each = price * TOKENS / 1e6;
            let each = if each < 0.0005 {
                "under $0.001".to_owned()
            } else if each < 0.01 {
                format!("about ${each:.3}")
            } else {
                format!("about ${each:.2}")
            };
            (format!("{each} a suggestion"), false)
        }
    }
}

fn set_off_in(entries: Vec<String>, cx: &mut App) {
    store::set(suggest::OFF_IN, &Scope::User, Some(serde_json::Value::from(entries)), cx);
}

fn label(text: &'static str, t: &Tokens) -> Div {
    div().flex_none().text_size(px(12.)).text_color(t.text_secondary).child(text)
}

fn row(t: &Tokens) -> Div {
    div().flex().items_center().gap(px(8.)).w_full().text_color(t.text)
}

/// The popover.
pub fn render(popups: WeakEntity<ShellPopups>, window: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let on = store::get::<bool>(ON, None);
    let entries = store::get::<Vec<String>>(suggest::OFF_IN, None);
    let paused = suggest::paused_until(cx);
    let adding = cx.try_global::<Adding>().is_some_and(|adding| adding.0);
    let front = front_file(cx);
    // The model, and what a suggestion costs on it.
    let model = store::get::<String>(ai::ids::SUGGESTIONS_MODEL, None);
    let model = if model.is_empty() { ai::models::role_model("runner", cx).map(|id| id.to_string()).unwrap_or_default() } else { model };
    // A model the picker knows: its price; else no cost to show.
    let cost = ai::models::choice(&model, cx).map(|choice| cost_words(choice.price));
    let chips = entries.iter().enumerate().map(|(ix, entry)| {
        let remove = entry.clone();
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(5.))
            .h(px(20.))
            .pl(px(8.))
            .pr(px(6.))
            .rounded(px(5.))
            .bg(t.surface_active)
            .child(div().text_size(px(11.5)).text_color(t.text).child(entry.clone()))
            .child(
                div()
                    .id(("suggest-off-remove", ix))
                    .cursor_pointer()
                    .on_click(move |_, _, cx| {
                        let entries =
                            store::get::<Vec<String>>(suggest::OFF_IN, None).into_iter().filter(|entry| *entry != remove).collect();
                        set_off_in(entries, cx);
                    })
                    .child(Icon::new(IconName::X).size(px(16.)).text_color(t.text_muted)),
            )
            .into_any_element()
    });
    let choices = if adding { front.as_deref().map(|path| add_choices(path, &entries)).unwrap_or_default() } else { Vec::new() };
    let add = div()
        .id("suggest-off-add")
        .flex()
        .flex_none()
        .items_center()
        .gap(px(4.))
        .h(px(21.))
        .px(px(6.))
        .rounded(px(5.))
        .border_1()
        .border_color(t.border_strong)
        .cursor_pointer()
        .hover(|this| this.bg(t.surface_hover))
        .on_click(|_, _, cx| {
            let adding = cx.default_global::<Adding>();
            adding.0 = !adding.0;
            cx.refresh_windows();
        })
        .child(Icon::new(if adding { IconName::X } else { IconName::Plus }).size(px(15.)).text_color(t.text_secondary))
        .child(div().text_size(px(11.5)).text_color(t.text).child(if adding { "Cancel" } else { "Add" }));
    let picks = choices.into_iter().enumerate().map(|(ix, choice)| {
        let take = choice.clone();
        div()
            .id(("suggest-off-pick", ix))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(4.))
            .h(px(21.))
            .px(px(6.))
            .rounded(px(5.))
            .bg(t.surface_subtle)
            .border_1()
            .border_color(t.border_default)
            .cursor_pointer()
            .hover(|this| this.bg(t.surface_hover))
            .on_click(move |_, _, cx| {
                let mut entries = store::get::<Vec<String>>(suggest::OFF_IN, None);
                entries.push(take.clone());
                set_off_in(entries, cx);
                cx.default_global::<Adding>().0 = false;
            })
            .child(Icon::new(IconName::Plus).size(px(13.)).text_color(t.text_muted))
            .child(div().text_size(px(11.5)).text_color(t.text).child(choice))
            .into_any_element()
    });
    // "Paused until 15:40": the clock time the pause ends.
    let pause_note = paused.map(|until| {
        let left = chrono::Duration::from_std(until.saturating_duration_since(std::time::Instant::now())).unwrap_or_default();
        format!("Paused until {}", (chrono::Local::now() + left).format("%H:%M"))
    });
    let pause_label = if paused.is_some() { "Go on now" } else { "Pause for 1 hour" };
    div()
        .flex()
        .flex_col()
        .w(px(WIDTH))
        .gap(px(10.))
        .py(px(12.))
        .px(px(14.))
        .bg(t.raised_bg)
        .border_1()
        .border_color(t.border_default)
        .rounded(px(12.))
        .shadow(vec![t.drop_shadow(16., 40., 0xb0)])
        .font_family(t.ui_font.clone())
        .child(
            row(&t)
                .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).child("Suggestions as you type"))
                .child(div().flex_1())
                .child(crate::pages::settings::kit::toggle("suggest-on", on, &t, |on, _, cx| {
                    store::set(ON, &Scope::User, Some(serde_json::Value::Bool(on)), cx);
                })),
        )
        .child(row(&t).child(label("Model", &t)).child(div().flex_1()).child(ai::ui::model_select(
            "suggestions-popover",
            Job::Setting(ai::ids::SUGGESTIONS_MODEL),
            window,
            cx,
        )))
        .when_some(cost, |this, (cost, free)| {
            this.child(
                row(&t)
                    .child(label("Cost", &t))
                    .child(div().flex_1())
                    .child(div().text_size(px(12.)).text_color(if free { t.green } else { t.text_secondary }).child(cost)),
            )
        })
        .child(
            div().flex().flex_col().gap(px(6.)).child(label("Off in", &t)).child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.))
                    .children(chips)
                    .children(picks)
                    .when(front.is_some() || adding, |this| this.child(add)),
            ),
        )
        .child(
            row(&t)
                .child(crate::pages::settings::kit::outline_button("suggest-pause", pause_label, &t, move |_, cx| {
                    suggest::pause((!suggest::paused(cx)).then_some(Duration::from_secs(60 * 60)), cx);
                    cx.refresh_windows();
                }))
                .children(pause_note.map(|note| div().text_size(px(11.5)).text_color(t.text_muted).child(note)))
                .child(div().flex_1())
                .child(
                    div()
                        .id("suggest-all-settings")
                        .text_size(px(12.))
                        .text_color(t.blue)
                        .cursor_pointer()
                        .hover(|this| this.underline())
                        .on_click(move |_, window, cx| {
                            let _ = popups.update(cx, |popups, cx| popups.close(window, cx));
                            let Some(workspace) = cx.try_global::<crate::panes::PaneDeps>().and_then(|deps| deps.workspace.upgrade())
                            else {
                                return;
                            };
                            window.defer(cx, move |window, cx| {
                                workspace.update(cx, |workspace, cx| {
                                    workspace.open_settings_at(crate::settings::registry::Page::Editor, Some(suggest::OFF_IN), window, cx)
                                });
                            });
                        })
                        .child("All settings"),
                ),
        )
        .into_any_element()
}

/// The popover closed: "Add" folds back, and its model picker closes.
pub fn closed(cx: &mut App) {
    cx.default_global::<Adding>().0 = false;
    if crate::ai::picker::is_open("model-suggestions-popover", cx) {
        crate::ai::picker::close(false, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::{add_choices, cost_words};
    use std::path::Path;
    use std::prelude::rust_2024::test;

    #[test]
    fn off_in_offers_the_files_language_and_kind_not_yet_in() {
        assert_eq!(add_choices(Path::new("src/gutter.rs"), &[]), vec!["Rust".to_owned(), "*.rs".to_owned()]);
        assert_eq!(add_choices(Path::new("src/gutter.rs"), &["rust".to_owned()]), vec!["*.rs".to_owned()]);
        assert!(add_choices(Path::new(".env.local"), &[]).contains(&".env files".to_owned()));
    }

    #[test]
    fn a_suggestion_costs_about_two_thousand_tokens() {
        assert_eq!(cost_words(None), ("free · on this computer".to_owned(), true));
        assert_eq!(cost_words(Some(1.)), ("about $0.002 a suggestion".to_owned(), false));
        assert_eq!(cost_words(Some(0.1)), ("under $0.001 a suggestion".to_owned(), false));
    }
}
