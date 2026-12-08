//! A shell command: "Running" over its "$ cargo check -p dove-git" line
//! while it runs, then "Ran  cargo check  passed  2.4s" ("Steps arrive as
//! it works", "Open it again any time"); opened, the command and the end
//! of its output. Live output, exit codes and the console's own cards are
//! the console module's to add (cells "A command while it runs", "A
//! command that failed").

use dove_agents::{ToolCall, ToolKind};
use gpui_kit::assets::IconName;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Badge, Body, End, GroupLine, Kind, Object, Step, count, group_end};
use crate::panes::agents_panel::task_view::TaskView;

/// The output lines an opened command shows.
const TAIL: usize = 12;

pub(super) const ID: &str = "console";

pub(super) struct Console;

impl Kind for Console {
    fn id(&self) -> &'static str {
        ID
    }

    fn claims(&self, call: &ToolCall) -> bool {
        call.kind == ToolKind::Execute && call.title.starts_with("$ ")
    }

    fn step(&self, call: &ToolCall, mut step: Step) -> Step {
        step.icon = IconName::SquareTerminal;
        if step.end == End::Running {
            // The command shows under it, whole.
            step.object = Object::Nothing;
            step.shows_body = true;
        } else {
            step.object = Object::Code(command(call).into());
            step.opens = true;
        }
        if matches!(step.end, End::Took(_)) {
            step.badge = Some(Badge::pill("passed", super::Tone::Good));
        }
        step
    }

    fn body(&self, call: &ToolCall, step: &Step, body: &Body, _: &mut Context<TaskView>) -> Option<AnyElement> {
        let t = body.t;
        let line = h_flex()
            .w_full()
            .gap(px(6.))
            .py(px(4.))
            .px(px(8.))
            .rounded(px(6.))
            .bg(t.shade(0x47))
            .font_family(t.mono_font.clone())
            .text_size(px(11.5))
            .child(div().flex_none().text_color(t.text_faint).child("$"))
            .child(div().min_w_0().truncate().text_color(t.text).child(SharedString::from(call.title.trim_start_matches("$ ").to_string())));
        let tail: Vec<SharedString> = if step.end == End::Running {
            Vec::new()
        } else {
            let lines: Vec<&str> = call.output.trim_end().lines().collect();
            lines[lines.len().saturating_sub(TAIL)..].iter().map(|line| SharedString::from(line.to_string())).collect()
        };
        Some(
            v_flex()
                .w_full()
                .pl(px(body.indent))
                .gap(px(5.))
                .child(line)
                .when(!tail.is_empty(), |this| {
                    this.child(
                        v_flex()
                            .w_full()
                            .px(px(8.))
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.))
                            .line_height(px(15.))
                            .text_color(t.text_muted)
                            .children(tail.into_iter().map(|line| div().whitespace_nowrap().overflow_hidden().child(line))),
                    )
                })
                .into_any_element(),
        )
    }

    fn group(&self, _: &[&ToolCall], steps: &[&Step]) -> GroupLine {
        GroupLine {
            icon: IconName::SquareTerminal,
            verb: "Ran".into(),
            object: Object::Note(count(steps.len(), "command", "commands").into()),
            counts: None,
            end: group_end(steps),
        }
    }
}

/// A command as its line shows it: the first line of what it ran.
pub(super) fn command(call: &ToolCall) -> String {
    call.title.trim_start_matches("$ ").lines().next().unwrap_or_default().trim().to_string()
}
