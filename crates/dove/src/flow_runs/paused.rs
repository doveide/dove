//! A task that can't go on (frame 151255, sheet 151912): a key stopped
//! working, the provider is down, dove is offline, the input is too much
//! for the model, the model was retired. The agent paused where it was
//! (`dove_agent::agent_loop::pausing`), its work kept; this draws the red
//! "Paused at Reverser" card with the ways to keep going (the same model
//! through another provider that is connected, a new key, another model,
//! keep waiting, stop and keep what's done), the board's banner when a key
//! stopped working for several tasks, and the card's "Paused: …" line.
//!
//! The approval's id contains `pause-`; its detail is why on the first line
//! and what the provider said on the second.

use std::sync::Arc;

use dove_agents::{Approval, ask_reply};
use dove_flow::runs::{self, Mark};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    agents::AgentSession,
    ai::picker,
    flow_editor::geometry::strip_effort,
    kit::Btn,
    theme::{Tokens, tokens, with_alpha},
};

/// What a pause's approval id contains.
pub const PAUSE_ID: &str = "pause-";

pub fn is_pause(id: &str) -> bool {
    id.starts_with(PAUSE_ID) || id.contains(&format!("-{PAUSE_ID}"))
}

/// A pause as its approval says it.
#[derive(Clone, Debug, PartialEq)]
pub struct Pause {
    /// "Anthropic key not valid".
    pub reason: String,
    /// "401 · invalid x-api-key".
    pub said: String,
    /// "Anthropic says the key is no longer valid."
    pub title: String,
    /// A key stopped working: its provider ("Anthropic").
    pub key_of: Option<String>,
    /// `via:<provider>/<id>`'s option and label ("Use Opus 5.5 through OpenRouter").
    pub via: Option<(Arc<str>, String)>,
    pub can_wait: bool,
    /// "Use another model for Reverser".
    pub other_model: Option<String>,
}

impl Pause {
    pub fn of(approval: &Approval) -> Self {
        let detail = approval.detail.clone().unwrap_or_default();
        // Why, what the provider said, and the card's facts (`trouble::facts`).
        let mut lines = detail.lines();
        let reason = lines.next().unwrap_or_default().to_owned();
        let said = lines.next().filter(|line| !line.starts_with("kind=")).unwrap_or_default().to_owned();
        let key_of = reason.strip_suffix(" key not valid").map(str::to_owned);
        let via =
            approval.options.iter().find(|option| option.id.starts_with("via:")).map(|option| (option.id.clone(), option.label.clone()));
        Self {
            reason,
            said,
            title: approval.title.clone(),
            key_of,
            via,
            can_wait: approval.options.iter().any(|option| &*option.id == "wait"),
            other_model: approval.options.iter().find(|option| &*option.id == "model").map(|option| option.label.clone()),
        }
    }

    /// "OpenRouter" out of "Use Opus 5.5 through OpenRouter".
    pub fn via_provider(&self) -> Option<&str> {
        self.via.as_ref().and_then(|(_, label)| label.rsplit_once(" through ").map(|(_, provider)| provider))
    }
}

pub(super) fn respond(session: &Entity<AgentSession>, approval: &Arc<str>, picked: &str, typed: Option<&str>, cx: &mut App) {
    let reply = ask_reply(&[picked], typed);
    let approval = approval.clone();
    session.update(cx, |session, cx| session.respond(approval, reply, cx));
}

/// Settings › AI, where keys are (Update key).
fn open_keys(window: &mut Window, cx: &mut App) {
    let Some(workspace) = cx.try_global::<crate::panes::PaneDeps>().and_then(|deps| deps.workspace.upgrade()) else { return };
    window.defer(cx, move |window, cx| {
        workspace.update(cx, |workspace, cx| workspace.open_settings_page(crate::settings::registry::Page::Ai, window, cx));
    });
}

/// "Analyst's work is kept", "Analyst's and Reverser's work is kept".
pub fn kept_line(done: &[String]) -> String {
    match done {
        [] => "Its work so far is kept".to_owned(),
        [one] => format!("{one}'s work is kept"),
        many => format!("{}'s and {}'s work is kept", many[..many.len() - 1].join("'s, "), many[many.len() - 1]),
    }
}

