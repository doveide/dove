//! An answer's prose: markdown, split at its ```mermaid fences so each
//! diagram draws as a card (header with its title and type, Source and
//! Copy) through [`crate::diagram`], while the text around it streams into
//! markdown views that only grow.

use std::ops::Range;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    text::{TextView, TextViewMotion, TextViewState},
    tooltip::{ManagedTooltipExt as _, Tooltip},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{AgentPanel, cards};
use crate::{diagram::Diagram, theme::Tokens};

/// What a span of an answer's text is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SpanKind {
    Markdown,
    /// A mermaid fence; `closed` once its closing fence arrived.
    Mermaid { closed: bool },
}

/// A span of an answer's text: `range` is the whole span (a fence with its
/// fence lines), `body` what is drawn (the diagram source, or the markdown).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Span {
    pub kind: SpanKind,
    pub range: Range<usize>,
    pub body: Range<usize>,
}

/// A fence opener: its character, its length and its info string.
pub(super) fn fence_open(line: &str) -> Option<(char, usize, &str)> {
    let trimmed = line.trim_start();
    let marker = trimmed.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let len = trimmed.chars().take_while(|c| *c == marker).count();
    (len >= 3).then(|| (marker, len, trimmed[len..].trim()))
}

pub(super) fn fence_closes(line: &str, marker: char, len: usize) -> bool {
    let trimmed = line.trim();
    trimmed.len() >= len && trimmed.chars().all(|c| c == marker)
}

/// Split `text` into markdown and mermaid spans. Other fences stay inside
/// the markdown; blank markdown between two diagrams is dropped.
pub(super) fn split(text: &str) -> Vec<Span> {
    let mut spans = Vec::new();
    let mut markdown_start = 0;
    // An open fence: its marker, length, whether it is mermaid, where its
    // opening line started and where its body starts.
    let mut open: Option<(char, usize, bool, usize, usize)> = None;
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        match open {
            None => {
                if let Some((marker, len, info)) = fence_open(line) {
                    let mermaid = info.split_whitespace().next() == Some("mermaid");
                    open = Some((marker, len, mermaid, start, offset));
                }
            }
            Some((marker, len, mermaid, fence_start, body_start)) => {
                if fence_closes(line, marker, len) {
                    open = None;
                    if mermaid {
                        push_markdown(&mut spans, text, markdown_start..fence_start);
                        spans.push(Span {
                            kind: SpanKind::Mermaid { closed: true },
                            range: fence_start..offset,
                            body: body_start..start,
                        });
                        markdown_start = offset;
                    }
                }
            }
        }
    }
    match open {
        Some((_, _, true, fence_start, body_start)) => {
            push_markdown(&mut spans, text, markdown_start..fence_start);
            spans.push(Span {
                kind: SpanKind::Mermaid { closed: false },
                range: fence_start..text.len(),
                body: body_start.min(text.len())..text.len(),
            });
        }
        _ => push_markdown(&mut spans, text, markdown_start..text.len()),
    }
    spans
}

fn push_markdown(spans: &mut Vec<Span>, text: &str, range: Range<usize>) {
    if text[range.clone()].trim().is_empty() {
        return;
    }
    spans.push(Span {
        kind: SpanKind::Markdown,
        range: range.clone(),
        body: range,
    });
}

/// One drawn part of an answer.
pub(super) enum Segment {
    Markdown {
        start: usize,
        state: Entity<TextViewState>,
        /// The text handed to `state` so far.
        applied: String,
    },
    Mermaid {
        start: usize,
        source: SharedString,
        closed: bool,
        /// The parsed diagram once the fence closed; `None` draws the source.
        diagram: Option<Diagram>,
    },
}

impl Segment {
    fn start(&self) -> usize {
        match self {
            Segment::Markdown { start, .. } | Segment::Mermaid { start, .. } => *start,
        }
    }

    fn is_mermaid(&self) -> bool {
        matches!(self, Segment::Mermaid { .. })
    }
}

