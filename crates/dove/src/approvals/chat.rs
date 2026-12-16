//! What came of a request, in the chat where the call was (sheet 149755
//! "After you say no", "Stopped by a Never rule"): "You said no to cargo
//! bench" with your reason, the agent's next step following under it; and
//! the red card of a call a Never rule stopped without asking, with Allow
//! this once and Edit the rule.

use dove_agent::permissions::rules::{self, Effect, Rule, Target};
use dove_agents::{Item, ToolCall, ToolStatus};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::*;

use crate::{
    agents::AgentSession,
    kit::{Role, role_icon},
    theme::{tokens, with_alpha},
};

/// How a call that asked (or would have) ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// You said no, with your reason if you gave one.
    SaidNo(Option<String>),
    /// A Never rule stopped it: the rule's pattern, or the kind of action
    /// set to Never in Settings › Agents.
    Stopped(String),
}

/// What became of `call`, if it was answered no or stopped by a rule.
pub fn outcome(call: &ToolCall) -> Option<Outcome> {
    if call.status != ToolStatus::Failed {
        return None;
    }
    let output = call.output.trim_start();
    if let Some(reason) = dove_agent::approval::said_no(output) {
        return Some(Outcome::SaidNo(Some(reason.to_owned())));
    }
    if output.starts_with(dove_agent::approval::DENIED) {
        return Some(Outcome::SaidNo(None));
    }
    if let Some(pattern) = rules::refused_pattern(output) {
        return Some(Outcome::Stopped(pattern.to_owned()));
    }
    ["Agents", "Binary analysis"]
        .iter()
        .find_map(|page| output.split_once(&format!(" is set to Never in Settings › {page}")))
        .map(|(doing, _)| Outcome::Stopped(doing.to_lowercase()))
}

/// A call's command line, from its title (`$ cargo bench …`).
fn command_of(call: &ToolCall) -> String {
    call.title.trim().trim_start_matches("$ ").to_owned()
}

/// The program and its subcommand: "cargo bench".
pub fn program(command: &str) -> String {
    let mut words = command.split_whitespace();
    let first = words.next().unwrap_or_default();
    match words.next() {
        Some(second) if !second.starts_with('-') && !second.contains(['/', '\\', '.']) => format!("{first} {second}"),
        _ => first.to_owned(),
    }
}

/// What you said no to, for a sentence: a command's program and
/// subcommand ("cargo bench"); a chain (`a && b`), its line, cut short.
fn refused(command: &str) -> String {
    /// Characters of a chain shown.
    const CHARS: usize = 60;
    if !command.contains(['&', '|', ';']) {
        return program(command);
    }
    let line = command.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(CHARS) {
        Some((at, _)) => format!("{}…", line[..at].trim_end()),
        None => line,
    }
}

/// What a rule names, for a sentence: `rm -rf *` → `rm -rf`.
fn named(pattern: &str) -> &str {
    pattern.strip_suffix(" *").unwrap_or(pattern)
}

/// What the agent ran after `items[item]`: its next command's program.
pub fn next_program(items: &[Item], item: usize) -> Option<String> {
    items.get(item + 1..)?.iter().find_map(|item| match item {
        Item::Tool(next) if next.kind == dove_agents::ToolKind::Execute => Some(program(&command_of(next))),
        _ => None,
    })
}