/// The task's flow run, as kept, when it has one.
fn run_of(session: &Entity<AgentSession>, cx: &mut App) -> Option<Arc<runs::RunRecord>> {
    let id = session.read(cx).flow().and_then(|flow| flow.run.as_ref()).map(|run| run.id.to_string())?;
    super::record(&id, cx)
}

/// The node a flow task is paused at.
fn paused_node(run: &runs::RunRecord) -> Option<String> {
    run.marks()
        .into_iter()
        .rev()
        .find_map(|(node, (mark, detail))| {
            (mark == Mark::NeedsYou && detail.as_deref().is_some_and(|d| d.starts_with("Paused"))).then_some(node)
        })
        .or_else(|| {
            run.events.iter().rev().find_map(|stamped| match &stamped.ev {
                runs::Ev::Paused { node, .. } => Some(node.clone()),
                _ => None,
            })
        })
}

/// The card in the task's column.
pub fn card(session: &Entity<AgentSession>, approval: &Approval, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let pause = Pause::of(approval);
    let id = approval.id.clone();
    let run = run_of(session, cx);
    let node = run.as_ref().and_then(|run| paused_node(run));
    let step = match (&run, &node) {
        (Some(run), Some(node)) => Some(run.name(&run.names(), node)),
        _ => None,
    };
    let steps = run.as_ref().map(|run| run.steps()).unwrap_or_default();
    let done: Vec<&runs::Step> = steps.iter().filter(|step| step.mark == Mark::Done && step.kind == runs::StepKind::Agent).collect();
    let spent = run.as_ref().map_or(0., |run| run.cost());
    let since = run.as_ref().and_then(|run| {
        run.events
            .iter()
            .rev()
            .find_map(|stamped| matches!(stamped.ev, runs::Ev::Paused { .. }).then_some(run.head.started_at + stamped.t as i64))
    });
    let ago = since.map(|since| crate::pages::changes::gitkit::long_ago((chrono::Utc::now().timestamp_millis() - since) / 1000));
    let header = match &step {
        Some(step) => format!("Paused at {step}"),
        None => format!("Paused: {}", pause.reason),
    };
    let mut kept: Vec<(IconName, String, Hsla)> = Vec::new();
    for step in &done {
        let what = run
            .as_ref()
            .and_then(|run| {
                run.inputs_by(&node.clone().unwrap_or_default(), u64::MAX).into_iter().find(|(_, from)| from.contains(&step.name))
            })
            .map(|(port, from)| {
                let lines = from.rsplit(" · ").next().unwrap_or("").to_owned();
                format!("{}'s {port} is kept ({lines})", step.name)
            });
        kept.push((IconName::Check, what.unwrap_or_else(|| format!("{}'s work is kept", step.name)), t.green));
    }
    if let Some(step) = &step {
        kept.push((IconName::Check, format!("Only {step} starts over, not the whole run"), t.green));
    }
    if spent > 0. {
        kept.push((IconName::Wallet, format!("{} spent so far", runs::money(spent)), t.text_muted));
    }
    let red_card = v_flex()
        .w_full()
        .gap(px(10.))
        .p(px(12.))
        .rounded(px(10.))
        .bg(with_alpha(t.red, 0x0d))
        .border_1()
        .border_color(with_alpha(t.red, 0x66))
        .child(
            h_flex()
                .w_full()
                .gap(px(6.))
                .child(Icon::new(IconName::TriangleAlert).size(px(12.)).text_color(t.red))
                .child(div().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).text_color(t.red).child(header))
                .child(div().flex_1())
                .children(ago.map(|ago| div().text_size(px(11.5)).text_color(t.text_muted).child(ago))),
        )
        .child(
            div()
                .w_full()
                .text_size(px(14.))
                .line_height(px(20.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.text)
                .child(pause.title.clone()),
        )
        .when(!pause.said.is_empty(), |this| {
            this.child(
                div()
                    .w_full()
                    .py(px(5.))
                    .px(px(8.))
                    .rounded(px(6.))
                    .bg(t.input_bg)
                    .text_size(px(11.5))
                    .font_family(crate::theme::MONO_FONT)
                    .text_color(t.red)
                    .child(pause.said.clone()),
            )
        })
        .when(!kept.is_empty(), |this| {
            this.child(v_flex().w_full().gap(px(5.)).children(kept.into_iter().map(|(icon, line, color)| {
                h_flex()
                    .gap(px(7.))
                    .child(Icon::new(icon).size(px(14.)).text_color(color))
                    .child(div().text_size(px(12.)).text_color(if color == t.green { t.text_secondary } else { t.text_muted }).child(line))
            })))
        });

    // Ways to keep going.
    let mut ways = v_flex()
        .w_full()
        .gap(px(7.))
        .child(div().text_size(px(11.5)).font_weight(FontWeight::MEDIUM).text_color(t.text_secondary).child("Ways to keep going"));
    if let Some((option, label)) = pause.via.clone() {
        let (session, id) = (session.clone(), id.clone());
        ways = ways.child(way(
            label,
            "Same model, already connected. About the same price.".into(),
            true,
            Btn::new("pause-resume", "Resume")
                .primary()
                .tall()
                .on_click(move |_, _, cx| respond(&session, &id, &option, None, cx))
                .into_any_element(),
            &t,
        ));
    }
    if let Some(provider) = &pause.key_of {
        let others =
            super::paused_sessions(cx).into_iter().filter(|(_, approval)| Pause::of(approval).key_of.as_deref() == Some(provider)).count();
        let line = match others {
            0 | 1 => "It resumes with it by itself.".to_owned(),
            2 => "Both paused tasks resume with it.".to_owned(),
            n => format!("All {n} paused tasks resume with it."),
        };
        ways = ways.child(way(
            format!("Update the {provider} key"),
            line,
            false,
            Btn::new("pause-update-key", "Update key").tall().on_click(|_, window, cx| open_keys(window, cx)).into_any_element(),
            &t,
        ));
    }
    if pause.can_wait {
        ways = ways.child(way(
            "Keep waiting".into(),
            "Dove tries every minute and resumes by itself.".into(),
            false,
            div().into_any_element(),
            &t,
        ));
    }
    if let Some(label) = pause.other_model.clone() {
        let key: SharedString = format!("pause-pick-{id}").into();
        let open = picker::is_open(&key, cx);
        let (session2, id2, run2, node2, key2) = (session.clone(), id.clone(), run.clone(), node.clone(), key.clone());
        let pick = h_flex()
            .id("pause-pick-model")
            .role(accesskit::Role::ComboBox)
            .aria_label(format!("{label}: pick a model"))
            .relative()
            .gap(px(6.))
            .py(px(4.))
            .pl(px(10.))
            .pr(px(8.))
            .rounded(px(6.))
            .bg(t.surface_subtle)
            .border_1()
            .border_color(if open { t.blue } else { t.border_default })
            .cursor_pointer()
            .hover(|this| this.bg(t.surface_hover))
            .child(div().text_size(px(12.5)).text_color(t.text).child("Pick"))
            .child(Icon::new(IconName::ChevronDown).size(px(14.)).text_color(t.text_muted))
            .child(picker::anchor(key))
            .on_click(move |_, window, cx| pick_model(&session2, &id2, run2.clone(), node2.clone(), key2.clone(), window, cx));
        ways = ways.child(way(label, "Just for this run, or save it to the flow.".into(), false, pick.into_any_element(), &t));
    }
    let (session3, id3) = (session.clone(), id.clone());
    ways = ways.child(
        h_flex().w_full().pt(px(4.)).px(px(2.)).child(
            div()
                .id("pause-stop")
                .text_size(px(12.))
                .text_color(t.text_muted)
                .cursor_pointer()
                .hover(|this| this.text_color(t.text))
                .child("Stop and keep what's done")
                .on_click(move |_, _, cx| respond(&session3, &id3, "stop", None, cx)),
        ),
    );
    v_flex().w_full().gap(px(14.)).child(red_card).child(ways).into_any_element()
}