/// Bring `segments` in line with `text`: markdown that only grew is pushed
/// to its view, a diagram whose fence closed is parsed. True when segments
/// were added or replaced.
pub(super) fn sync(segments: &mut Vec<Segment>, text: &str, fade: TextViewMotion, cx: &mut App) -> bool {
    let spans = split(text);
    let mut reshaped = false;
    for (ix, span) in spans.iter().enumerate() {
        let body = &text[span.body.clone()];
        let fits = segments.get(ix).is_some_and(|segment| {
            segment.start() == span.range.start && segment.is_mermaid() == matches!(span.kind, SpanKind::Mermaid { .. })
        });
        if !fits {
            segments.truncate(ix);
            segments.push(match span.kind {
                SpanKind::Markdown => Segment::Markdown {
                    start: span.range.start,
                    state: cx.new(|cx| TextViewState::markdown(body, cx).motion(fade.clone())),
                    applied: body.to_string(),
                },
                SpanKind::Mermaid { closed } => Segment::Mermaid {
                    start: span.range.start,
                    source: SharedString::from(body.to_string()),
                    closed,
                    diagram: closed.then(|| Diagram::parse(body)).flatten(),
                },
            });
            reshaped = true;
            continue;
        }
        match (&mut segments[ix], span.kind) {
            (Segment::Markdown { state, applied, .. }, _) => {
                if applied.as_str() == body {
                    continue;
                }
                match body.strip_prefix(applied.as_str()) {
                    Some(delta) => {
                        let delta = delta.to_string();
                        state.update(cx, |state, cx| state.push_str(&delta, cx));
                    }
                    None => state.update(cx, |state, cx| state.set_text(body, cx)),
                }
                *applied = body.to_string();
            }
            (
                Segment::Mermaid {
                    source,
                    closed,
                    diagram,
                    ..
                },
                SpanKind::Mermaid { closed: now_closed },
            ) => {
                if source.as_ref() != body || *closed != now_closed {
                    *source = SharedString::from(body.to_string());
                    *closed = now_closed;
                    *diagram = now_closed.then(|| Diagram::parse(body)).flatten();
                }
            }
            _ => {}
        }
    }
    if segments.len() > spans.len() {
        segments.truncate(spans.len());
        reshaped = true;
    }
    reshaped
}

