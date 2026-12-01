//! The transcript's smaller pieces: a finished turn's one-line fold, image
//! cards (fitted; a click zooms, the caption bar opens and copies), plans,
//! notices, the streaming dots, the compaction dividers and summary card,
//! and the chips, pills and buttons the other cards share. The prompt card
//! is [`super::prompt_card`].

use std::{path::Path, time::Duration};

use dove_agents::{ImageSource as Source, Item, NoticeLevel as ItemNoticeLevel, PlanStatus};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _, h_flex,
    spinner::Spinner,
    text::TextView,
    tooltip::{ManagedTooltipExt as _, Tooltip},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{AgentPanel, Tag, changes::Outcome, clip, first_line, format_age, format_count, format_span, prose::Segment, span_change};
use crate::{actions::OpenMcpSettings, motion, panes::file_icon, theme::Tokens};

/// How Flock's MCP notices end when a server needs a sign-in; such a notice
/// opens that page.
const MCP_SIGN_IN_HINT: &str = "needs sign-in — Settings → MCP";
/// One cycle of the streaming dots.
const DOTS_CYCLE: Duration = Duration::from_millis(1200);
/// The streaming dots' opacities without motion: clay fading out.
const DOTS_REST: [f32; 3] = [1., 0.6, 0.333];
/// An image card's picture area.
const SHOT_HEIGHT: f32 = 206.;
const SHOT_MAX_H: f32 = 190.;
const SHOT_MAX_W: f32 = 640.;
/// The width of a summary row's label.
const SUMMARY_LABEL_W: f32 = 64.;

/// A raised card: the Flock graph, Changes, images and summaries.
pub(super) fn card(t: &Tokens) -> Div {
    v_flex()
        .w_full()
        .rounded(px(12.))
        .bg(t.pill_bg.opacity(0.48))
        .border_1()
        .border_color(t.border_strong)
        .overflow_hidden()
}

/// A file chip: its icon and name, and `extra` (a line range) muted.
pub(super) fn file_chip(path: &Path, extra: Option<SharedString>, t: &Tokens) -> Div {
    let name = path
        .file_name()
        .map_or_else(|| path.to_string_lossy().into_owned(), |name| name.to_string_lossy().into_owned());
    h_flex()
        .flex_none()
        .gap(px(5.))
        .pl(px(5.))
        .pr(px(7.))
        .py(px(2.))
        .rounded(px(6.))
        .bg(t.pill_bg)
        .child(file_icon(path, t.text_muted, t).size(px(12.)))
        .child(div().text_size(px(11.5)).text_color(t.text_secondary).child(SharedString::from(name)))
        .when_some(extra, |this, extra| this.child(div().text_size(px(11.5)).text_color(t.text_muted).child(extra)))
}

/// `+14 −1` in the git colours; a side that is zero is left out.
pub(super) fn counts(added: usize, removed: usize, t: &Tokens) -> Div {
    h_flex()
        .flex_none()
        .gap(px(6.))
        .font_family(t.mono_font.clone())
        .text_size(px(11.5))
        .when(added > 0, |this| {
            this.child(div().text_color(t.git_added).child(SharedString::from(format!("+{added}"))))
        })
        .when(removed > 0, |this| {
            this.child(div().text_color(t.git_deleted).child(SharedString::from(format!("\u{2212}{removed}"))))
        })
}

