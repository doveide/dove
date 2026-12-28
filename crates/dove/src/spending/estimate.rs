//! "Before a big task" (sheet 156515): when a new task looks like earlier
//! tasks that cost more than the per-task limit, Dove asks before it
//! starts: what it may cost, the folder its prompt names and how many
//! files are in it, what the similar tasks cost, and a limit for this task.
//! "Start with $1" starts it under Settings' limit, "Start with $3" under
//! its own; × doesn't start it. The estimate comes from what earlier tasks
//! with like titles cost (the answers [`super::refresh`] read); with fewer
//! than three of them, nothing is asked.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::*;

use super::{Use, usd_short};
use crate::{
    agents::{AgentSession, AgentStore},
    display_fmt::format_cost,
    kit::{Btn, Control as _},
    theme::tokens,
};

/// What a task like the new one may cost.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Estimate {
    /// The middle of what the similar tasks cost.
    pub about: f64,
    /// The range most of them fell in.
    pub low: f64,
    pub high: f64,
}

/// Words that say nothing about what a task is.
const FILLER: &[&str] = &[
    "the", "and", "for", "with", "into", "from", "that", "this", "then", "than", "them", "they", "make", "add", "fix", "use", "all", "new",
    "get", "set", "its", "our", "your", "you", "can", "should", "please", "also", "out", "over", "under", "about", "after", "before",
    "when", "where", "what", "which", "whole", "every", "each", "some", "any", "not", "but", "are", "was", "were", "have", "has", "had",
    "will", "would", "could", "there", "here", "via", "per",
];

/// The words of `text` that say what it is about: lower case, three
/// letters or more, no filler.
pub fn words(text: &str) -> HashSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| word.chars().count() >= 3)
        .map(str::to_lowercase)
        .filter(|word| !FILLER.contains(&word.as_str()))
        .collect()
}

/// Whether two tasks are alike: they share three words, or two that make
/// at least a third of the shorter one's.
fn alike(a: &HashSet<String>, b: &HashSet<String>) -> bool {
    let shared = a.intersection(b).count();
    shared >= 3 || (shared >= 2 && shared * 3 >= a.len().min(b.len()))
}

/// `sorted`'s value at `q` (0 to 1), between neighbours.
fn quantile(sorted: &[f64], q: f64) -> f64 {
    let at = q * (sorted.len() - 1) as f64;
    let (below, above) = (at.floor() as usize, at.ceil() as usize);
    sorted[below] + (sorted[above] - sorted[below]) * (at - below as f64)
}

/// What a task given `prompt` may cost, from what earlier tasks (`(title,
/// cost)`) like it cost; `None` with fewer than three alike.
pub fn estimate(prompt: &str, tasks: &[(String, f64)]) -> Option<Estimate> {
    let asked = words(prompt);
    let mut costs: Vec<f64> =
        tasks.iter().filter(|(title, cost)| *cost > 0. && alike(&asked, &words(title))).map(|(_, cost)| *cost).collect();
    if costs.len() < 3 {
        return None;
    }
    costs.sort_by(f64::total_cmp);
    Some(Estimate { about: quantile(&costs, 0.5), low: quantile(&costs, 0.25), high: quantile(&costs, 0.75) })
}

/// Each earlier task with its title and what it cost in all.
pub fn task_costs(uses: &[Use]) -> Vec<(String, f64)> {
    let mut tasks: Vec<(&str, String, f64)> = Vec::new();
    for used in uses {
        match tasks.iter_mut().find(|(task, _, _)| *task == used.task) {
            Some((_, _, cost)) => *cost += used.cost,
            None => tasks.push((&used.task, used.title.clone(), used.cost)),
        }
    }
    tasks.into_iter().map(|(_, title, cost)| (title, cost)).collect()
}

/// Folders never looked into for the one a prompt names.
const SKIP: &[&str] = &["target", "node_modules", ".git", ".dove", "dist", "build", "vendor"];
/// How deep, and how many entries at most, the search for that folder and
/// the count of its files go (a prompt is being started: keep it quick).
const DEPTH: usize = 4;
const MOST: usize = 20_000;