impl AgentPanel {
    /// An answer: its markdown and diagram cards, with the streaming dots
    /// at the end while it is being written.
    pub(super) fn render_prose(&self, item: usize, streaming: bool, t: &Tokens, cx: &Context<Self>) -> AnyElement {
        let Some(row) = self.rows.get(item) else {
            return div().into_any_element();
        };
        let count = row.segments.len();
        let mut column = v_flex().w_full().gap(px(10.));
        for (ix, segment) in row.segments.iter().enumerate() {
            let element = match segment {
                Segment::Markdown { state, .. } => div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(13.5))
                    .line_height(px(21.))
                    .text_color(t.text)
                    .child(TextView::new(state).selectable(true))
                    .into_any_element(),
                Segment::Mermaid {
                    source,
                    closed,
                    diagram,
                    ..
                } => self.render_mermaid(item, ix, source, *closed, diagram.as_ref(), t, cx),
            };
            if streaming && ix + 1 == count && matches!(segment, Segment::Markdown { .. }) {
                column = column.child(
                    h_flex()
                        .w_full()
                        .items_end()
                        .child(element)
                        .child(div().flex_none().pl(px(6.)).pb(px(5.)).child(cards::dots(t, cx))),
                );
            } else {
                column = column.child(element);
            }
        }
        if streaming && row.segments.last().is_none_or(Segment::is_mermaid) {
            column = column.child(cards::dots(t, cx));
        }
        column.into_any_element()
    }

    /// A mermaid card: the diagram (or its source), under a header with its
    /// title and type, Source and Copy.
    #[allow(clippy::too_many_arguments)]
    fn render_mermaid(
        &self,
        item: usize,
        segment: usize,
        source: &SharedString,
        closed: bool,
        diagram: Option<&Diagram>,
        t: &Tokens,
        cx: &Context<Self>,
    ) -> AnyElement {
        let key = (item, segment);
        let showing_source = self.source_open.contains(&key) || diagram.is_none();
        let id = (item * 64 + segment.min(63)) as u64;
        let (title, kind): (SharedString, SharedString) = match diagram {
            Some(diagram) => (
                diagram
                    .title()
                    .map_or_else(|| SharedString::new_static("Diagram"), |title| SharedString::from(title.to_string())),
                SharedString::new_static(diagram.kind_label()),
            ),
            None if !closed => ("Drawing a diagram…".into(), "mermaid".into()),
            None => ("Diagram".into(), "mermaid source".into()),
        };
        let (muted, hover) = (t.text_muted, t.text);
        let copy_source = source.clone();
        let header = h_flex()
            .w_full()
            .gap(px(7.))
            .px(px(12.))
            .py(px(8.))
            .child(Icon::new(IconName::Workflow).size(px(12.)).text_color(t.text_muted))
            .child(
                div()
                    .text_size(px(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.text_secondary)
                    .child(title),
            )
            .child(div().text_size(px(11.5)).text_color(t.line_number).child(kind))
            .child(div().flex_1())
            .when(diagram.is_some(), |this| {
                this.child(
                    div()
                        .id(ElementId::NamedInteger("agent-mermaid-source".into(), id))
                        .text_size(px(11.5))
                        .text_color(if showing_source { t.text } else { muted })
                        .cursor_pointer()
                        .hover(move |this| this.text_color(hover))
                        .child("Source")
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            if !this.source_open.remove(&key) {
                                this.source_open.insert(key);
                            }
                            this.remeasure_item(item, cx);
                            cx.notify();
                        })),
                )
            })
            .child(div().w(px(6.)))
            .child(
                div()
                    .id(ElementId::NamedInteger("agent-mermaid-copy".into(), id))
                    .cursor_pointer()
                    .text_color(muted)
                    .hover(move |this| this.text_color(hover))
                    .child(Icon::new(IconName::Copy).size(px(12.)))
                    .managed_tooltip(|window, cx| Tooltip::new("Copy the source").build(window, cx))
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy_source.to_string()));
                    }),
            );
        let body = match diagram {
            Some(diagram) if !showing_source => div()
                .id(ElementId::NamedInteger("agent-mermaid".into(), id))
                .w_full()
                .child(crate::diagram::render(diagram, t, cx))
                .into_any_element(),
            _ => div()
                .id(ElementId::NamedInteger("agent-mermaid-code".into(), id))
                .w_full()
                .px(px(16.))
                .pt(px(4.))
                .pb(px(12.))
                .overflow_x_scroll()
                .font_family(t.mono_font.clone())
                .text_size(px(12.))
                .line_height(px(19.))
                .text_color(t.text_secondary)
                .whitespace_nowrap()
                .child(v_flex().children(source.lines().map(|line| SharedString::from(line.to_string()))))
                .into_any_element(),
        };
        v_flex()
            .w_full()
            .rounded(px(12.))
            .border_1()
            .border_color(t.border)
            .bg(t.well_bg)
            .overflow_hidden()
            .child(header)
            .child(body)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    fn kinds(text: &str) -> Vec<(SpanKind, &str)> {
        split(text).into_iter().map(|span| (span.kind, &text[span.body])).collect()
    }

    #[test]
    fn mermaid_fences_split_the_markdown() {
        let text = "Three layers:\n\n```mermaid\nflowchart LR\n  a --> b\n```\n\nThe closest wins.\n";
        assert_eq!(
            kinds(text),
            vec![
                (SpanKind::Markdown, "Three layers:\n\n"),
                (SpanKind::Mermaid { closed: true }, "flowchart LR\n  a --> b\n"),
                (SpanKind::Markdown, "\nThe closest wins.\n"),
            ]
        );
    }

    #[test]
    fn a_mermaid_fence_becomes_a_diagram_not_a_code_block() {
        let text = "How it resolves:\n\n```mermaid\nflowchart LR\n  a[project] -->|else| b[user]\n  b --> c[default]\n```\n";
        let spans = split(text);
        let mermaid: Vec<&Span> = spans
            .iter()
            .filter(|span| span.kind == SpanKind::Mermaid { closed: true })
            .collect();
        let [span] = mermaid.as_slice() else { panic!("one diagram: {spans:?}") };
        // `sync` draws a closed fence through `Diagram::parse`, as here.
        assert!(Diagram::parse(&text[span.body.clone()]).is_some(), "parsed by crate::diagram");
        assert!(
            spans
                .iter()
                .filter(|span| span.kind == SpanKind::Markdown)
                .all(|span| !text[span.body.clone()].contains("```")),
            "the fence is not left in the markdown"
        );
    }

    #[test]
    fn other_fences_stay_markdown_and_an_open_fence_streams() {
        let text = "```rust\nfn main() {}\n```\n";
        assert_eq!(kinds(text), vec![(SpanKind::Markdown, text)]);
        let streaming = "Here:\n```mermaid\ngraph TD\n  a -";
        assert_eq!(
            kinds(streaming),
            vec![(SpanKind::Markdown, "Here:\n"), (SpanKind::Mermaid { closed: false }, "graph TD\n  a -")]
        );
        // A diagram alone has no empty markdown around it.
        assert_eq!(kinds("```mermaid\ngraph TD\n```"), vec![(SpanKind::Mermaid { closed: true }, "graph TD\n")]);
    }
}