/// A small tinted pill ("12 passed", "needs you").
pub(super) fn pill(label: impl Into<SharedString>, color: Hsla, _: &Tokens) -> Div {
    div()
        .flex_none()
        .px(px(7.))
        .py(px(1.))
        .rounded(px(20.))
        .bg(color.opacity(0.14))
        .text_size(px(11.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(color)
        .child(label.into())
}

/// An outlined button ("Review all", "Undo").
pub(super) fn outline_button(id: impl Into<ElementId>, label: &'static str, t: &Tokens) -> Stateful<Div> {
    let hover = t.hover_bg;
    div()
        .id(id)
        .flex_none()
        .px(px(10.))
        .py(px(4.))
        .rounded(px(8.))
        .border_1()
        .border_color(t.border_strong)
        .text_size(px(12.))
        .text_color(t.text)
        .cursor_pointer()
        .hover(move |this| this.bg(hover))
        .child(label)
}

/// The streaming dots: three clay dots in a travelling wave.
pub(super) fn dots(t: &Tokens, cx: &App) -> AnyElement {
    let cycle = motion::duration(DOTS_CYCLE, cx);
    let accent = t.accent;
    h_flex()
        .flex_none()
        .gap(px(4.))
        .children((0..3u64).map(move |dot| {
            let base = div().size(px(5.)).rounded_full().bg(accent);
            if cycle.is_zero() {
                base.opacity(DOTS_REST[dot as usize]).into_any_element()
            } else {
                base.with_animation(
                    ElementId::NamedInteger("agent-dot".into(), dot),
                    Animation::new(cycle).repeat(),
                    move |dot_el, t| {
                        let phase = (t - dot as f32 / 3.).rem_euclid(1.);
                        let wave = 0.5 + 0.5 * (phase * std::f32::consts::TAU).cos();
                        dot_el.opacity(0.333 + 0.667 * wave)
                    },
                )
                .into_any_element()
            }
        }))
        .into_any_element()
}

/// A compaction summary as labelled rows, when its markdown has sections
/// ("## Goal", "**Decided**: …", "Open: …"); `None` to draw it as markdown.
pub(super) fn summary_rows(summary: &str) -> Option<Vec<(String, String)>> {
    let mut rows: Vec<(String, String)> = Vec::new();
    let push_text = |rows: &mut Vec<(String, String)>, text: &str| {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        if let Some((_, body)) = rows.last_mut() {
            if !body.is_empty() {
                body.push(' ');
            }
            body.push_str(text);
        }
    };
    for line in summary.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let item = line
            .strip_prefix("- ")
            .or_else(|| line.strip_prefix("* "))
            .unwrap_or(line);
        if let Some(heading) = line.strip_prefix('#') {
            rows.push((heading.trim_start_matches('#').trim().trim_end_matches(':').to_string(), String::new()));
        } else if let Some(rest) = item.strip_prefix("**")
            && let Some((label, body)) = rest.split_once("**")
        {
            let label = label.trim().trim_end_matches(':');
            rows.push((label.to_string(), String::new()));
            push_text(&mut rows, body.trim_start_matches(':'));
        } else if let Some((label, body)) = line.split_once(": ")
            && is_label(label)
        {
            rows.push((label.to_string(), String::new()));
            push_text(&mut rows, body);
        } else if rows.is_empty() {
            return None;
        } else {
            push_text(&mut rows, item);
        }
    }
    (rows.len() >= 2 && rows.iter().all(|(label, body)| !label.is_empty() && !body.is_empty())).then_some(rows)
}

/// "Goal", "Next steps": a short capitalised phrase.
fn is_label(text: &str) -> bool {
    text.chars().next().is_some_and(char::is_uppercase)
        && text.split_whitespace().count() <= 2
        && text.chars().count() <= 16
        && text.chars().all(|c| c.is_alphabetic() || c == ' ')
}

impl AgentPanel {
    /// A turn's one line: its prompt, what it amounted to, and its age (or
    /// its compaction tag). A click folds or unfolds it.
    pub(super) fn render_folded(&self, turn: usize, open: bool, t: &Tokens, cx: &Context<Self>) -> AnyElement {
        let Some(view) = self.turns.get(turn) else {
            return div().into_any_element();
        };
        let Some(session) = &self.session else {
            return div().into_any_element();
        };
        let session = session.read(cx);
        let items = session.items();
        let Some(user) = view.turn.user else {
            return div().into_any_element();
        };
        let prompt = match items.get(user) {
            Some(Item::User { text, .. }) => clip(first_line(text), 120),
            _ => SharedString::default(),
        };
        let mut meta: Vec<String> = Vec::new();
        let range = view.turn.range.clone();
        let in_turn = || items[range.start.min(items.len())..range.end.min(items.len())].iter();
        let tasks = in_turn()
            .filter(|item| matches!(item, Item::Tool(call) if call.kind == dove_agents::ToolKind::Task))
            .count();
        if tasks > 0 {
            meta.push(if tasks == 1 { "handed to an agent".into() } else { format!("handed to {tasks} agents") });
        }
        let diagram = range.clone().any(|ix| {
            self.rows
                .get(ix)
                .is_some_and(|row| row.segments.iter().any(|segment| matches!(segment, Segment::Mermaid { .. })))
        });
        if diagram {
            meta.push("diagram".into());
        }
        let images = in_turn().filter(|item| matches!(item, Item::Image { .. })).count();
        if images > 0 {
            meta.push(if images == 1 { "image".into() } else { format!("{images} images") });
        }
        let files = view.changes.len();
        if files > 0 {
            let noun = if files == 1 { "file" } else { "files" };
            let verb = match self.outcomes.get(&view.turn.range.start) {
                Some(Outcome::Kept) => "kept",
                Some(Outcome::Undone) => "undone",
                None => "changed",
            };
            meta.push(format!("{files} {noun} {verb}"));
        }
        let age = session.times().get(user).copied().map(format_age).unwrap_or_default();
        let hover = t.hover_bg;
        h_flex()
            .id(ElementId::NamedInteger("agent-turn".into(), turn as u64))
            .w_full()
            .min_w_0()
            .gap(px(8.))
            .px(px(10.))
            .py(px(if view.tag.is_some() { 2. } else { 6. }))
            .rounded(px(9.))
            .cursor_pointer()
            .hover(move |this| this.bg(hover))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_turn(turn, cx)))
            .child(
                Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight })
                    .size(px(12.))
                    .text_color(t.line_number),
            )
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_size(px(12.5))
                    .text_color(t.text_secondary)
                    .child(prompt),
            )
            .when(!meta.is_empty(), |this| {
                this.child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .text_size(px(12.))
                        .text_color(t.text_muted)
                        .child(SharedString::from(format!("· {}", meta.join(" · ")))),
                )
            })
            .child(div().flex_1())
            .map(|this| match view.tag {
                Some(tag) => this.child(
                    div()
                        .flex_none()
                        .px(px(7.))
                        .py(px(1.))
                        .rounded(px(20.))
                        .bg(t.pill_bg)
                        .text_size(px(10.5))
                        .text_color(t.text_muted)
                        .child(match tag {
                            Tag::Summarizing => "summarizing",
                            Tag::Summarized => "summarized",
                        }),
                ),
                None => this.child(div().flex_none().text_size(px(12.)).text_color(t.text_muted).child(age)),
            })
            .into_any_element()
    }

    /// An image card: the picture fitted (a click zooms it) over a caption
    /// bar with its name, size and source, Open and Copy.
    pub(super) fn render_image(&self, item: usize, t: &Tokens, cx: &Context<Self>) -> AnyElement {
        let Some(session) = &self.session else {
            return div().into_any_element();
        };
        let Some(Item::Image {
            path,
            caption,
            width,
            height,
            source,
            ..
        }) = session.read(cx).items().get(item)
        else {
            return div().into_any_element();
        };
        let (w, h) = (*width.max(&1) as f32, *height.max(&1) as f32);
        let scale = (SHOT_MAX_H / h).min(SHOT_MAX_W / w).min(1.);
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let origin = match source {
            Source::Screenshot => "captured from dove",
            Source::File => "from a file",
            Source::Generated => "generated",
        };
        let mut meta = format!("{width} × {height} · {origin}");
        if let Some(caption) = caption.as_deref().map(str::trim).filter(|caption| !caption.is_empty()) {
            meta.push_str(" · ");
            meta.push_str(caption);
        }
        let (muted, hover) = (t.text_muted, t.text);
        let open_path = path.clone();
        let copy_path = path.clone();
        card(t)
            .child(
                div()
                    .id(ElementId::NamedInteger("agent-image".into(), item as u64))
                    .w_full()
                    .h(px(SHOT_HEIGHT))
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(t.well_bg)
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.zoom = Some(item);
                        cx.notify();
                    }))
                    .child(
                        img(path.clone())
                            .w(px(w * scale))
                            .h(px(h * scale))
                            .rounded(px(10.))
                            .object_fit(ObjectFit::Contain),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap(px(8.))
                    .px(px(12.))
                    .py(px(7.))
                    .child(Icon::new(IconName::Image).size(px(12.)).text_color(t.text_muted))
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(12.))
                            .text_color(t.text_secondary)
                            .child(SharedString::from(name)),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(px(12.))
                            .text_color(t.text_muted)
                            .child(SharedString::from(meta)),
                    )
                    .child(div().flex_1())
                    .child(
                        h_flex()
                            .id(ElementId::NamedInteger("agent-image-open".into(), item as u64))
                            .flex_none()
                            .gap(px(4.))
                            .text_color(muted)
                            .cursor_pointer()
                            .hover(move |this| this.text_color(hover))
                            .child(div().text_size(px(11.5)).child("Open"))
                            .child(Icon::new(IconName::ExternalLink).size(px(11.)))
                            .on_click(move |_, _, cx| cx.open_with_system(&open_path)),
                    )
                    .child(div().w(px(8.)))
                    .child(
                        div()
                            .id(ElementId::NamedInteger("agent-image-copy".into(), item as u64))
                            .flex_none()
                            .text_color(muted)
                            .cursor_pointer()
                            .hover(move |this| this.text_color(hover))
                            .child(Icon::new(IconName::Copy).size(px(12.)))
                            .managed_tooltip(|window, cx| Tooltip::new("Copy the image").build(window, cx))
                            .on_click(move |_, _, cx| copy_image(&copy_path, cx)),
                    ),
            )
            .into_any_element()
    }

    /// The zoomed image over the whole block: Esc or a click closes it.
    pub(super) fn render_zoom(&self, item: usize, t: &Tokens, _: &mut Window, cx: &Context<Self>) -> Option<AnyElement> {
        let session = self.session.as_ref()?.read(cx);
        let Some(Item::Image { path, .. }) = session.items().get(item) else {
            return None;
        };
        let enter = motion::duration(super::BLOCK_ENTER, cx);
        let overlay = div()
            .id("agent-zoom")
            .absolute()
            .inset_0()
            .p(px(24.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(t.radius_pane)
            .bg(t.scrim)
            .backdrop_blur(t.scrim_blur)
            .cursor_pointer()
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.zoom = None;
                cx.notify();
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    this.zoom = None;
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .child(
                img(path.clone())
                    .size_full()
                    .rounded(px(10.))
                    .object_fit(ObjectFit::Contain),
            );
        Some(if enter.is_zero() {
            overlay.into_any_element()
        } else {
            overlay
                .with_animation("agent-zoom-in", Animation::new(enter), |overlay, t| overlay.opacity(t))
                .into_any_element()
        })
    }

    /// A plan: numbered steps with their state.
    pub(super) fn render_plan(&self, item: usize, t: &Tokens, cx: &Context<Self>) -> AnyElement {
        let Some(session) = &self.session else {
            return div().into_any_element();
        };
        let Some(Item::Plan { entries, .. }) = session.read(cx).items().get(item) else {
            return div().into_any_element();
        };
        v_flex()
            .w_full()
            .gap(px(6.))
            .children(entries.iter().enumerate().map(|(ix, entry)| {
                let (icon, color) = match entry.status {
                    PlanStatus::Pending => (IconName::Circle, t.line_number),
                    PlanStatus::InProgress => (IconName::Timer, t.warning),
                    PlanStatus::Done => (IconName::CircleCheck, t.status_done),
                };
                h_flex()
                    .w_full()
                    .h(px(30.))
                    .px(px(10.))
                    .gap(px(9.))
                    .rounded(px(8.))
                    .bg(t.well_bg)
                    .child(
                        div()
                            .flex_none()
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.5))
                            .text_color(t.text_muted)
                            .child(SharedString::from((ix + 1).to_string())),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(t.row_size)
                            .text_color(t.text)
                            .child(SharedString::from(entry.text.clone())),
                    )
                    .child(Icon::new(icon).size(px(13.)).text_color(color))
            }))
            .into_any_element()
    }

    /// A notice: info, a warning or an error; Flock's MCP sign-in notices
    /// open the MCP settings.
    pub(super) fn render_notice(&self, item: usize, t: &Tokens, cx: &Context<Self>) -> AnyElement {
        let Some(session) = &self.session else {
            return div().into_any_element();
        };
        let Some(Item::Notice { level, text, .. }) = session.read(cx).items().get(item) else {
            return div().into_any_element();
        };
        let (icon, color, ink) = match level {
            ItemNoticeLevel::Info => (IconName::Info, t.text_muted, t.text_secondary),
            ItemNoticeLevel::Warning => (IconName::TriangleAlert, t.warning, t.warning),
            ItemNoticeLevel::Error => (IconName::CircleX, t.danger, t.danger),
        };
        let notice = h_flex()
            .w_full()
            .items_start()
            .gap(px(8.))
            .text_size(t.row_size)
            .child(div().pt(px(1.)).child(Icon::new(icon).size(px(14.)).text_color(color)));
        let label = SharedString::from(text.clone());
        if text.ends_with(MCP_SIGN_IN_HINT) {
            notice
                .id(ElementId::NamedInteger("agent-notice-mcp".into(), item as u64))
                .cursor_pointer()
                .hover(|style| style.opacity(0.75))
                .on_click(|_, window, cx| window.dispatch_action(Box::new(OpenMcpSettings), cx))
                .child(div().flex_1().min_w_0().text_color(t.link).child(label))
                .into_any_element()
        } else {
            notice
                .child(div().flex_1().min_w_0().text_color(ink).child(label))
                .into_any_element()
        }
    }

    /// The divider while a compaction runs, with its live time.
    pub(super) fn render_compacting(&self, t: &Tokens, cx: &Context<Self>) -> AnyElement {
        let Some(compacting) = self.session.as_ref().and_then(|session| session.read(cx).compacting().cloned()) else {
            return div().into_any_element();
        };
        let line = || div().flex_1().h(px(1.)).bg(t.accent.opacity(0.333));
        let turns = if compacting.turns == 1 {
            "summarizing 1 earlier turn".to_string()
        } else {
            format!("summarizing {} earlier turns", compacting.turns)
        };
        let took = compacting.started.elapsed();
        self.clock_drawn(span_change(took));
        h_flex()
            .w_full()
            .gap(px(10.))
            .child(line())
            .child(
                h_flex()
                    .flex_none()
                    .gap(px(8.))
                    .px(px(12.))
                    .py(px(5.))
                    .rounded(px(20.))
                    .bg(t.accent.opacity(0.1))
                    .border_1()
                    .border_color(t.accent.opacity(0.333))
                    .child(Spinner::new().xsmall().color(t.accent))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.accent)
                            .child("Compacting"),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(t.text_secondary)
                            .child(SharedString::from(format!("{turns} · {}", format_span(took)))),
                    ),
            )
            .child(line())
            .into_any_element()
    }

    /// The divider after a compaction: its numbers and View summary.
    pub(super) fn render_compacted(&self, compaction: usize, t: &Tokens, cx: &Context<Self>) -> AnyElement {
        let Some(done) = self
            .session
            .as_ref()
            .and_then(|session| session.read(cx).compactions().get(compaction).cloned())
        else {
            return div().into_any_element();
        };
        let open = self.summary_open.contains(&compaction);
        let line = || div().flex_1().h(px(1.)).bg(t.border_strong);
        let kept = if done.kept_turns == 1 {
            "kept the last turn".to_string()
        } else {
            format!("kept the last {} turns", done.kept_turns)
        };
        let (link, hover) = (t.accent, t.accent.opacity(0.8));
        h_flex()
            .w_full()
            .gap(px(10.))
            .child(line())
            .child(
                h_flex()
                    .flex_none()
                    .gap(px(8.))
                    .px(px(12.))
                    .py(px(5.))
                    .rounded(px(20.))
                    .bg(t.pill_bg.opacity(0.8))
                    .border_1()
                    .border_color(t.border_strong)
                    .child(Icon::new(IconName::Layers).size(px(13.)).text_color(t.text_muted))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text)
                            .child("Compacted"),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(t.text_muted)
                            .child(SharedString::from(format!(
                                "{} → {} tokens · {kept}",
                                format_count(done.before),
                                format_count(done.after)
                            ))),
                    )
                    .child(
                        div()
                            .id(ElementId::NamedInteger("agent-view-summary".into(), compaction as u64))
                            .text_size(px(12.))
                            .text_color(link)
                            .cursor_pointer()
                            .hover(move |this| this.text_color(hover))
                            .child(if open { "Hide summary" } else { "View summary" })
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_summary(compaction, cx))),
                    ),
            )
            .child(line())
            .into_any_element()
    }

    /// What a compaction kept: labelled rows when the summary has sections,
    /// else its markdown.
    pub(super) fn render_summary(&self, compaction: usize, t: &Tokens, cx: &Context<Self>) -> AnyElement {
        let Some(done) = self
            .session
            .as_ref()
            .and_then(|session| session.read(cx).compactions().get(compaction).cloned())
        else {
            return div().into_any_element();
        };
        let title = if done.turns == 1 { "Summary of 1 turn".to_string() } else { format!("Summary of {} turns", done.turns) };
        let body = match summary_rows(&done.summary) {
            Some(rows) => v_flex()
                .w_full()
                .gap(px(6.))
                .children(rows.into_iter().map(|(label, text)| {
                    h_flex()
                        .w_full()
                        .items_start()
                        .gap(px(10.))
                        .child(
                            div()
                                .flex_none()
                                .w(px(SUMMARY_LABEL_W))
                                .text_size(px(12.))
                                .text_color(t.text_muted)
                                .child(SharedString::from(label)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(12.5))
                                .text_color(t.text_secondary)
                                .child(SharedString::from(text)),
                        )
                }))
                .into_any_element(),
            None => div()
                .w_full()
                .text_size(px(12.5))
                .text_color(t.text_secondary)
                .child(
                    TextView::markdown(
                        ElementId::NamedInteger("agent-summary-text".into(), compaction as u64),
                        SharedString::from(done.summary.clone()),
                    )
                    .selectable(true),
                )
                .into_any_element(),
        };
        card(t)
            .gap(px(8.))
            .px(px(14.))
            .py(px(12.))
            .child(
                h_flex()
                    .id(ElementId::NamedInteger("agent-summary".into(), compaction as u64))
                    .w_full()
                    .gap(px(8.))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_summary(compaction, cx)))
                    .child(Icon::new(IconName::Layers).size(px(13.)).text_color(t.text_muted))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text)
                            .child(SharedString::from(title)),
                    )
                    .child(div().text_size(px(12.)).text_color(t.text_muted).child(SharedString::from(format!(
                        "what {} remembers",
                        self.name
                    ))))
                    .child(div().flex_1())
                    .child(Icon::new(IconName::ChevronDown).size(px(12.)).text_color(t.text_muted)),
            )
            .child(body)
            .into_any_element()
    }

    fn toggle_summary(&mut self, compaction: usize, cx: &mut Context<Self>) {
        if !self.summary_open.remove(&compaction) {
            self.summary_open.insert(compaction);
        }
        self.rebuild_blocks(true, cx);
        cx.notify();
    }
}

