//! Bring my settings (145946's "Bring my settings"): what comes over from
//! VS Code or Cursor, listed before anything changes: the theme, the font,
//! the keyboard shortcuts, the other editor settings and the extensions
//! Dove has built in. Bring over applies what is ticked through Settings'
//! import ([`crate::pages::settings::import::apply`]).

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;

use crate::{
    pages::settings::{
        import::{self, Found, Picks, Source},
        kit,
    },
    projects::ui,
    settings::registry,
    theme::tokens,
};

/// The font's settings: they show apart from the other editor settings.
const FONT_IDS: [&str; 4] = ["appearance.code_font", "appearance.code_size", "appearance.ligatures", "appearance.line_height"];

/// "JetBrains Mono, 14 px, ligatures on".
pub fn font_line(settings: &[(&'static str, Value)]) -> Option<String> {
    let get = |id: &str| settings.iter().find(|(known, _)| *known == id).map(|(_, value)| value);
    let mut parts = Vec::new();
    if let Some(family) = get("appearance.code_font").and_then(Value::as_str) {
        parts.push(family.split(',').next().unwrap_or(family).trim().trim_matches(['\'', '"']).to_string());
    }
    if let Some(size) = get("appearance.code_size").and_then(Value::as_f64) {
        parts.push(format!("{size} px"));
    }
    if let Some(ligatures) = get("appearance.ligatures").and_then(Value::as_bool) {
        parts.push(format!("ligatures {}", if ligatures { "on" } else { "off" }));
    }
    (!parts.is_empty()).then(|| parts.join(", "))
}

/// "Tab size, format on save, word wrap and 18 more".
pub fn settings_line(labels: &[String]) -> String {
    match labels {
        [] => "None that Dove has".to_string(),
        [one] => one.clone(),
        [a, b] => format!("{a} and {}", b.to_lowercase()),
        [a, b, c] => format!("{a}, {} and {}", b.to_lowercase(), c.to_lowercase()),
        [a, b, c, rest @ ..] => format!("{a}, {}, {} and {} more", b.to_lowercase(), c.to_lowercase(), rest.len()),
    }
}

pub enum BringEvent {
    Close,
}

pub struct BringDialog {
    source: Source,
    found: Found,
    /// Both editors were found: the header switches between them.
    both: bool,
    theme: bool,
    font: bool,
    keys: bool,
    settings: bool,
    extensions: bool,
    list: bool,
}

impl EventEmitter<BringEvent> for BringDialog {}

impl Default for BringDialog {
    fn default() -> Self {
        Self::new()
    }
}

impl BringDialog {
    pub fn new() -> Self {
        let vs_code = import::find(Source::VsCode);
        let cursor = import::find(Source::Cursor);
        let both = vs_code.present && cursor.present;
        let (source, found) = if vs_code.present || !cursor.present { (Source::VsCode, vs_code) } else { (Source::Cursor, cursor) };
        Self { source, found, both, theme: true, font: true, keys: true, settings: true, extensions: false, list: false }
    }

    fn switch(&mut self, cx: &mut Context<Self>) {
        self.source = if self.source == Source::VsCode { Source::Cursor } else { Source::VsCode };
        self.found = import::find(self.source);
        cx.notify();
    }

    fn bring(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked: Vec<(&'static str, Value)> =
            self.found.settings.iter().filter(|(id, _)| if FONT_IDS.contains(id) { self.font } else { self.settings }).cloned().collect();
        let said = import::apply(
            &self.found,
            self.source,
            Picks { settings: &picked, keys: self.keys, theme: self.theme, extensions: self.extensions },
            cx,
        );
        crate::workspace::notify(window, cx, crate::project::NoticeLevel::Success, said);
        cx.emit(BringEvent::Close);
    }
}

impl Render for BringDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let found = &self.found;
        let from = if self.source == Source::VsCode { "VS Code" } else { "Cursor" };
        // Nothing found: neither editor is named as found.
        let pill = found.present.then_some(match (self.both, self.source) {
            (true, _) => "found VS Code and Cursor",
            (false, Source::VsCode) => "found VS Code",
            (false, Source::Cursor) => "found Cursor",
        });
        let title = if found.present { format!("Bring settings from {from}") } else { "Bring settings from VS Code or Cursor".to_string() };
        let theme_line = match &found.theme {
            Some((name, choice)) => format!("{name} becomes Dove's closest match, {}", choice.label()),
            None => "No theme set".to_string(),
        };
        let font_line = font_line(&found.settings);
        let other_labels: Vec<String> = found
            .settings
            .iter()
            .filter(|(id, _)| !FONT_IDS.contains(id))
            .filter_map(|(id, _)| registry::find(id).map(|setting| setting.label.to_string()))
            .collect();
        // What doesn't fit Dove's choices is named, so nothing is dropped
        // without a word.
        let other_line = match import::skipped_line(&found.skipped) {
            Some(skipped) => format!("{}. {skipped}", settings_line(&other_labels)),
            None => settings_line(&other_labels),
        };
        let keys_line = import::keys_line(found, if found.vim { "Vim" } else { "VS Code" }, from, false);
        let names: Vec<&str> = found.built_in.iter().map(|(name, _)| *name).collect();
        let extensions_line = if found.extensions.is_empty() {
            "None installed".to_string()
        } else {
            let unmatched = found.extensions.len() - names.len();
            format!(
                "{} of {} are built into Dove already{}. {unmatched} have no match yet.",
                names.len(),
                found.extensions.len(),
                if names.is_empty() { String::new() } else { format!(": {}", names.join(", ")) }
            )
        };
        let this = cx.entity().downgrade();
        let item = |id: &'static str, on: bool, enabled: bool, title: &'static str, line: String, flip: fn(&mut Self), last: bool| {
            div()
                .id(id)
                .flex()
                .items_start()
                .gap(px(10.))
                .py(px(9.))
                .when(!last, |this| this.border_b_1().border_color(t.border_subtle))
                .when(enabled, |this| this.cursor_pointer())
                .when(!enabled, |this| this.opacity(0.5))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if enabled {
                        flip(this);
                        cx.notify();
                    }
                }))
                .child(div().pt(px(2.)).child(kit::checkbox(on && enabled, &t)))
                .child(
                    div()
                        .flex_1()
                        // Long lines wrap inside the card.
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(div().text_size(px(12.5)).line_height(px(15.)).text_color(t.text).child(title))
                        .child(div().text_size(px(11.5)).line_height(px(16.)).text_color(t.text_muted).child(line)),
                )
        };
        let list = self.list;
        let body = if found.present {
            div()
                .flex()
                .flex_col()
                .child(item("bring-theme", self.theme, found.theme.is_some(), "Theme", theme_line, |this| this.theme = !this.theme, false))
                .child(item(
                    "bring-font",
                    self.font,
                    font_line.is_some(),
                    "Font",
                    font_line.unwrap_or_else(|| "Not set".into()),
                    |this| this.font = !this.font,
                    false,
                ))
                .child(item("bring-keys", self.keys, true, "Keyboard shortcuts", keys_line, |this| this.keys = !this.keys, false))
                .child(item(
                    "bring-settings",
                    self.settings,
                    !other_labels.is_empty(),
                    "Editor settings",
                    other_line,
                    |this| this.settings = !this.settings,
                    false,
                ))
                .child(
                    item(
                        "bring-extensions",
                        self.extensions,
                        !found.built_in.is_empty(),
                        "Extensions",
                        extensions_line,
                        |this| this.extensions = !this.extensions,
                        true,
                    )
                    .child(
                        div()
                            .id("bring-see-list")
                            .flex_none()
                            .cursor_pointer()
                            .text_size(px(11.5))
                            .text_color(t.text_muted)
                            .hover(|this| this.text_color(t.text))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.list = !list;
                                cx.notify();
                            }))
                            .child(if list { "hide list" } else { "see list" }),
                    ),
                )
                .when(list, |this| {
                    this.child(
                        div()
                            .id("bring-extension-list")
                            .max_h(px(120.))
                            .overflow_y_scroll()
                            .pl(px(26.))
                            .pb(px(6.))
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.))
                            .line_height(px(16.))
                            .text_color(t.text_muted)
                            .children(found.extensions.iter().map(|id| div().child(id.clone()))),
                    )
                })
                .into_any_element()
        } else {
            div()
                .py(px(10.))
                .text_size(px(12.5))
                .line_height(px(18.))
                .text_color(t.text_secondary)
                .child("Dove didn't find VS Code or Cursor settings on this computer.")
                .into_any_element()
        };
        let present = found.present;
        ui::card("bring-dialog", 540., &t)
            .child(ui::head_with(
                Some(Icon::new(IconName::ArrowDown).size(px(12.)).text_color(t.text).into_any_element()),
                title,
                pill.map(|pill| {
                    div()
                        .id("bring-source")
                        .flex_none()
                        .px(px(6.))
                        .py(px(1.))
                        .rounded(px(5.))
                        .bg(t.surface_active)
                        .text_size(px(11.))
                        .line_height(px(13.))
                        .text_color(t.text_muted)
                        .when(self.both, |this| this.cursor_pointer().on_click(cx.listener(|this, _, _, cx| this.switch(cx))))
                        .child(pill)
                        .into_any_element()
                }),
                move |_, cx| {
                    let _ = this.update(cx, |_, cx| cx.emit(BringEvent::Close));
                },
                &t,
            ))
            .child(div().flex().flex_col().gap(px(4.)).pt(px(8.)).px(px(20.)).pb(px(12.)).child(body))
            .child(
                ui::foot(&t)
                    .child(ui::foot_note("Nothing changes until you press Bring over", &t))
                    .child(
                        ui::outline_btn("bring-cancel", "Cancel", None, &t).on_click(cx.listener(|_, _, _, cx| cx.emit(BringEvent::Close))),
                    )
                    .child(ui::blue_btn("bring-over", "Bring over", None, &t).when(!present, |this| this.opacity(0.5)).on_click(
                        cx.listener(move |this, _, window, cx| {
                            if present {
                                this.bring(window, cx);
                            }
                        }),
                    )),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::prelude::rust_2024::test;

    #[test]
    fn the_font_reads_as_one_line() {
        let settings = vec![
            ("appearance.code_font", json!("'JetBrains Mono', Consolas, monospace")),
            ("appearance.code_size", json!(14.0)),
            ("appearance.ligatures", json!(true)),
            ("editor.tab_size", json!(2)),
        ];
        assert_eq!(font_line(&settings).as_deref(), Some("JetBrains Mono, 14 px, ligatures on"));
        assert_eq!(font_line(&[("editor.tab_size", json!(2))]), None);
    }

    #[test]
    fn other_settings_name_three_then_count() {
        let labels: Vec<String> = ["Tab size", "Format on save", "Word wrap", "Minimap", "Line numbers"].map(String::from).to_vec();
        assert_eq!(settings_line(&labels), "Tab size, format on save, word wrap and 2 more");
        assert_eq!(settings_line(&labels[..2]), "Tab size and format on save");
        assert_eq!(settings_line(&[]), "None that Dove has");
    }
}
