//! What a log at work shows after its steps ([`super::Kind::after_log`]):
//! each kind's line, from its calls in the log (the browser's Show
//! browser, cell "A real browser").

use std::ops::Range;

use dove_agents::{Item, ToolCall};
use gpui_kit::component::v_flex;
use gpui_kit::*;

use super::{At, is_work, kind, kind_of};
use crate::{
    panes::agents_panel::{chat::From, task_view::TaskView},
    theme::Tokens,
};

impl TaskView {
    /// The lines under the log of item `range` of `from`'s transcript, at
    /// work; `None` when no kind has one.
    pub(super) fn after_log(&self, from: From, range: Range<usize>, t: &Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        // Each kind's calls, in order (copied: drawing a line needs `cx`),
        // of the kinds with lines there: a turn's output and diffs are big.
        let mut kinds: Vec<(&'static str, Vec<ToolCall>)> = Vec::new();
        {
            let source = self.source(from, cx)?;
            let session = source.read(cx);
            for item in session.items().get(range.clone())? {
                let Item::Tool(call) = item else { continue };
                if !is_work(call) || !kind_of(call).has_after_log() {
                    continue;
                }
                let id = kind_of(call).id();
                match kinds.iter_mut().find(|(known, _)| *known == id) {
                    Some((_, calls)) => calls.push(call.clone()),
                    None => kinds.push((id, vec![call.clone()])),
                }
            }
        }
        let at = At { from, item: range.start };
        let lines: Vec<AnyElement> = kinds
            .iter()
            .filter_map(|(id, calls)| {
                let calls: Vec<&ToolCall> = calls.iter().collect();
                kind(id).after_log(&calls, at, t, cx)
            })
            .collect();
        (!lines.is_empty()).then(|| v_flex().w_full().pt(px(8.)).gap(px(6.)).children(lines).into_any_element())
    }
}