/// Put the image at `path` on the clipboard.
fn copy_image(path: &Path, cx: &mut App) {
    let format = match path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("jpg" | "jpeg") => ImageFormat::Jpeg,
        Some("gif") => ImageFormat::Gif,
        Some("webp") => ImageFormat::Webp,
        Some("bmp") => ImageFormat::Bmp,
        Some("svg") => ImageFormat::Svg,
        _ => ImageFormat::Png,
    };
    match std::fs::read(path) {
        Ok(bytes) => cx.write_to_clipboard(ClipboardItem::new_image(&Image::from_bytes(format, bytes))),
        Err(err) => log::warn!("copying {} failed: {err}", path.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn summaries_with_sections_become_labelled_rows() {
        let summary = "## Goal\nPer-project gutter debounce.\n\n## Decided\n- Project settings win.\n- Default stays 150 ms.\n";
        assert_eq!(
            summary_rows(summary),
            Some(vec![
                ("Goal".into(), "Per-project gutter debounce.".into()),
                ("Decided".into(), "Project settings win. Default stays 150 ms.".into()),
            ])
        );
        let bold = "- **Goal**: debounce\n- **Open:** docs page\n";
        assert_eq!(
            summary_rows(bold),
            Some(vec![("Goal".into(), "debounce".into()), ("Open".into(), "docs page".into())])
        );
        let colon = "Goal: a\nChanged: settings.rs (+14 −1)\n";
        assert_eq!(summary_rows(colon).map(|rows| rows.len()), Some(2));
        assert_eq!(summary_rows("We talked about the gutter and decided things."), None);
    }
}
