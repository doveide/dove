//! "Use dove's own flows and rules?": a project's own flows that start on
//! their own (`.dove/flows`) and its rules that let agents work without
//! asking (`.dove/permissions.json`, `agents.allowed_commands` in
//! `.dove/settings.json`) stay off until the user says yes for the project
//! ([`dove_agent::permissions::trust`]). Asked once per project when dove
//! finds them in an open project, and when the user picks a rule for the
//! project while its own are off. Use them / Keep them off is kept; × and
//! Esc leave it unanswered (asked again the next time dove starts).
//! Settings › Projects changes the answer.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

use dove_agent::permissions::{self, rules, trust};
use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::*;

use super::{Look, button, dialog};
use crate::theme::tokens;

/// What a project's own files do once the user says yes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Brings {
    /// The flows that start on their own (on a file save, a schedule, …).
    pub flows: Vec<String>,
    /// Commands agents may run without asking.
    pub commands: Vec<String>,
    /// Websites agents may reach without asking.
    pub sites: Vec<String>,
    /// Kinds of action agents may take without asking ("edit files").
    pub kinds: Vec<&'static str>,
}

impl Brings {
    pub fn is_empty(&self) -> bool {
        self.flows.is_empty() && self.commands.is_empty() && self.sites.is_empty() && self.kinds.is_empty()
    }
}

/// What the project at `root` brings: `flows` (the names of its flows that
/// start on their own) and what its rules allow.
pub fn brings(root: &Path, flows: Vec<String>) -> Brings {
    let mut out = Brings { flows, ..Brings::default() };
    for rule in rules::load(&rules::project_file(root)).iter().filter(|rule| rule.effect == rules::Effect::Allow && !rule.once) {
        match rule.target {
            rules::Target::Command => out.commands.extend(rule.patterns.iter().cloned()),
            rules::Target::Site => out.sites.extend(rule.patterns.iter().cloned()),
        }
    }
    let project = permissions::project_rules(root);
    out.commands.extend(project.commands.iter().cloned());
    let kinds = [
        (project.edit, "edit files"),
        (project.run, "run commands"),
        (project.delete, "delete files"),
        (project.internet, "use the internet"),
        (project.publish, "push or publish"),
    ];
    out.kinds = kinds.into_iter().filter(|(policy, _)| *policy == Some(dove_agent::Policy::Allow)).map(|(_, kind)| kind).collect();
    for list in [&mut out.flows, &mut out.commands, &mut out.sites] {
        let mut seen = HashSet::new();
        list.retain(|item| seen.insert(item.clone()));
    }
    out
}

/// The question's lines, one per kind of thing.
pub fn lines(brings: &Brings) -> Vec<(IconName, String)> {
    let mut out = Vec::new();
    if !brings.flows.is_empty() {
        out.push((IconName::Workflow, format!("Start flows on their own, on a file save or a schedule: {}", brings.flows.join(", "))));
    }
    if !brings.kinds.is_empty() {
        out.push((IconName::ShieldCheck, format!("Let agents {} without asking", brings.kinds.join(", "))));
    }
    if !brings.commands.is_empty() {
        out.push((IconName::Terminal, format!("Let agents run without asking: {}", brings.commands.join(", "))));
    }
    if !brings.sites.is_empty() {
        out.push((IconName::Globe, format!("Let agents reach without asking: {}", brings.sites.join(", "))));
    }
    out
}

fn name(root: &Path) -> String {
    root.file_name().map_or_else(|| root.display().to_string(), |name| name.to_string_lossy().into_owned())
}

/// The projects asked about since dove started, and whether the question
/// is on screen.
#[derive(Default)]
struct Asked {
    roots: HashSet<PathBuf>,
    open: bool,
}

impl Global for Asked {}

/// Ask about the open project at `root`, which brings `brings` and hasn't
/// been answered: once per project while dove runs.
pub fn offer(root: PathBuf, brings: Brings, cx: &mut App) {
    let asked = cx.default_global::<Asked>();
    if brings.is_empty() || asked.open || !asked.roots.insert(root.clone()) {
        return;
    }
    cx.defer(move |cx| show(root, brings, cx));
}

/// The user picked a rule for the project at `root` that its own rules
/// being off would leave unused: ask, or say how to turn them on when the
/// user said no before.
pub fn check(root: &Path, window: &mut Window, cx: &mut App) {
    let Some(agent_dir) = dove_agents::native::agent_dir() else { return };
    match trust::answer(&agent_dir, root) {
        Some(true) => {}
        Some(false) => {
            let text =
                format!("Saved, but {}'s own rules are off, so it doesn't apply there yet. Settings › Projects turns them on.", name(root));
            crate::workspace::notify(window, cx, crate::project::NoticeLevel::Info, text);
        }
        None => {
            let flows = dove_flow::project::list(root)
                .into_iter()
                .filter_map(|(_, flow)| flow.ok())
                .filter(crate::flow_triggers::starts_on_its_own)
                .map(|flow| flow.name)
                .collect();
            let brings = brings(root, flows);
            if !brings.is_empty() && !cx.default_global::<Asked>().open {
                cx.default_global::<Asked>().roots.insert(root.to_path_buf());
                cx.defer({
                    let root = root.to_path_buf();
                    move |cx| show(root, brings, cx)
                });
            }
        }
    }
}

