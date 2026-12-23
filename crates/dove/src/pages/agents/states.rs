//! The board when it has nothing to show yet: loading, a project with no
//! tasks, a search that finds nothing; and the keyboard hints.

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    kit::{Btn, Role, role_icon, section_label, skeleton},
    tasks::Column,
    theme::{Tokens, with_alpha},
};

/// Loading: the column headings at once, cards as grey shapes.
pub fn loading_columns(t: &Tokens, cx: &App) -> AnyElement {
    let mut row = div().flex().flex_1().min_h_0().w_full().gap(px(12.)).pt(px(14.)).px(px(16.)).pb(px(16.));
    // Each skeleton card's agent lines, by their width (89667's).
    const LINES: [&[&[f32]]; 4] = [&[&[150., 110.], &[130.]], &[&[160.], &[120., 90.], &[140.]], &[&[100.], &[120.]], &[&[90.], &[110.]]];
    for (ix, (column, cards)) in Column::ALL.into_iter().zip(LINES).enumerate() {
        let mark = match column {
            Column::NeedsYou => div().size(px(8.)).rounded_full().bg(t.yellow).into_any_element(),
            Column::Working => Icon::new(IconName::LoaderCircle).size(px(13.)).text_color(t.text_secondary).into_any_element(),
            Column::ReadyToReview => Icon::new(IconName::CircleCheck).size(px(12.)).text_color(t.green).into_any_element(),
            Column::Done => Icon::new(IconName::Check).size(px(14.)).text_color(t.text_secondary).into_any_element(),
        };
        let label = if column == Column::Done { "Done today" } else { column.label() };
        let mut body = div().flex().flex_col().gap(px(8.));
        for (card, lines) in cards.iter().enumerate() {
            let key = (ix * 10 + card) as u64;
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(9.))
                    .p(px(12.))
                    .rounded(px(10.))
                    .bg(t.raised_bg)
                    .border_1()
                    .border_color(t.border_subtle)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(skeleton(("sk-title", key), px(140.).into(), 10., t, cx))
                            .child(div().flex_1())
                            .child(skeleton(("sk-age", key), px(24.).into(), 8., t, cx)),
                    )
                    .children(lines.iter().enumerate().map(|(line, width)| {
                        let key = key * 4 + line as u64;
                        div()
                            .flex()
                            .items_center()
                            .gap(px(7.))
                            .child(skeleton(("sk-icon", key), px(12.).into(), 12., t, cx))
                            .child(skeleton(("sk-line", key), px(*width).into(), 8., t, cx))
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .children((0..3).map(|step| skeleton(("sk-step", key * 4 + step), px(18.).into(), 4., t, cx)))
                            .child(div().flex_1())
                            .child(skeleton(("sk-ctx", key), px(30.).into(), 8., t, cx)),
                    ),
            );
        }
        row = row.child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(px(8.))
                .child(
                    div()
                        .flex()
                        .h(px(28.))
                        .items_center()
                        .gap(px(7.))
                        .px(px(4.))
                        .child(mark)
                        .child(div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(label)),
                )
                .child(body),
        );
    }
    row.into_any_element()
}

/// A project with no tasks: what a task is, and a few to start from.
pub fn empty_project(
    project: SharedString,
    ideas: &[SharedString],
    on_idea: impl Fn(&SharedString, &mut Window, &mut App) + 'static,
    t: &Tokens,
) -> AnyElement {
    let on_idea = std::rc::Rc::new(on_idea);
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .w_full()
        .items_center()
        .justify_center()
        .gap(px(12.))
        .pb(px(40.))
        .child(Icon::new(IconName::Bot).size(px(19.)).text_color(t.text_muted))
        .child(div().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(format!("No tasks in {project} yet")))
        .child(
            div()
                .w(px(440.))
                .text_size(px(13.))
                .line_height(px(19.))
                .text_color(t.text_muted)
                .text_center()
                .child("Describe something you want done. Agents plan it, work in your files, and ask before anything risky."),
        )
        .when(!ideas.is_empty(), |this| {
            this.child(section_label("Ideas from this project", t.text_faint)).child(div().flex().items_center().gap(px(8.)).children(
                ideas.iter().enumerate().map(|(ix, idea)| {
                    let on_idea = on_idea.clone();
                    let text = idea.clone();
                    div()
                        .id(("idea", ix))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .pt(px(6.))
                        .pb(px(6.))
                        .pl(px(10.))
                        .pr(px(11.))
                        .rounded(px(8.))
                        .bg(t.raised_bg)
                        .border_1()
                        .border_color(t.border_subtle)
                        .cursor_pointer()
                        .hover(|this| this.bg(t.raised_bg.blend(t.surface_subtle)))
                        .child(role_icon(Role::Ai, 13., t))
                        .child(div().text_size(px(12.5)).text_color(t.text).child(idea.clone()))
                        .on_click(move |_, window, cx| on_idea(&text, window, cx))
                }),
            ))
        })
        .into_any_element()
}

