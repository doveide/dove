//! The servers agents started and left running (`service start`: a dev
//! server a task checks its page with). They run on after the task is
//! done, for the user to open, until its chat closes or dove quits; so
//! they show where the user looks: a finished task's card ("1 server still
//! running · localhost:8731 · Stop") and the status bar's "2 servers
//! running", whose popover lists them by project, each with Stop.

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    kit::Btn,
    pages::run::background::{self, Background, Origin, Process},
    theme::tokens,
};

/// The status bar popover's width.
pub const WIDTH: f32 = 380.;

/// "1 server still running · localhost:8731", for a task whose agents
/// left `count` servers running at `addresses` (those known).
pub fn still_running(count: usize, addresses: &[SharedString]) -> String {
    let servers = if count == 1 { "1 server".to_owned() } else { format!("{count} servers") };
    if addresses.is_empty() { format!("{servers} still running") } else { format!("{servers} still running · {}", addresses.join(", ")) }
}

/// "2 servers running", for the status bar.
pub fn running(count: usize) -> String {
    if count == 1 { "1 server running".to_owned() } else { format!("{count} servers running") }
}

/// The status bar's item, while agents' servers run in any project.
pub fn status_text(cx: &App) -> Option<SharedString> {
    let count = background::existing(cx)?.read(cx).agents_running().count();
    (count > 0).then(|| running(count).into())
}

/// What a row names a server by: the name its agent gave it, else its
/// command.
fn name_of(process: &Process) -> SharedString {
    match &process.origin {
        Origin::Agent(feed) => feed.name().to_owned().into(),
        Origin::Own { .. } => process.command.clone(),
    }
}

/// A finished task's line under its title, while servers its agents
/// started still run: how many, where, and Stop (them all).
pub fn card_line(task: EntityId, cx: &App) -> Option<AnyElement> {
    let background = background::existing(cx)?;
    let processes: Vec<(u64, Option<SharedString>)> =
        background.read(cx).of_task(task).map(|process| (process.key, process.address())).collect();
    if processes.is_empty() {
        return None;
    }
    let addresses: Vec<SharedString> = processes.iter().filter_map(|(_, address)| address.clone()).collect();
    let keys: Vec<u64> = processes.iter().map(|(key, _)| *key).collect();
    let t = tokens(cx);
    Some(
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(crate::kit::dot(t.green))
            .child(div().flex_1().min_w_0().truncate().text_size(px(12.)).text_color(t.text_secondary).child(still_running(keys.len(), &addresses)))
            .child(
                Btn::new(SharedString::from(format!("task-servers-stop-{}", task.as_u64())), "Stop")
                    .small()
                    .on_click(move |_, _, cx| stop(&background, &keys, cx)),
            )
            .into_any_element(),
    )
}

fn stop(background: &Entity<Background>, keys: &[u64], cx: &mut App) {
    background.update(cx, |background, cx| {
        for key in keys {
            background.stop(*key, cx);
        }
    });
}

/// The status bar's popover: each server agents left running, by project,
/// with where it serves and Stop.
pub fn render_list(cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let background = background::background(cx);
    let mut rows: Vec<(String, SharedString, SharedString, Option<SharedString>, u64)> = background
        .read(cx)
        .agents_running()
        .map(|process| {
            let project = crate::spending::project_name(&process.cwd.to_string_lossy());
            (project, name_of(process), process.command.clone(), process.address(), process.key)
        })
        .collect();
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    let count = rows.len();
    let mut list = div().flex().flex_col().py(px(6.)).px(px(14.));
    let mut last_project: Option<String> = None;
    for (project, name, command, address, key) in rows {
        if last_project.as_ref() != Some(&project) {
            list = list.child(
                div()
                    .pt(px(6.))
                    .pb(px(2.))
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.text_secondary)
                    .child(project.clone()),
            );
            last_project = Some(project);
        }
        let stopper = background.clone();
        list = list.child(
            div()
                .id(("server-row", key))
                .flex()
                .items_center()
                .gap(px(8.))
                .py(px(4.))
                .child(crate::kit::dot(t.green))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .child(div().truncate().text_size(px(12.5)).text_color(t.text).child(match &address {
                            Some(address) => format!("{name} · {address}"),
                            None => name.to_string(),
                        }))
                        .child(div().truncate().text_size(px(11.5)).text_color(t.text_muted).child(command)),
                )
                .child(Btn::new(("server-stop", key), "Stop").small().on_click(move |_, _, cx| stop(&stopper, &[key], cx))),
        );
    }
    div()
        .flex()
        .flex_col()
        .w(px(WIDTH))
        .bg(t.raised_bg)
        .border_1()
        .border_color(t.veil(0x1f))
        .rounded(px(12.))
        .shadow(vec![t.drop_shadow(16., 40., 0xb0)])
        .overflow_hidden()
        .child(
            div()
                .py(px(12.))
                .px(px(14.))
                .border_b_1()
                .border_color(t.veil(0x0f))
                .text_size(px(15.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.text)
                .child(running(count)),
        )
        // The last one stopped while the popover was open.
        .child(list.when(count == 0, |list| list.child(div().py(px(4.)).text_size(px(12.5)).text_color(t.text_muted).child("None left"))))
        .child(
            div()
                .py(px(10.))
                .px(px(14.))
                .border_t_1()
                .border_color(t.veil(0x0f))
                .text_size(px(11.5))
                .text_color(t.text_muted)
                .child("Agents started these for you to open. They stop when their chat closes or dove quits."),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    // `gpui_kit::*` brings gpui's `test` macro; keep the built-in one.
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn the_lines_say_how_many_and_where() {
        assert_eq!(still_running(1, &["localhost:8731".into()]), "1 server still running · localhost:8731");
        assert_eq!(still_running(2, &["localhost:8731".into(), "localhost:5173".into()]), "2 servers still running · localhost:8731, localhost:5173");
        assert_eq!(still_running(1, &[]), "1 server still running");
        assert_eq!(running(1), "1 server running");
        assert_eq!(running(3), "3 servers running");
    }
}