/// One way to keep going: what it does, what it means, its button.
fn way(title: String, line: String, chosen: bool, button: AnyElement, t: &Tokens) -> Div {
    h_flex()
        .w_full()
        .gap(px(10.))
        .py(px(9.))
        .px(px(10.))
        .rounded(px(8.))
        .when(chosen, |this| this.bg(with_alpha(t.blue, 0x12)).border_1().border_color(with_alpha(t.blue, 0x73)))
        .when(!chosen, |this| this.border_1().border_color(t.border_subtle))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(div().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(title))
                .child(div().w_full().text_size(px(11.5)).line_height(px(16.)).text_color(t.text_muted).child(line)),
        )
        .child(button)
}

/// Pick: another model for the paused agent, which goes on with it; this
/// run only, or the flow's step from now on too.
fn pick_model(
    session: &Entity<AgentSession>,
    approval: &Arc<str>,
    run: Option<Arc<runs::RunRecord>>,
    node: Option<String>,
    key: SharedString,
    window: &mut Window,
    cx: &mut App,
) {
    // The step's model in the flow, else the task's.
    let current = run
        .as_ref()
        .zip(node.as_deref())
        .and_then(|(run, node)| step_model(run.flow()?, node))
        .or_else(|| session.read(cx).models().0.clone());
    let (session, approval) = (session.clone(), approval.clone());
    let request = picker::Request::new(key, current).tools();
    let request = if run.is_some() && node.is_some() { request.scopes("Use it", &["Just this run", "Save to the flow"]) } else { request };
    request.open(window, cx, move |model, scope, window, cx| {
        if let (1, Some(run), Some(node)) = (scope, &run, &node) {
            save_model(run, node, &model, window, cx);
        }
        respond(&session, &approval, "model", Some(&model), cx);
    });
}

