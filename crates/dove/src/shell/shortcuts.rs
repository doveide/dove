//! Settings ▸ Keyboard shortcuts (Ctrl K Ctrl S): a sheet over the window
//! listing every command that has a shortcut, by group, with the keys the
//! keymap binds it to now, filtered as you type.

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::*;

use super::popups::ShellPopups;
use crate::{
    actions::{self, CommandSpec},
    fuzzy, kit,
    theme::{Tokens, active_theme, tokens},
};

/// One listed shortcut.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shortcut {
    pub group: &'static str,
    pub label: SharedString,
    pub keys: String,
}

/// Every command with keys, in the palette's order, those matching `query`
/// (by name or keys) only.
pub fn list(commands: &[CommandSpec], keys: &[Vec<SharedString>], query: &str) -> Vec<Shortcut> {
    let all: Vec<Shortcut> = commands
        .iter()
        .zip(keys)
        .filter(|(_, keys)| !keys.is_empty())
        .map(|(command, keys)| Shortcut { group: command.group.label(), label: command.label.clone(), keys: keys.join(" ") })
        .collect();
    let query = query.trim();
    if query.is_empty() {
        return all;
    }
    let haystacks: Vec<String> = all.iter().map(|shortcut| format!("{} {}", shortcut.label, shortcut.keys)).collect();
    let mut hits: Vec<usize> = fuzzy::rank_labeled(
        query,
        all.iter().zip(&haystacks).map(|(shortcut, haystack)| (shortcut.label.as_ref(), haystack.as_str())),
        usize::MAX,
    )
    .into_iter()
    .map(|hit| hit.ix)
    .collect();
    // Keep the groups together, in their order.
    hits.sort_unstable();
    hits.into_iter().map(|ix| all[ix].clone()).collect()
}

/// The sheet: a card in the middle of a dimmed window.
pub fn render(query: &str, field: AnyElement, popups: WeakEntity<ShellPopups>, cx: &App) -> AnyElement {
    let t = tokens(cx);
    let commands = actions::commands("", active_theme(cx), true, true);
    let keys: Vec<Vec<SharedString>> = commands
        .iter()
        .map(|command| crate::palette::keys_for(command.action.as_ref(), cx).into_iter().collect())
        .collect();
    let shortcuts = list(&commands, &keys, query);
    let mut body = div().id("shortcuts-list").flex().flex_col().flex_1().min_h_0().overflow_y_scroll().px(px(6.)).pb(px(8.));
    let mut group = None;
    for (ix, shortcut) in shortcuts.iter().enumerate() {
        if group != Some(shortcut.group) {
            group = Some(shortcut.group);
            body = body.child(div().pt(px(10.)).pb(px(4.)).px(px(10.)).child(kit::section_label(shortcut.group, t.text_muted)));
        }
        body = body.child(
            div()
                .id(("shortcut", ix))
                .flex()
                .flex_none()
                .items_center()
                .gap(px(9.))
                .h(px(26.))
                .px(px(10.))
                .rounded(px(6.))
                .hover(|this| this.bg(t.veil(0x0d)))
                .child(div().flex_1().min_w_0().truncate().text_size(px(12.5)).text_color(t.text).child(shortcut.label.clone()))
                .child(kit::kbd(shortcut.keys.clone(), &t)),
        );
    }
    if shortcuts.is_empty() {
        body = body.child(div().p(px(16.)).text_size(px(12.5)).text_color(t.text_muted).child("No shortcut matches"));
    }
    div()
        .flex()
        .flex_col()
        .w(px(560.))
        .h(px(560.))
        .bg(t.raised_bg)
        .border_1()
        .border_color(t.veil(0x1f))
        .rounded(px(12.))
        .shadow(vec![Tokens::drop_shadow(&t, 18., 48., 0xc0)])
        .overflow_hidden()
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(8.))
                .pt(px(12.))
                .pb(px(8.))
                .px(px(14.))
                .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Keyboard shortcuts"))
                .child(div().flex_1())
                .child(
                    div()
                        .id("shortcuts-close")
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(24.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .hover(|this| this.bg(t.veil(0x0d)))
                        .on_click(move |_, window, cx| {
                            let _ = popups.update(cx, |popups, cx| popups.close(window, cx));
                        })
                        .child(Icon::new(IconName::X).size(px(14.)).text_color(t.text_secondary)),
                ),
        )
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(8.))
                .h(px(30.))
                .mx(px(14.))
                .mb(px(4.))
                .px(px(10.))
                .rounded(px(7.))
                .bg(t.shade(0x40))
                .child(Icon::new(IconName::Search).size(px(14.)).text_color(t.text_muted))
                .child(field),
        )
        .child(body)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    // Not gpui's `test` (the glob brings it): the standard one.
    use std::prelude::rust_2024::test;
    use crate::theme::ThemeId;

    #[test]
    fn lists_only_commands_with_keys_and_finds_them_by_their_keys() {
        let commands = actions::commands("", ThemeId::Dark, true, true);
        let mut keys: Vec<Vec<SharedString>> = vec![Vec::new(); commands.len()];
        let terminal = commands.iter().position(|command| command.action.partial_eq(&actions::NewTerminal)).unwrap();
        let settings = commands.iter().position(|command| command.action.partial_eq(&actions::OpenSettings)).unwrap();
        keys[terminal] = vec!["Ctrl".into(), "Shift".into(), "`".into()];
        keys[settings] = vec!["Ctrl".into(), ",".into()];
        let all = list(&commands, &keys, "");
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].keys, "Ctrl Shift `");
        let found = list(&commands, &keys, "settings");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].keys, "Ctrl ,");
    }
}
