//! The Threads list under the files tree: every thread of the review by
//! file, filtered to all, the open ones or the resolved ones. A click or
//! Enter goes to the thread.

use std::path::Path;

use dove_review::{Author, FileThreads, ThreadFilter, ThreadId, ThreadState, ThreadSummary, line_label};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{LIST_CONTEXT, OpenSelected, ReviewThreads, SelectNext, SelectPrevious, lanes::marker_face};
use crate::{
    panes::{file_icon, problems::tile},
    theme::{Tokens, tokens},
};

const HEADER_HEIGHT: f32 = 40.;
const FILE_HEIGHT: f32 = 28.;
const ROW_HEIGHT: f32 = 42.;

/// What a row says of a thread's state, in its colour.
fn state_text(summary: &ThreadSummary, t: &Tokens) -> (&'static str, Hsla) {
    if summary.outdated && !summary.state.is_closed() {
        return ("Outdated", t.text_muted);
    }
    match summary.state {
        ThreadState::Draft => ("Draft", t.accent),
        ThreadState::Pending => ("Pending", t.text_secondary),
        ThreadState::Open => ("Sent", t.accent),
        ThreadState::Working => ("Working", t.accent),
        ThreadState::ToCheck => ("To check", t.warning),
        ThreadState::Resolved => ("Resolved", t.status_done),
        ThreadState::Dismissed => ("Dismissed", t.text_muted),
        ThreadState::Applied => ("Applied", t.status_done),
        ThreadState::Finding => ("Finding", t.warning),
    }
}

/// Who wrote it and how it stands: "You · not sent".
fn outcome(summary: &ThreadSummary) -> String {
    let who = match &summary.author {
        Author::User => "You".to_string(),
        Author::Agent(agent) => agent.name.clone(),
    };
    let how = match summary.state {
        ThreadState::Draft => "writing".to_string(),
        ThreadState::Pending => "not sent".to_string(),
        ThreadState::Applied => "applied it".to_string(),
        ThreadState::Open => summary.addressed_to.as_ref().map_or_else(|| "sent".to_string(), |agent| format!("sent to {}", agent.name)),
        _ => match summary.edits.last() {
            Some(edit) => format!("edit {edit}"),
            None => return who,
        },
    };
    format!("{who} \u{b7} {how}")
}

/// One row of the list: a file's header, or one of its threads.
struct ListEntry {
    file: usize,
    thread: Option<usize>,
    top: f32,
    height: f32,
}

/// The rows of the list top to bottom, and their height together.
fn entries(files: &[FileThreads]) -> (Vec<ListEntry>, f32) {
    let mut entries = Vec::with_capacity(files.iter().map(|file| file.threads.len() + 1).sum());
    let mut top = 0.;
    for (file, threads) in files.iter().enumerate() {
        entries.push(ListEntry { file, thread: None, top, height: FILE_HEIGHT });
        top += FILE_HEIGHT;
        for thread in 0..threads.threads.len() {
            entries.push(ListEntry { file, thread: Some(thread), top, height: ROW_HEIGHT });
            top += ROW_HEIGHT;
        }
    }
    (entries, top)
}

impl ReviewThreads {
    /// The threads the list shows, in its order.
    fn listed(&self) -> Vec<ThreadId> {
        self.review.files(self.filter).iter().flat_map(|file| file.threads.iter().map(|summary| summary.thread)).collect()
    }

    /// Up and Down in the list.
    fn select(&mut self, forward: bool, cx: &mut Context<Self>) {
        let listed = self.listed();
        if listed.is_empty() {
            return;
        }
        let at = self.current.and_then(|current| listed.iter().position(|id| *id == current));
        let next = match (at, forward) {
            (None, _) => 0,
            (Some(at), true) => (at + 1).min(listed.len() - 1),
            (Some(at), false) => at.saturating_sub(1),
        };
        self.current = Some(listed[next]);
        // Keep the row in view.
        let files = self.review.files(self.filter);
        let (entries, _) = entries(&files);
        if let Some(entry) =
            entries.iter().find(|entry| entry.thread.map(|thread| files[entry.file].threads[thread].thread) == self.current)
        {
            let scrolled = -f32::from(self.list_scroll.offset().y);
            let viewport = f32::from(self.list_scroll.bounds().size.height);
            let to = if entry.top < scrolled {
                Some(entry.top)
            } else if viewport > 0. && entry.top + entry.height > scrolled + viewport {
                Some(entry.top + entry.height - viewport)
            } else {
                None
            };
            if let Some(to) = to {
                self.list_scroll.set_offset(point(self.list_scroll.offset().x, px(-to)));
            }
        }
        cx.notify();
    }