/// A search that matches no task: say where it looked, and offer to start
/// a task about it.
pub fn no_match(
    query: &str,
    total: usize,
    on_clear: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_start: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    t: &Tokens,
) -> AnyElement {
    let query = query.trim();
    div()
        .absolute()
        .top(px(220.))
        .left_0()
        .right_0()
        .flex()
        .justify_center()
        .px(px(16.))
        .child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(10.))
                .w(px(420.))
                .max_w_full()
                .py(px(16.))
                .px(px(18.))
                .rounded(px(12.))
                .bg(t.raised_bg)
                .border_1()
                .border_color(t.border_default)
                .child(
                    div()
                        .max_w_full()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text)
                        .child(format!("No tasks match “{query}”")),
                )
                .child(
                    div().text_size(px(12.5)).text_color(t.text_muted).child(format!(
                        "Searched titles, chats, and file names in all {total} {}.",
                        if total == 1 { "task" } else { "tasks" }
                    )),
                )
                .child(
                    div()
                        .flex()
                        .max_w_full()
                        .items_center()
                        .gap(px(8.))
                        .child(Btn::new("clear-search-empty", "Clear search").on_click(on_clear))
                        .child(
                            div()
                                .id("start-from-search")
                                .flex()
                                .min_w_0()
                                .overflow_hidden()
                                .items_center()
                                .gap(px(5.))
                                .py(px(3.))
                                .pl(px(9.))
                                .pr(px(10.))
                                .rounded(px(6.))
                                .bg(with_alpha(t.purple, 0x24))
                                .border_1()
                                .border_color(with_alpha(t.purple, 0x73))
                                .cursor_pointer()
                                .hover(|this| this.bg(with_alpha(t.purple, 0x33)))
                                .child(Icon::new(IconName::Plus).size(px(15.)).text_color(t.purple))
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(12.))
                                        .text_color(t.purple)
                                        .child(format!("Start a task about {}", about(query))),
                                )
                                .on_click(on_start),
                        ),
                ),
        )
        .into_any_element()
}

/// "the minimap" for one word, else the words in quotes, a long search
/// cut to its first [`ABOUT_CHARS`] characters.
fn about(query: &str) -> String {
    let query = super::board::summary(query, ABOUT_CHARS);
    if query.split_whitespace().count() == 1 { format!("the {query}") } else { format!("“{query}”") }
}

/// How much of the search "Start a task about …" names.
const ABOUT_CHARS: usize = 40;

/// The keyboard hints, shown the first time an arrow key moves.
pub fn key_hints(t: &Tokens) -> AnyElement {
    let key = |label: &'static str| {
        div()
            .flex()
            .items_center()
            .py(px(1.))
            .px(px(6.))
            .rounded(px(4.))
            .bg(t.surface_active)
            .border_1()
            .border_color(t.border_default)
            .font_family(t.mono_font.clone())
            .text_size(px(11.))
            .text_color(t.text)
            .child(label)
    };
    let hint = |keys: &[&'static str], label: &'static str| {
        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .children(keys.iter().map(|label| key(label)))
            .child(div().text_size(px(12.)).text_color(t.text_secondary).child(label))
    };
    div()
        .absolute()
        .bottom(px(23.))
        .left_0()
        .right_0()
        .flex()
        .justify_center()
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(18.))
                .py(px(8.))
                .px(px(14.))
                .rounded(px(10.))
                .bg(t.raised_bg)
                .border_1()
                .border_color(t.border_default)
                .shadow(vec![t.drop_shadow(8., 24., 0x90)])
                .child(hint(&["↑", "↓", "←", "→"], "Move"))
                .child(hint(&["Enter"], "Open"))
                .child(hint(&["A"], "Allow"))
                .child(hint(&["D"], "Deny"))
                .child(hint(&["Esc"], "Close"))
                .child(hint(&["/"], "Search")),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::about;

    #[test]
    fn a_one_word_search_starts_a_task_about_the_thing() {
        assert_eq!(about("minimap"), "the minimap");
        assert_eq!(about("tab drag"), "“tab drag”");
    }

    #[test]
    fn a_long_search_starts_a_task_about_its_first_words() {
        let query = "test_grid.py.Add a --density option to the life CLI that seeds a random soup";
        assert_eq!(about(query), "“test_grid.py.Add a --density option to…”");
    }
}