/// The agents of `flow` at `node` (a path in a run: `swarm/inner`).
pub(super) fn agents_at<'a>(flow: &'a mut dove_flow::Flow, node: &str) -> impl Iterator<Item = &'a mut dove_flow::model::AgentNode> {
    let node = node.rsplit('/').next().unwrap_or(node).to_owned();
    std::iter::once(&mut flow.graph)
        .chain(flow.swarms.values_mut().map(|swarm| &mut swarm.graph))
        .flat_map(|graph| graph.nodes.iter_mut())
        .filter(move |found| found.id.as_str() == node)
        .filter_map(|found| match &mut found.kind {
            dove_flow::NodeKind::Agent(agent) | dove_flow::NodeKind::TeamLead(agent) => Some(agent),
            _ => None,
        })
}

/// The model the flow runs `node` on, without its effort.
fn step_model(mut flow: dove_flow::Flow, node: &str) -> Option<Arc<str>> {
    let agent = agents_at(&mut flow, node).next()?;
    Some(strip_effort(agent.model.trim()).into())
}

/// Run the flow's step `node` (a path in the run) on `model` from now on,
/// its effort kept.
fn save_model(run: &runs::RunRecord, node: &str, model: &str, window: &mut Window, cx: &mut App) {
    let (node, model) = (node.to_owned(), model.to_owned());
    super::trouble::save_flow(
        run,
        move |flow| {
            for agent in agents_at(flow, &node) {
                let effort = agent.model[strip_effort(&agent.model).len()..].to_owned();
                agent.model = format!("{model}{effort}");
            }
        },
        window,
        cx,
    );
}

/// The board card's red line ("Paused: Anthropic key not valid", "Paused:
/// reached this run's limit") of a task waiting in a pause.
pub fn card_line(session: &Entity<AgentSession>, cx: &App) -> Option<String> {
    session.read(cx).approvals().find_map(|approval| {
        if super::trouble::is_budget(&approval.id) {
            Some("Paused: reached this run's limit".to_owned())
        } else if is_pause(&approval.id) && !super::trouble::waits_by_itself(&approval.id) {
            Some(format!("Paused: {}", Pause::of(approval).reason))
        } else {
            None
        }
    })
}

/// The board card's foot of a paused flow task: "Analyst's work is kept  [Fix]".
pub fn card_foot(session: &Entity<AgentSession>, cx: &mut App) -> Option<AnyElement> {
    session.read(cx).approvals().find(|approval| {
        (is_pause(&approval.id) && !super::trouble::waits_by_itself(&approval.id)) || super::trouble::is_budget(&approval.id)
    })?;
    let run = run_of(session, cx)?;
    let t = tokens(cx);
    let done: Vec<String> = run
        .steps()
        .into_iter()
        .filter(|step| step.mark == Mark::Done && step.kind == runs::StepKind::Agent)
        .map(|step| step.name)
        .collect();
    let session = session.clone();
    Some(
        h_flex()
            .w_full()
            .gap(px(6.))
            .pt(px(9.))
            .border_t_1()
            .border_color(t.border_subtle)
            .child(div().text_size(px(11.5)).text_color(t.text_muted).child(kept_line(&done)))
            .child(div().flex_1())
            .child(
                Btn::new("card-pause-fix", "Fix")
                    .primary()
                    .tall()
                    .on_click(move |_, window, cx| super::open_task(session.clone(), window, cx)),
            )
            .into_any_element(),
    )
}