/// The outcome of `call`, drawn. `task` is the task's session (the
/// chat's), `agent` the agent whose call it was (`None`: the lead), `next`
/// what it ran next, `at` when the call came.
pub fn render_outcome(
    task: &Entity<AgentSession>,
    call: &ToolCall,
    next: Option<String>,
    agent: Option<&str>,
    at: Option<std::time::SystemTime>,
    cx: &mut App,
) -> AnyElement {
    let Some(outcome) = outcome(call) else { return div().into_any_element() };
    let t = tokens(cx);
    let command = command_of(call);
    match outcome {
        Outcome::SaidNo(reason) => h_flex()
            .w_full()
            .gap(px(7.))
            .py(px(8.))
            .px(px(10.))
            .rounded(px(8.))
            .bg(t.veil(0x0a))
            .child(Icon::new(IconName::X).size(px(16.)).text_color(t.text_muted))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(px(12.))
                            .line_height(px(15.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text)
                            .child(format!("You said no to {}", refused(&command))),
                    )
                    .children(reason.map(|reason| {
                        div().text_size(px(11.5)).line_height(px(16.)).text_color(t.text_muted).child(format!("\u{201c}{reason}\u{201d}"))
                    })),
            )
            .into_any_element(),
        Outcome::Stopped(pattern) => {
            let found = agent.and_then(|name| crate::tasks::find_agent(task.read(cx).subagents(), name));
            let (role, name) = match found {
                Some(found) => (crate::tasks::agent_role(found), found.name.clone()),
                None => (Role::Ai, "AI".to_owned()),
            };
            let rule_pattern = pattern.contains(' ') || pattern.ends_with('*');
            let said = if rule_pattern {
                format!("Your rule says {} is never allowed. {name} was told no", named(&pattern))
            } else {
                format!("Your settings say {pattern} is never allowed. {name} was told no")
            };
            let said = match next {
                Some(next) => format!("{said} and ran {next} instead."),
                None => format!("{said}."),
            };
            let when = at.and_then(|at| at.elapsed().ok()).map_or_else(|| "just now".to_owned(), super::ago);
            let task_name = crate::tasks::title(task.read(cx));
            let once = {
                let (task, agent, command) = (task.clone(), agent.map(str::to_owned), command.clone());
                move |_: &ClickEvent, window: &mut Window, cx: &mut App| allow_once(&task, agent.as_deref(), &command, window, cx)
            };
            let edit = {
                let pattern = rule_pattern.then(|| pattern.clone());
                move |_: &ClickEvent, window: &mut Window, cx: &mut App| crate::pages::settings::rules::open(pattern.clone(), window, cx)
            };
            v_flex()
                .w_full()
                .gap(px(8.))
                .child(
                    h_flex()
                        .gap(px(7.))
                        .px(px(2.))
                        .child(role_icon(role, if role == Role::Worker { 13. } else { 15. }, &t))
                        .child(div().text_size(px(12.)).line_height(px(15.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(name))
                        .child(div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(format!("in {task_name}"))),
                )
                .child(
                    v_flex()
                        .w_full()
                        .gap(px(8.))
                        .p(px(10.))
                        .rounded(px(8.))
                        .bg(with_alpha(t.red, 0x0f))
                        .border_1()
                        .border_color(with_alpha(t.red, 0x4d))
                        .child(
                            h_flex()
                                .w_full()
                                .gap(px(6.))
                                .child(Icon::new(IconName::Ban).size(px(15.)).text_color(t.red))
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .line_height(px(15.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(t.text)
                                        .child("Stopped by your rule"),
                                )
                                .child(div().flex_1())
                                .child(div().text_size(px(11.)).text_color(t.text_muted).child(when)),
                        )
                        .child(
                            div()
                                .w_full()
                                .py(px(5.))
                                .px(px(8.))
                                .rounded(px(6.))
                                .bg(t.shade(0x47))
                                .font_family(t.mono_font.clone())
                                .text_size(px(11.5))
                                .line_height(px(15.))
                                .text_color(t.text)
                                .child(command.clone()),
                        )
                        .child(div().w_full().text_size(px(12.)).line_height(px(17.)).text_color(t.text_secondary).child(said))
                        .child(
                            h_flex()
                                .w_full()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .id(SharedString::from(format!("stopped-once-{}-{}", agent.unwrap_or("lead"), call.id)))
                                        .text_size(px(12.))
                                        .line_height(px(15.))
                                        .text_color(t.text_muted)
                                        .cursor_pointer()
                                        .hover(|this| this.text_color(t.text))
                                        .child("Allow this once")
                                        .on_click(once),
                                )
                                .child(div().flex_1())
                                .child(
                                    div()
                                        .id(SharedString::from(format!("stopped-edit-{}-{}", agent.unwrap_or("lead"), call.id)))
                                        .text_size(px(12.))
                                        .line_height(px(15.))
                                        .text_color(t.blue)
                                        .cursor_pointer()
                                        .child("Edit the rule")
                                        .on_click(edit),
                                ),
                        ),
                )
                .into_any_element()
        }
    }
}

/// Let `command` run once after a Never rule stopped it (a one-time rule
/// in the user's own file, used up by the next call of it), and tell the
/// agent (`None`: the lead) it may run it now.
fn allow_once(task: &Entity<AgentSession>, agent: Option<&str>, command: &str, window: &mut Window, cx: &mut App) {
    let mut rule =
        Rule::new(Target::Command, Effect::Allow, vec![command.to_owned()], Some(crate::tasks::title(task.read(cx)).to_string()));
    rule.once = true;
    let Some(agent_dir) = dove_agents::native::agent_dir() else {
        crate::workspace::notify(window, cx, crate::project::NoticeLevel::Error, "Couldn't allow it: dove's folder isn't found.");
        return;
    };
    if let Err(error) = rules::add(&rules::user_file(&agent_dir), rule) {
        crate::workspace::notify(window, cx, crate::project::NoticeLevel::Error, format!("Couldn't allow it: {error}"));
        return;
    }
    let text = format!("You may run `{command}` once now, if you still need it: the user allowed it this once.");
    task.update(cx, |task, cx| match agent {
        Some(name) => {
            task.command(dove_agents::Command::Message { to: name.into(), text, attachments: Vec::new() }, cx);
        }
        None => task.steer(text, Vec::new(), cx),
    });
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use super::*;

    fn failed(output: &str) -> ToolCall {
        ToolCall {
            id: "t1".into(),
            kind: dove_agents::ToolKind::Execute,
            title: "$ rm -rf target/".into(),
            status: ToolStatus::Failed,
            output: output.into(),
            locations: Vec::new(),
            diff: None,
            duration: None,
            card: None,
            input: None,
            exit: None,
        }
    }

    #[test]
    fn outcomes_are_read_from_the_runtimes_words() {
        assert_eq!(outcome(&failed(&dove_agent::approval::denied(Some("Too slow.")))), Some(Outcome::SaidNo(Some("Too slow.".into()))));
        assert_eq!(outcome(&failed(dove_agent::approval::DENIED)), Some(Outcome::SaidNo(None)));
        assert_eq!(outcome(&failed(&rules::refusal("rm -rf *"))), Some(Outcome::Stopped("rm -rf *".into())));
        assert_eq!(
            outcome(&failed(&dove_agent::permissions::refusal(dove_agent::permissions::Category::Delete))),
            Some(Outcome::Stopped("deleting files".into()))
        );
        assert_eq!(outcome(&failed("error: no such file")), None);
        let mut ran = failed(dove_agent::approval::DENIED);
        ran.status = ToolStatus::Done;
        assert_eq!(outcome(&ran), None, "only a call that didn't run");
    }

    #[test]
    fn programs_keep_their_subcommand() {
        assert_eq!(program("cargo bench -p dove-git gutter"), "cargo bench");
        assert_eq!(program("rm -rf target/"), "rm");
        assert_eq!(program("python ./x.py"), "python");
        assert_eq!(named("rm -rf *"), "rm -rf");
    }

    #[test]
    fn a_refused_chain_is_named_by_its_line() {
        assert_eq!(refused("cargo bench -p dove-git"), "cargo bench");
        assert_eq!(refused("python3 notes.py && cat notes.json"), "python3 notes.py && cat notes.json");
        let long = "python3 -m py_compile notes.py && python3 notes.py add 'buy milk' && echo done && cat notes.json";
        assert_eq!(refused(long), "python3 -m py_compile notes.py && python3 notes.py add 'buy…");
    }
}