/// The folder under `root` the prompt names ("the whole settings crate":
/// `settings`), and how many files it holds.
pub fn named_folder(prompt: &str, root: &Path) -> Option<(PathBuf, usize)> {
    let asked = words(prompt);
    let mut queue: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];
    let mut seen = 0;
    while let Some((dir, depth)) = queue.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            seen += 1;
            if seen > MOST {
                return None;
            }
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_lowercase();
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) || SKIP.contains(&name.as_str()) || name.starts_with('.') {
                continue;
            }
            if asked.contains(&name) {
                return Some((path.clone(), count_files(&path)));
            }
            if depth + 1 < DEPTH {
                queue.insert(0, (path, depth + 1));
            }
        }
    }
    None
}

fn count_files(dir: &Path) -> usize {
    let mut count = 0;
    let mut queue = vec![dir.to_path_buf()];
    while let Some(dir) = queue.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let name = entry.file_name();
            if SKIP.contains(&name.to_string_lossy().as_ref()) {
                continue;
            }
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => queue.push(entry.path()),
                Ok(_) => count += 1,
                Err(_) => {}
            }
            if count >= MOST {
                return count;
            }
        }
    }
    count
}

/// The limit the dialog offers first: what the task may cost, in whole
/// dollars, above Settings' limit.
pub fn offered(about: f64, usual: f64) -> f64 {
    about.ceil().max(usual.floor() + 1.)
}

/// What the dialog says: "“port the whole settings crate to the new
/// format” touches 38 files. Similar tasks cost $1.80 to $3.10. Your
/// per-task limit is $1."
pub fn words_of(prompt: &str, files: Option<usize>, estimate: Estimate, usual: f64) -> String {
    let line = prompt.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or_default();
    let quote: String =
        if line.chars().count() > 80 { format!("{}…", line.chars().take(79).collect::<String>().trim_end()) } else { line.to_owned() };
    let range = format!("{} to {}", format_cost(estimate.low), format_cost(estimate.high));
    let limit = format!("Your per-task limit is {}.", usd_short(usual));
    match files {
        Some(1) => format!("\u{201c}{quote}\u{201d} touches 1 file. Similar tasks cost {range}. {limit}"),
        Some(files) => format!("\u{201c}{quote}\u{201d} touches {files} files. Similar tasks cost {range}. {limit}"),
        None => format!("Tasks like \u{201c}{quote}\u{201d} cost {range}. {limit}"),
    }
}

/// A task waiting for the dialog's answer.
struct Pending {
    window: AnyWindowHandle,
    session: Entity<AgentSession>,
    prompt: String,
    attachments: Vec<dove_agents::Attachment>,
    text: String,
    about: f64,
    usual: f64,
    /// The limit for this task, as the stepper says.
    limit: f64,
}

#[derive(Default)]
struct Asking(Option<Pending>);

impl Global for Asking {}

/// Before `session` is given `prompt`: ask first when the task looks like
/// costing more than the per-task limit (`true`: the dialog has the prompt
/// now and starts the task, or not). Only for a paid model, with a
/// per-task limit set and enough similar tasks to tell.
pub fn ask_first(
    session: &Entity<AgentSession>,
    prompt: &str,
    attachments: &[dove_agents::Attachment],
    root: &Path,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let Some(usual) = super::task_limit(cx) else { return false };
    if !crate::tasks::budget::paid(session.read(cx), cx) || cx.try_global::<Asking>().is_some_and(|asking| asking.0.is_some()) {
        return false;
    }
    let Some(estimate) = estimate(prompt, &task_costs(super::uses(cx))) else { return false };
    if estimate.about <= usual {
        return false;
    }
    let files = named_folder(prompt, root).map(|(_, files)| files);
    cx.set_global(Asking(Some(Pending {
        window: window.window_handle(),
        session: session.clone(),
        prompt: prompt.to_owned(),
        attachments: attachments.to_vec(),
        text: words_of(prompt, files, estimate, usual),
        about: estimate.about,
        usual,
        limit: offered(estimate.about, usual),
    })));
    window.refresh();
    true
}