/// The board's banner when a key stopped working: how many tasks wait on
/// it, the provider that has the same models, and Update key.
pub fn banner(cx: &mut App) -> Option<AnyElement> {
    let paused = super::paused_sessions(cx);
    let (provider, via) = paused.iter().find_map(|(_, approval)| {
        let pause = Pause::of(approval);
        pause.key_of.clone().map(|key| (key, pause.via_provider().map(str::to_owned)))
    })?;
    let on_key: Vec<(Entity<AgentSession>, Approval)> =
        paused.into_iter().filter(|(_, approval)| Pause::of(approval).key_of.as_deref() == Some(provider.as_str())).collect();
    let t = tokens(cx);
    let n = on_key.len();
    let line = match n {
        1 => "1 task is paused. Its work so far is kept.".to_owned(),
        n => format!("{n} tasks are paused. Their work so far is kept."),
    };
    let switch = via.map(|via| {
        let label = match n {
            1 => format!("Use {via} for it"),
            2 => format!("Use {via} for both"),
            _ => format!("Use {via} for all"),
        };
        let on_key = on_key.clone();
        Btn::new("banner-use-via", label).tall().on_click(move |_, _, cx| {
            for (session, approval) in &on_key {
                if let Some((option, _)) = Pause::of(approval).via {
                    respond(session, &approval.id, &option, None, cx);
                }
            }
        })
    });
    Some(
        div()
            .w_full()
            .px(px(16.))
            .pt(px(12.))
            .child(
                h_flex()
                    .w_full()
                    .gap(px(10.))
                    .py(px(9.))
                    .pl(px(14.))
                    .pr(px(10.))
                    .rounded(px(9.))
                    .bg(with_alpha(t.red, 0x14))
                    .border_1()
                    .border_color(with_alpha(t.red, 0x59))
                    .child(Icon::new(IconName::Key).size(px(15.)).text_color(t.red))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text)
                            .child(format!("Your {provider} key stopped working.")),
                    )
                    .child(div().text_size(px(12.5)).text_color(t.text_secondary).child(line))
                    .child(div().flex_1())
                    .children(switch)
                    .child(Btn::new("banner-update-key", "Update key").primary().tall().on_click(|_, window, cx| open_keys(window, cx))),
            )
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use dove_agents::{ApprovalKind, ApprovalOption};

    use super::*;

    fn approval(detail: &str, options: &[(&str, &str)]) -> Approval {
        Approval {
            id: "Reverser-pause-1".into(),
            title: "Anthropic says the key is no longer valid.".into(),
            detail: Some(detail.into()),
            tool: None,
            options: options
                .iter()
                .map(|(id, label)| ApprovalOption { id: (*id).into(), label: (*label).into(), kind: ApprovalKind::Choice })
                .collect(),
            request: None,
            expires_at: None,
        }
    }

    #[test]
    fn a_pause_reads_its_reason_provider_and_ways() {
        let pause = Pause::of(&approval(
            "Anthropic key not valid\n401 · invalid x-api-key",
            &[
                ("via:openrouter/anthropic/claude-opus-5.5", "Use Opus 5.5 through OpenRouter"),
                ("key", "Update the Anthropic key"),
                ("model", "Use another model for Reverser"),
                ("stop", "Stop"),
            ],
        ));
        assert_eq!(pause.reason, "Anthropic key not valid");
        assert_eq!(pause.said, "401 · invalid x-api-key");
        assert_eq!(pause.key_of.as_deref(), Some("Anthropic"));
        assert_eq!(pause.via_provider(), Some("OpenRouter"));
        assert_eq!(pause.other_model.as_deref(), Some("Use another model for Reverser"));
        assert!(!pause.can_wait);
        assert!(is_pause("Reverser-pause-1") && is_pause("pause-3") && !is_pause("Reverser-guard-1"));
    }

    #[test]
    fn kept_work_reads_as_a_sentence() {
        assert_eq!(kept_line(&["Analyst".into()]), "Analyst's work is kept");
        assert_eq!(kept_line(&["Analyst".into(), "Reverser".into()]), "Analyst's and Reverser's work is kept");
        assert_eq!(kept_line(&[]), "Its work so far is kept");
    }
}