/// Keep the answer for `root` and arm or drop its flows' triggers.
pub fn answer(root: &Path, yes: bool, cx: &mut App) {
    if let Some(dir) = dove_agents::native::agent_dir()
        && let Err(error) = trust::set(&dir, root, yes)
    {
        log::warn!("the answer for {} isn't kept: {error}", root.display());
    }
    crate::flow_triggers::rearm(cx);
}

fn show(root: PathBuf, brings: Brings, cx: &mut App) {
    let Some(handle) = cx.active_window().or_else(|| cx.windows().first().copied()) else { return };
    let _ = handle.update(cx, |_, window, cx| {
        cx.default_global::<Asked>().open = true;
        let view = cx.new(|_| Question { root, brings });
        dialog::show_closing(view.into(), 480., 150., Some(Box::new(|cx: &mut App| cx.default_global::<Asked>().open = false)), window, cx);
    });
}

struct Question {
    root: PathBuf,
    brings: Brings,
}

impl Question {
    fn answer(&self, yes: bool, cx: &mut App) {
        answer(&self.root, yes, cx);
        dialog::close(cx);
    }
}

impl Render for Question {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let line = |icon: IconName, words: String| {
            div()
                .flex()
                .items_start()
                .gap(px(7.))
                .child(Icon::new(icon).size(px(13.)).flex_none().mt(px(2.)).text_color(t.text_secondary))
                .child(div().flex_1().min_w_0().text_size(px(12.5)).line_height(px(17.)).text_color(t.text).child(words))
        };
        let name = name(&self.root);
        div()
            .flex()
            .flex_col()
            .child(dialog::head_with(IconName::ShieldCheck, 15., Some(t.yellow), format!("Use {name}'s own flows and rules?"), 15., cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(16.))
                    .pt(px(18.))
                    .px(px(20.))
                    .pb(px(20.))
                    .child(div().text_size(px(12.5)).line_height(px(18.)).text_color(t.text_secondary).child(format!(
                        "{name} has settings of its own in its .dove folder. Until you say yes, they stay off. With them on, dove will:"
                    )))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(5.))
                            .children(lines(&self.brings).into_iter().map(|(icon, words)| line(icon, words))),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(7.))
                            .child(Icon::new(IconName::Lock).size(px(15.)).text_color(t.text_muted))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(t.text_muted)
                                    .child("Its Never rules apply either way. Settings › Projects changes this later."),
                            ),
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
                    .child(div().flex_1())
                    .child(
                        button("project-trust-off", "Keep them off", Look::Outline, &t)
                            .on_click(cx.listener(|this, _, _, cx| this.answer(false, cx))),
                    )
                    .child(
                        button("project-trust-on", "Use them", Look::Light, &t)
                            .on_click(cx.listener(|this, _, _, cx| this.answer(true, cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn the_question_lists_what_a_project_would_do() {
        let root = std::env::temp_dir().join(format!("dove-project-trust-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let file = rules::project_file(&root);
        let rule = |target, effect, pattern: &str| rules::Rule::new(target, effect, vec![pattern.to_owned()], None);
        rules::add(&file, rule(rules::Target::Command, rules::Effect::Allow, "cargo bench *")).unwrap();
        rules::add(&file, rule(rules::Target::Command, rules::Effect::Deny, "git clean *")).unwrap();
        rules::add(&file, rule(rules::Target::Site, rules::Effect::Allow, "docs.rs")).unwrap();
        let settings = r#"{ "agents.allowed_commands": ["make *", "cargo bench *"], "agents.allow.run": "allow", "agents.allow.delete": "deny", "agents.allow.push": "allow" }"#;
        std::fs::write(root.join(".dove").join("settings.json"), settings).unwrap();
        let found = brings(&root, vec!["Review on save".to_owned()]);
        assert_eq!(found.commands, ["cargo bench *", "make *"], "allows only, each once");
        assert_eq!(found.sites, ["docs.rs"]);
        let words: Vec<String> = lines(&found).into_iter().map(|(_, words)| words).collect();
        assert_eq!(
            words,
            [
                "Start flows on their own, on a file save or a schedule: Review on save",
                "Let agents run commands, push or publish without asking",
                "Let agents run without asking: cargo bench *, make *",
                "Let agents reach without asking: docs.rs",
            ]
        );
        assert!(brings(&root.join("elsewhere"), Vec::new()).is_empty(), "nothing to ask about");
        let _ = std::fs::remove_dir_all(&root);
    }
}
