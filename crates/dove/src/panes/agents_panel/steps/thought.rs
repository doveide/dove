//! A thought: "Thinking" with its text written out under it as it streams
//! (frame cell "Thinking"), then "Thought  The gutter is refreshed from…
//! 4s"; opened, all of it, selectable ("A thought, opened").

use std::time::Duration;

use dove_agents::Item;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    text::{TextView, TextViewState},
    v_flex,
};
use gpui_kit::*;

use super::{Body, End, Facts, GroupLine, Object, Step, group_end, times};
use crate::panes::agents_panel::task_view::TaskView;

pub(super) const ID: &str = "thought";

/// The step of thinking item `item` (`text`): thinking still while it is
/// the session's last item and the session works.
pub(super) fn step(item: usize, text: &str, facts: &Facts) -> Step {
    let thinking = facts.working && item + 1 == facts.items.len();
    let first = text.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or_default();
    Step {
        item,
        kind: ID,
        icon: IconName::Sparkles,
        verb: if thinking { "Thinking" } else { "Thought" }.into(),
        object: if thinking { Object::Nothing } else { Object::Note(first.to_string().into()) },
        detail: None,
        range: None,
        counts: None,
        badge: None,
        end: if thinking { End::Running } else { End::Took(spent(item, facts)) },
        opens: !thinking,
        shows_body: thinking,
        // Opened, its text is under it: the line is the verb alone.
        opened: Some(Object::Nothing),
        time: None,
    }
}

/// How long thinking item `item` took to stream, to the whole second (under
/// half a second as it was, "0.4s"): to its last words, else the item after
/// it. A transcript read back has one time for a whole answer: `None`.
fn spent(item: usize, facts: &Facts) -> Option<Duration> {
    let Some(Item::Thinking { id, .. }) = facts.items.get(item) else { return None };
    let end = (facts.ended)(id).or_else(|| facts.times.get(item + 1).copied())?;
    let took = end.duration_since(*facts.times.get(item)?).ok()?;
    let secs = (took.as_millis() + 500) / 1000;
    Some(if secs > 0 { Duration::from_secs(secs as u64) } else { took })
}

/// "Thought 6 times".
pub(super) fn group(steps: &[&Step]) -> GroupLine {
    GroupLine {
        icon: IconName::Sparkles,
        verb: "Thought".into(),
        object: Object::Note(times(steps.len()).into()),
        counts: None,
        end: group_end(steps),
    }
}

/// Opened: the whole thought, selectable once its text is made
/// (`TaskView::toggle_step`); thinking still: its last words with a gently
/// breathing indicator.
pub(super) fn body(text: &str, step: &Step, body: &Body, state: Option<&Entity<TextViewState>>, cx: &App) -> AnyElement {
    let t = body.t;
    let column = v_flex().w_full().pl(px(body.indent)).gap(px(5.)).text_size(px(12.)).line_height(px(17.));
    if step.end == End::Running {
        let words = last_words(text, 600).to_string();
        let pulse = crate::motion::duration(Duration::from_millis(1400), cx);
        let live = column.text_color(t.text_muted).child(SharedString::from(format!("{words}▍")));
        if pulse.is_zero() {
            return live.into_any_element();
        }
        return live
            .with_animation(body.at.id("thinking-live"), Animation::new(pulse).repeat(), |el, delta| {
                let wave = 0.5 + 0.5 * (delta * std::f32::consts::TAU).cos();
                el.opacity(0.76 + 0.24 * wave)
            })
            .into_any_element();
    }
    let column = column.text_color(t.text_secondary);
    match state {
        Some(state) => {
            let base = Some(body.view.shown().read(cx).cwd().to_path_buf());
            column.child(crate::markdown_links::wire(TextView::new(state).selectable(true), base, None)).into_any_element()
        }
        None => {
            column.children(paragraphs(text).into_iter().map(|paragraph| div().child(SharedString::from(paragraph)))).into_any_element()
        }
    }
}

/// The text a thought's view shows: its paragraphs, a blank line apart.
pub(super) fn paragraphs(text: &str) -> Vec<String> {
    text.split("\n\n")
        .map(|paragraph| paragraph.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|paragraph| !paragraph.is_empty())
        .collect()
}

/// Make the selectable text of an opened thought.
pub(super) fn text_state(text: &str, cx: &mut Context<TaskView>) -> Entity<TextViewState> {
    let text = paragraphs(text).join("\n\n");
    cx.new(|cx| TextViewState::markdown(&text, cx))
}

/// About the last `max` bytes of `text`, from a word's start.
pub(super) fn last_words(text: &str, max: usize) -> &str {
    let text = text.trim_end();
    if text.len() <= max {
        return text;
    }
    let mut cut = text.len() - max;
    while !text.is_char_boundary(cut) {
        cut += 1;
    }
    let rest = &text[cut..];
    rest.find(char::is_whitespace).map_or(rest, |at| rest[at..].trim_start())
}