    /// The list under the files tree.
    pub fn list(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let all = self.review.threads().len();
        let closed = self.review.threads().iter().filter(|thread| thread.state.is_closed()).count();
        let files = self.review.files(self.filter);
        let focused = self.list_focus.is_focused(window);

        let segment = |filter: ThreadFilter, label: &'static str, count: usize, t: &Tokens, cx: &mut Context<Self>| {
            let active = self.filter == filter;
            h_flex()
                .id(("review-filter", filter as u64))
                .flex_none()
                .h(px(22.))
                .px(px(6.))
                .gap(px(4.))
                .rounded(px(6.))
                .cursor_pointer()
                .text_size(px(11.5))
                .when(active, |this| this.bg(t.hover_bg).text_color(t.text))
                .when(!active, |this| this.text_color(t.text_muted).hover(|style| style.text_color(t.text_secondary)))
                .child(label)
                .child(div().text_color(t.text_muted).child(count.to_string()))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_filter(filter, cx)))
        };
        // The files panel is narrower than the design's Threads pane: the
        // header is tightened to fit it (the count is the All segment's),
        // and never reaches past its edge.
        let header = h_flex()
            .flex_none()
            .h(px(HEADER_HEIGHT))
            .pl(px(10.))
            .pr(px(6.))
            .gap(px(6.))
            .overflow_hidden()
            .child(tile(IconName::MessagesSquare, t.accent))
            .child(div().min_w_0().truncate().font_weight(FontWeight::MEDIUM).text_size(px(13.)).child("Threads"))
            .child(div().flex_1())
            .child(
                h_flex()
                    .flex_none()
                    .p(px(2.))
                    .gap(px(1.))
                    .rounded(px(8.))
                    .bg(t.shadow.opacity(0.2))
                    .child(segment(ThreadFilter::All, "All", all, &t, cx))
                    .child(segment(ThreadFilter::Open, "Open", all - closed, &t, cx))
                    .child(segment(ThreadFilter::Resolved, "Resolved", closed, &t, cx)),
            );

        // Only the rows in view (and one more each way) are built: a review
        // can hold hundreds of threads, and the list is drawn with every
        // frame of the pane, scrolling the diff included.
        let (entries, total) = entries(&files);
        let scrolled = -f32::from(self.list_scroll.offset().y);
        let viewport = match f32::from(self.list_scroll.bounds().size.height) {
            // Before the list was first laid out: a screenful.
            height if height > 0. => height,
            _ => window.viewport_size().height.into(),
        };
        let from = entries.partition_point(|entry| entry.top + entry.height <= scrolled).saturating_sub(1);
        let to = (entries.partition_point(|entry| entry.top < scrolled + viewport) + 1).min(entries.len());
        let space_above = entries.get(from).map_or(total, |entry| entry.top);
        let space_below = total - entries.get(to).map_or(total, |entry| entry.top);
        let mut rows: Vec<AnyElement> = Vec::new();
        for entry in &entries[from..to] {
            let file = &files[entry.file];
            let Some(index) = entry.thread else {
                let path = Path::new(&file.path);
                let name = path.file_name().map_or_else(|| file.path.clone(), |name| name.to_string_lossy().into_owned());
                let directory = path.parent().map(|parent| parent.to_string_lossy().replace('\\', "/")).unwrap_or_default();
                let first = file.threads.first().map(|summary| summary.thread);
                rows.push(
                    h_flex()
                        .id(SharedString::from(format!("review-list-file-{}", file.path)))
                        .flex_none()
                        .h(px(FILE_HEIGHT))
                        .px(px(8.))
                        .gap(px(6.))
                        .rounded(px(7.))
                        .cursor_pointer()
                        .hover(|style| style.bg(t.text.opacity(0.04)))
                        .child(Icon::new(IconName::ChevronDown).size(px(12.)).text_color(t.text_muted).flex_none())
                        .child(file_icon(path, t.text_muted, &t).size(px(14.)).flex_none())
                        .child(
                            div()
                                .flex_none()
                                .font_weight(FontWeight::MEDIUM)
                                .text_size(px(12.5))
                                .text_color(if file.removed { t.text_muted } else { t.text })
                                .when(file.removed, |this| this.line_through())
                                .child(name),
                        )
                        .child(div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(if file.removed {
                            "removed".to_string()
                        } else {
                            directory
                        }))
                        .child(div().flex_1())
                        .child(
                            div()
                                .flex_none()
                                .px(px(6.))
                                .rounded(px(5.))
                                .bg(t.text.opacity(0.06))
                                .text_size(px(11.))
                                .text_color(t.text_muted)
                                .child(file.threads.len().to_string()),
                        )
                        .when_some(first, |this, first| {
                            this.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.list_focus.focus(window, cx);
                                this.jump(first, cx);
                            }))
                        })
                        .into_any_element(),
                );
                continue;
            };
            let summary = &file.threads[index];
            let id = summary.thread;
            let current = self.current == Some(id);
            let (icon, color) = marker_face(summary.marker, &t);
            let (state, state_color) = state_text(summary, &t);
            let text = if summary.first_line.is_empty() { "(no text yet)".to_string() } else { summary.first_line.clone() };
            rows.push(
                h_flex()
                    .id(("review-list-thread", id.0))
                    .flex_none()
                    .h(px(ROW_HEIGHT))
                    .pt(px(5.))
                    .pr(px(8.))
                    .pb(px(5.))
                    .pl(px(30.))
                    .gap(px(8.))
                    .items_start()
                    .rounded(px(7.))
                    .cursor_pointer()
                    .when(current, |this| this.bg(t.accent_tint))
                    .when(!current, |this| this.hover(|style| style.bg(t.text.opacity(0.04))))
                    .child(div().flex_none().pt(px(2.)).child(Icon::new(icon).size(px(14.)).text_color(color)))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(1.))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(12.5))
                                    .text_color(if summary.state.is_closed() { t.text_secondary } else { t.text })
                                    .child(text),
                            )
                            .child(
                                h_flex()
                                    .gap(px(6.))
                                    .text_size(px(11.5))
                                    .child(
                                        div()
                                            .flex_none()
                                            .font_family(t.mono_font.clone())
                                            .text_size(px(11.))
                                            .text_color(t.text_muted)
                                            .child(line_label(&summary.range)),
                                    )
                                    .child(div().flex_none().text_color(state_color).child(state))
                                    .child(
                                        div().min_w_0().truncate().text_color(t.text_muted).child(format!("\u{b7} {}", outcome(summary))),
                                    ),
                            ),
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.list_focus.focus(window, cx);
                        this.jump(id, cx);
                    }))
                    .into_any_element(),
            );
        }
        let empty = entries.is_empty().then(|| {
            let what = match self.filter {
                ThreadFilter::All => "No threads yet. Press C on a line, or drag in the lane.",
                ThreadFilter::Open => "No open threads.",
                ThreadFilter::Resolved => "No resolved threads.",
            };
            div().px(px(14.)).pt(px(4.)).text_size(px(12.)).text_color(t.text_muted).child(what)
        });

        v_flex()
            .id("review-threads")
            .size_full()
            .overflow_hidden()
            .border_t_1()
            .border_color(t.border)
            .child(header)
            .child(
                v_flex()
                    .id("review-threads-rows")
                    .key_context(LIST_CONTEXT)
                    .track_focus(&self.list_focus)
                    .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.select(false, cx)))
                    .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.select(true, cx)))
                    .on_action(cx.listener(|this, _: &OpenSelected, _, cx| {
                        if let Some(id) = this.current {
                            this.jump(id, cx);
                        }
                    }))
                    .flex_1()
                    .min_h_0()
                    .px(px(6.))
                    .pb(px(6.))
                    .overflow_y_scroll()
                    .track_scroll(&self.list_scroll)
                    .when(focused, |this| this.border_l_2().border_color(t.accent_border))
                    .child(div().flex_none().h(px(space_above)))
                    .children(rows)
                    .child(div().flex_none().h(px(space_below)))
                    .children(empty),
            )
            .into_any_element()
    }
}