/// Start the waiting task, under its own `limit` (None: Settings').
fn start(limit: Option<f64>, cx: &mut App) {
    let Some(pending) = cx.default_global::<Asking>().0.take() else { return };
    if let Some(limit) = limit {
        super::set_limit_of(&pending.session, limit, cx);
    }
    crate::ai::queue::prompt_or_wait(&pending.session, pending.prompt, pending.attachments, cx);
    cx.refresh_windows();
}

/// ×: the task doesn't start.
fn dismiss(cx: &mut App) {
    let Some(pending) = cx.default_global::<Asking>().0.take() else { return };
    AgentStore::global(cx).update(cx, |store, cx| store.close(&pending.session, cx));
    cx.refresh_windows();
}

fn step(by: f64, cx: &mut App) {
    if let Some(pending) = cx.default_global::<Asking>().0.as_mut() {
        pending.limit = (pending.limit + by).max(1.);
    }
    cx.refresh_windows();
}

/// The dialog, over the window that started the task.
pub fn overlay(window: &Window, cx: &App) -> Option<AnyElement> {
    let pending = cx.try_global::<Asking>()?.0.as_ref().filter(|pending| pending.window == window.window_handle())?;
    let t = tokens(cx);
    let today = super::today(cx);
    let used = match super::daily_limit(cx) {
        Some(limit) => format!("Today: {} of {} used", format_cost(today), usd_short(limit)),
        None => format!("Today: {} used", format_cost(today)),
    };
    let (limit, usual) = (pending.limit, pending.usual);
    let stepper_button = |id: &'static str, icon: IconName, size: f32, by: f64| {
        div()
            .id(id)
            .control(accesskit::Role::Button, if by < 0. { "Lower the limit" } else { "Raise the limit" }, &t)
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(26.))
            .cursor_pointer()
            .hover(|this| this.bg(t.surface_hover))
            .child(Icon::new(icon).size(px(size)).text_color(t.text_secondary))
            .on_click(move |_, _, cx| step(by, cx))
    };
    let stepper = div()
        .flex()
        .flex_none()
        .items_center()
        .h(px(28.))
        .bg(t.surface_subtle)
        .border_1()
        .border_color(t.border_default)
        .rounded(px(6.))
        .overflow_hidden()
        .child(stepper_button("estimate-less", IconName::Minus, 16., -1.))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(4.))
                .h(px(26.))
                .px(px(8.))
                .border_l_1()
                .border_r_1()
                .border_color(t.border_subtle)
                .child(div().text_size(px(12.5)).text_color(t.text).child(usd_short(limit)))
                .child(div().text_size(px(11.5)).text_color(t.text_muted).child("this task")),
        )
        .child(stepper_button("estimate-more", IconName::Plus, 15., 1.));
    let card = div()
        .id("estimate")
        .occlude()
        .flex()
        .flex_col()
        .w(px(460.))
        .bg(t.raised_bg)
        .border_1()
        .border_color(t.border_default)
        .rounded(px(14.))
        .shadow(vec![t.drop_shadow(20., 50., 0xc0)])
        .overflow_hidden()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .h(px(52.))
                .pl(px(18.))
                .pr(px(14.))
                .border_b_1()
                .border_color(t.border_subtle)
                .child(Icon::new(IconName::Wallet).size(px(15.)).text_color(t.yellow))
                .child(
                    div()
                        .text_size(px(15.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text)
                        .child(format!("This task may cost about {}", format_cost(pending.about))),
                )
                .child(div().flex_1())
                .child(
                    div()
                        .id("estimate-close")
                        .control(accesskit::Role::Button, "Dismiss", &t)
                        .cursor_pointer()
                        .child(Icon::new(IconName::X).size(px(16.)).text_color(t.text_secondary))
                        .on_click(|_, _, cx| dismiss(cx)),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(16.))
                .pt(px(18.))
                .px(px(20.))
                .pb(px(20.))
                .child(div().text_size(px(12.5)).line_height(px(19.)).text_color(t.text_secondary).child(pending.text.clone()))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(div().text_size(px(12.5)).text_color(t.text).child("Limit for this task"))
                        .child(div().flex_1())
                        .child(stepper),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .pt(px(12.))
                .pb(px(12.))
                .pl(px(20.))
                .pr(px(16.))
                .border_t_1()
                .border_color(t.border_subtle)
                .child(div().text_size(px(11.5)).text_color(t.text_muted).child(used))
                .child(div().flex_1())
                .child(
                    Btn::new("estimate-usual", format!("Start with {}", usd_short(usual))).outline().on_click(|_, _, cx| start(None, cx)),
                )
                .child(
                    Btn::new("estimate-own", format!("Start with {}", usd_short(limit)))
                        .primary()
                        .on_click(move |_, _, cx| start(Some(limit), cx)),
                ),
        );
    Some(
        div()
            .id("estimate-scrim")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(t.scrim)
            .occlude()
            .child(card)
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use super::*;

    fn tasks() -> Vec<(String, f64)> {
        vec![
            ("Port the editor settings to the new format".into(), 1.8),
            ("port settings crate to the new registry format".into(), 2.4),
            ("Move the settings format to flat keys".into(), 3.1),
            ("settings format: port the terminal page".into(), 2.2),
            ("fix the gutter debounce".into(), 0.3),
            ("Port the keymap settings format".into(), 0.),
        ]
    }

    #[test]
    fn like_tasks_tell_what_a_new_one_may_cost() {
        let estimate = estimate("port the whole settings crate to the new format", &tasks()).unwrap();
        assert!((estimate.about - 2.3).abs() < 1e-9, "the middle of 1.8, 2.2, 2.4 and 3.1: {estimate:?}");
        assert!(estimate.low < estimate.about && estimate.about < estimate.high);
        // The unpaid one alike (a local model) says nothing about the price.
        assert_eq!(estimate.low, quantile(&[1.8, 2.2, 2.4, 3.1], 0.25));
        assert_eq!(super::estimate("make the gutter debounce configurable", &tasks()), None, "one alike is not enough");
    }

    #[test]
    fn the_dialog_says_what_it_knows() {
        let estimate = Estimate { about: 2.4, low: 1.8, high: 3.1 };
        assert_eq!(
            words_of("port the whole settings crate to the new format", Some(38), estimate, 1.),
            "\u{201c}port the whole settings crate to the new format\u{201d} touches 38 files. Similar tasks cost $1.80 to $3.10. Your per-task limit is $1."
        );
        assert!(words_of("port it", None, estimate, 1.).starts_with("Tasks like \u{201c}port it\u{201d} cost $1.80"));
        assert_eq!(offered(2.4, 1.), 3.);
        assert_eq!(offered(0.6, 1.5), 2., "always above the usual limit");
    }

    #[test]
    fn the_named_folder_is_found_and_its_files_counted() {
        let root = std::env::temp_dir().join(format!("dove-estimate-{}", std::process::id()));
        let settings = root.join("crates").join("settings").join("src");
        std::fs::create_dir_all(&settings).unwrap();
        std::fs::create_dir_all(root.join("target").join("settings")).unwrap();
        for name in ["lib.rs", "store.rs", "registry.rs"] {
            std::fs::write(settings.join(name), "").unwrap();
        }
        let found = named_folder("port the whole settings crate to the new format", &root);
        std::fs::remove_dir_all(&root).unwrap();
        let (folder, files) = found.unwrap();
        assert!(folder.ends_with("crates/settings") || folder.ends_with("crates\\settings"), "{folder:?}");
        assert_eq!(files, 3);
    }
}
