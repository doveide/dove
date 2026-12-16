//! The compare document (frame C1, "Editor group · Compare"): under its
//! tab ("detect_encoding · 2410 ↔ 2412", Side by side | Inline in the tab
//! bar) the selected function's summary (its name, how similar the two
//! are, what changed), the two builds' C side by side with the runs both
//! have folded, and under them how the two were matched and the added
//! lines as instructions.

use std::{collections::HashSet, ops::Range, rc::Rc};

use dove_binary::wire::{decompile::PseudoLine, instructions::Instruction};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    Other,
    comparison::{Comparison, Kind, Load},
    model::{self, Cell, Row},
    page,
    sidebar::CompareSidebar,
};
use crate::{
    binary::session::{BinaryKey, BinarySession, Shown, Stop, Target},
    pages::binary::{
        assembly::format,
        code::{fetch, style},
        document::{Crumb, Document, DocumentId, DocumentView, Kind as DocumentKind},
    },
    theme::{Tokens, tokens, with_alpha},
};

pub const KIND: DocumentKind = DocumentKind { name: "compare", open };

/// The columns' rows (a fold's is taller).
const ROW: f32 = 20.;
const FOLD_ROW: f32 = 26.;
/// The bottom halves' height.
const BOTTOM: f32 = 238.;

fn open(id: &DocumentId, session: &Entity<BinarySession>, _: &mut Window, cx: &mut App) -> Option<Rc<dyn DocumentView>> {
    let other = Other::parse(&id.key)?;
    let (session, key) = (session.clone(), id.binary);
    let doc = cx.new(|cx| CompareDocument::new(session, key, other, cx));
    Some(Rc::new(doc))
}

pub struct CompareDocument {
    key: BinaryKey,
    other: Other,
    comparison: Entity<Comparison>,
    sidebar: Entity<CompareSidebar>,
    /// Folds opened by a click, by row (of the shown function).
    unfolded: HashSet<usize>,
    shown_for: Option<(Kind, usize)>,
    scroll: ScrollHandle,
    focus_handle: FocusHandle,
    _subscription: Subscription,
}

impl CompareDocument {
    fn new(session: Entity<BinarySession>, key: BinaryKey, other: Other, cx: &mut Context<Self>) -> Self {
        let comparison = cx.new(|cx| Comparison::new(session, key, other.clone(), cx));
        let sidebar = cx.new(|cx| CompareSidebar::new(comparison.clone(), cx));
        let subscription = cx.observe(&comparison, |this, comparison, cx| {
            let selected = comparison.read(cx).selected;
            if selected != this.shown_for {
                this.shown_for = selected;
                this.unfolded.clear();
                this.scroll.set_offset(point(px(0.), px(0.)));
            }
            cx.notify();
        });
        Self {
            key,
            other,
            comparison,
            sidebar,
            unfolded: HashSet::new(),
            shown_for: None,
            scroll: ScrollHandle::new(),
            focus_handle: cx.focus_handle(),
            _subscription: subscription,
        }
    }

    /// The sidebar's view of this comparison.
    pub fn sidebar(&self) -> Entity<CompareSidebar> {
        self.sidebar.clone()
    }

    /// Open `name` (a function the newer build calls) in the newer build.
    fn open_in_new(comparison: &Entity<Comparison>, name: String, cx: &mut App) {
        let comparison = comparison.read(cx);
        let session = comparison.session().clone();
        let (key, path) = (comparison.new.key, comparison.new.path.clone());
        let key = match (key, path) {
            (Some(key), _) => key,
            (None, Some(path)) => session.update(cx, |session, cx| session.open(path, cx)),
            (None, None) => return,
        };
        let address = name.strip_prefix("sub_").and_then(|hex| u64::from_str_radix(hex, 16).ok());
        let target = match address {
            Some(address) => Target { function: None, address: Some(address) },
            None => Target { function: Some(name), address: None },
        };
        session.update(cx, |session, cx| session.show(key, target, cx)).detach();
    }

    fn render_summary(&self, comparison: &Comparison, t: &Tokens) -> Option<Div> {
        let (kind, _) = comparison.selected?;
        let name = comparison.selected_name()?;
        let shown = &comparison.shown;
        let (chip, chip_color) = match kind {
            Kind::Changed => (format!("{}% similar", comparison.selected_pair().map_or(0, |pair| pair.percent())), t.yellow),
            Kind::Added => (format!("only in {}", comparison.new.label), t.green),
            Kind::Removed => (format!("only in {}", comparison.old.label), t.red),
        };
        let facts = match (kind, comparison.selected_pair()) {
            (Kind::Changed, Some(pair)) => Some(model::pair_facts(pair, shown.detail.as_ref().map(|detail| &detail.blocks))),
            _ => None,
        };
        let sentence = match (&shown.summary, &shown.detail) {
            (Some(summary), _) => Some(summary.clone()),
            (None, Some(detail)) if detail.pair.is_some() => Some(model::change_facts(&comparison.new.label, detail)),
            _ => None,
        };
        let callee = comparison.new_callee();
        let entity = self.comparison.clone();
        Some(
            h_flex()
                .flex_none()
                .w_full()
                .gap(px(10.))
                .px(px(16.))
                .py(px(12.))
                .border_b_1()
                .border_color(t.veil(0x0f))
                .child(Icon::new(IconName::Sparkles).flex_none().size(px(12.13)).text_color(t.purple))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(3.))
                        .child(
                            h_flex()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .flex_none()
                                        .text_size(px(13.5))
                                        .line_height(px(16.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(t.text)
                                        .child(name),
                                )
                                .child(
                                    h_flex()
                                        .flex_none()
                                        .gap(px(5.))
                                        .pl(px(6.))
                                        .pr(px(7.))
                                        .py(px(1.))
                                        .rounded(px(8.))
                                        .bg(with_alpha(chip_color, 0x24))
                                        .child(div().size(px(6.)).rounded_full().bg(chip_color))
                                        .child(
                                            div()
                                                .text_size(px(11.))
                                                .line_height(px(13.))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(chip_color)
                                                .child(chip),
                                        ),
                                )
                                .children(facts.map(|facts| {
                                    div().flex_none().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_muted).child(facts)
                                })),
                        )
                        .children(sentence.map(|sentence| {
                            div().w_full().text_size(px(12.)).line_height(px(18.)).text_color(t.text_secondary).child(sentence)
                        })),
                )
                .children(callee.map(|callee| {
                    let label = format!("Open {callee}");
                    h_flex()
                        .id("binary-compare-open")
                        .flex_none()
                        .gap(px(6.))
                        .px(px(9.))
                        .py(px(3.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(t.veil(0x24))
                        .cursor_pointer()
                        .hover(|this| this.bg(t.veil(0x0a)))
                        .text_size(px(12.))
                        .line_height(px(15.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.text)
                        .child(label)
                        .on_click(move |_, _, cx| Self::open_in_new(&entity, callee.clone(), cx))
                })),
        )
    }

    /// A column's head: the file, "older" or "newer".
    fn column_head(name: SharedString, newer: bool, t: &Tokens) -> Div {
        let icon = crate::panes::file_icon(std::path::Path::new(name.as_ref()), t.text_muted, t).flex_none().size(px(14.));
        h_flex()
            .flex_none()
            .w_full()
            .h(px(32.))
            .px(px(14.))
            .gap(px(8.))
            .child(icon)
            .child(
                div()
                    .flex_none()
                    .text_size(px(12.5))
                    .line_height(px(15.))
                    .when(newer, |this| this.font_weight(FontWeight::MEDIUM).text_color(t.text))
                    .when(!newer, |this| this.text_color(t.text_secondary))
                    .child(name),
            )
            .child(div().flex_none().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_faint).child(if newer {
                "newer"
            } else {
                "older"
            }))
    }

    /// One side of a line row: address, line number, gutter, C.
    fn line_cell(line: Option<(usize, &PseudoLine)>, changed: Option<Hsla>, blank: bool, t: &Tokens) -> Div {
        let row = h_flex().flex_1().min_w_0().h(px(ROW)).overflow_hidden().whitespace_nowrap().font_family(t.mono_font.clone());
        if blank {
            return row.bg(t.veil(0x06));
        }
        let Some((index, line)) = line else {
            return row;
        };
        let address = line.source.as_ref().map(|source| fetch::address_label(source.address));
        let text = SharedString::from(line.shown().to_owned());
        let highlights: Vec<(Range<usize>, HighlightStyle)> = style::spans(line)
            .into_iter()
            .map(|span| (span.range, HighlightStyle { color: Some(span.class.color(t)), ..HighlightStyle::default() }))
            .collect();
        row.when_some(changed, |this, color| this.bg(with_alpha(color, 0x1a)))
            .child(
                h_flex()
                    .flex_none()
                    .w(px(78.))
                    .h(px(ROW))
                    .pr(px(10.))
                    .justify_end()
                    .text_size(px(11.))
                    .text_color(t.syntax.address)
                    .children(address),
            )
            .child(
                h_flex()
                    .flex_none()
                    .w(px(34.))
                    .h(px(ROW))
                    .pr(px(10.))
                    .justify_end()
                    .text_size(px(11.5))
                    .text_color(t.line_number)
                    .child((index + 1).to_string()),
            )
            .child(div().flex_none().w(px(3.)).h(px(ROW)).when_some(changed, |this, color| this.bg(color)))
            .child(div().flex_none().w(px(10.)))
            .child(
                div()
                    .flex_none()
                    .text_size(px(12.5))
                    .line_height(px(17.))
                    .text_color(t.code_text)
                    .child(StyledText::new(text).with_highlights(highlights)),
            )
    }

    /// A fold on one side: "lines 1–34 are the same", a click opens it.
    fn fold_cell(lines: &Range<usize>, row: usize, t: &Tokens, this: &Entity<Self>) -> Div {
        h_flex().flex_1().min_w_0().h(px(FOLD_ROW)).pl(px(125.)).gap(px(6.)).child(
            h_flex()
                .id(("binary-compare-fold", row))
                .flex_none()
                .gap(px(6.))
                .pl(px(6.))
                .pr(px(8.))
                .py(px(2.))
                .rounded(px(5.))
                .bg(t.veil(0x0d))
                .cursor_pointer()
                .hover(|this| this.bg(t.veil(0x14)))
                .child(Icon::new(IconName::ChevronsUpDown).flex_none().size(px(12.)).text_color(t.text_muted))
                .child(div().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_muted).child(model::fold_label(lines)))
                .on_click({
                    let this = this.clone();
                    move |_, _, cx| {
                        this.update(cx, |this, cx| {
                            this.unfolded.insert(row);
                            cx.notify();
                        })
                    }
                }),
        )
    }

    /// The rows of the shown function, side by side or inline.
    fn render_rows(&self, comparison: &Comparison, t: &Tokens, this: &Entity<Self>) -> Vec<AnyElement> {
        let shown = &comparison.shown;
        let old_line = |index: usize| shown.old_c.as_ref().and_then(|c| c.lines.get(index)).map(|line| (index, line));
        let new_line = |index: usize| shown.new_c.as_ref().and_then(|c| c.lines.get(index)).map(|line| (index, line));
        let (red, green) = (t.red, t.green);
        let mut out = Vec::new();
        for (row, item) in shown.rows.iter().enumerate() {
            match item {
                Row::Fold { old, new } if !self.unfolded.contains(&row) => {
                    if comparison.inline {
                        out.push(h_flex().w_full().child(Self::fold_cell(new, row, t, this)).into_any_element());
                    } else {
                        let old_side =
                            div().flex_1().min_w_0().border_r_1().border_color(t.veil(0x14)).child(Self::fold_cell(old, row, t, this));
                        let new_side = Self::fold_cell(new, row, t, this);
                        out.push(h_flex().w_full().child(old_side).child(new_side).into_any_element());
                    }
                }
                Row::Fold { old, new } => {
                    for (o, n) in old.clone().zip(new.clone()) {
                        out.push(self.line_row(comparison.inline, (old_line(o), None, false), (new_line(n), None, false), t));
                    }
                }
                Row::Line { old, new } => {
                    let old_cell = match *old {
                        Cell::Same(index) => (old_line(index), None, false),
                        Cell::Changed(index) => (old_line(index), Some(red), false),
                        Cell::Blank => (None, None, true),
                    };
                    let new_cell = match *new {
                        Cell::Same(index) => (new_line(index), None, false),
                        Cell::Changed(index) => (new_line(index), Some(green), false),
                        Cell::Blank => (None, None, true),
                    };
                    if comparison.inline {
                        // Inline: a changed line from each side, an equal one once.
                        match (old, new) {
                            (Cell::Same(_), _) => out.push(self.line_row(true, (None, None, false), new_cell, t)),
                            _ => {
                                if !matches!(old, Cell::Blank) {
                                    out.push(self.line_row(true, (None, None, false), old_cell, t));
                                }
                                if !matches!(new, Cell::Blank) {
                                    out.push(self.line_row(true, (None, None, false), new_cell, t));
                                }
                            }
                        }
                    } else {
                        out.push(self.line_row(false, old_cell, new_cell, t));
                    }
                }
            }
        }
        out
    }

    #[allow(clippy::type_complexity)]
    fn line_row(
        &self,
        inline: bool,
        (old, old_color, old_blank): (Option<(usize, &PseudoLine)>, Option<Hsla>, bool),
        (new, new_color, new_blank): (Option<(usize, &PseudoLine)>, Option<Hsla>, bool),
        t: &Tokens,
    ) -> AnyElement {
        if inline {
            return h_flex().w_full().child(Self::line_cell(new, new_color, new_blank, t)).into_any_element();
        }
        h_flex()
            .w_full()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .border_r_1()
                    .border_color(t.veil(0x14))
                    .child(Self::line_cell(old, old_color, old_blank, t)),
            )
            .child(Self::line_cell(new, new_color, new_blank, t))
            .into_any_element()
    }

    fn render_columns(&self, comparison: &Comparison, t: &Tokens, this: &Entity<Self>) -> Div {
        let shown = &comparison.shown;
        let heads = match comparison.inline {
            true => h_flex().flex_none().w_full().child(Self::column_head(comparison.new.name.clone(), true, t)),
            false => h_flex()
                .flex_none()
                .w_full()
                .child(div().flex_1().min_w_0().border_r_1().border_color(t.veil(0x14)).child(Self::column_head(
                    comparison.old.name.clone(),
                    false,
                    t,
                )))
                .child(div().flex_1().min_w_0().child(Self::column_head(comparison.new.name.clone(), true, t))),
        };
        let body: AnyElement = if shown.loading {
            fetch::progress("binary-compare-loading", "Reading both builds".into(), None, t).into_any_element()
        } else if let (Some(message), true) = (&shown.failed, shown.rows.is_empty()) {
            div().p(px(16.)).text_size(px(12.)).text_color(t.red).child(message.clone()).into_any_element()
        } else {
            v_flex()
                .id("binary-compare-rows")
                .size_full()
                .pt(px(2.))
                .overflow_y_scroll()
                .track_scroll(&self.scroll)
                .children(self.render_rows(comparison, t, this))
                .into_any_element()
        };
        // The columns' divider runs the full height.
        let divider = (!comparison.inline).then(|| div().absolute().top_0().bottom_0().left(relative(0.5)).w(px(1.)).bg(t.veil(0x14)));
        v_flex()
            .relative()
            .flex_none()
            .w_full()
            .h(px(470.))
            .child(heads)
            .child(div().flex_1().min_h_0().w_full().child(body))
            .children(divider)
    }

    /// How the two were matched (left) and the changed lines as
    /// instructions (right).
    fn render_bottom(comparison: &Comparison, x64: bool, t: &Tokens) -> Div {
        let shown = &comparison.shown;
        let how = match comparison.selected_pair() {
            Some(pair) => model::how_matched(pair, shown.detail.as_ref()),
            None => match comparison.selected {
                Some((Kind::Added, _)) => format!("Nothing in {} has this function's shape. The match is inferred.", comparison.old.name),
                Some((Kind::Removed, _)) => format!("Nothing in {} has this function's shape. The match is inferred.", comparison.new.name),
                _ => String::new(),
            },
        };
        let left = v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .gap(px(8.))
            .px(px(16.))
            .py(px(14.))
            .border_t_1()
            .border_r_1()
            .border_color(t.veil(0x12))
            .child(
                h_flex().gap(px(8.)).child(Icon::new(IconName::Info).flex_none().size(px(13.)).text_color(t.text_faint)).child(
                    div()
                        .text_size(px(12.))
                        .line_height(px(15.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.text)
                        .child("How the two were matched"),
                ),
            )
            .child(div().w_full().text_size(px(11.5)).line_height(px(17.)).text_color(t.text_muted).child(how));
        let (title, file, color) = match shown.instructions_new {
            true => ("The added lines, as instructions", comparison.new.name.clone(), t.green),
            false => ("The removed lines, as instructions", comparison.old.name.clone(), t.red),
        };
        let rows = shown.instructions.iter().map(|instruction| instruction_row(instruction, color, x64, t));
        let right = v_flex()
            .id("binary-compare-instructions")
            .flex_1()
            .min_w_0()
            .h_full()
            .px(px(14.))
            .py(px(10.))
            .border_t_1()
            .border_color(t.veil(0x12))
            .overflow_y_scroll()
            .child(
                h_flex()
                    .flex_none()
                    .w_full()
                    .gap(px(8.))
                    .pb(px(6.))
                    .child(Icon::new(IconName::Cpu).flex_none().size(px(13.)).text_color(t.text_muted))
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(12.))
                            .line_height(px(15.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text)
                            .child(title),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(11.5))
                            .line_height(px(14.))
                            .text_color(t.text_muted)
                            .child(format!("read from {file}")),
                    ),
            )
            .children(rows);
        h_flex().flex_1().min_h(px(BOTTOM)).w_full().items_start().child(left).child(right)
    }
}

/// An instruction of the changed lines: the bar, address, bytes,
/// mnemonic and operands in the listing's colours, written as the
/// Assembly view writes them (`mov esi, 3`); a jump's target by its
/// address, a call's by its name (C1).
fn instruction_row(instruction: &Instruction, color: Hsla, x64: bool, t: &Tokens) -> Div {
    let (mnemonic, _) = instruction.split();
    let branch = instruction.target.is_some() || mnemonic.starts_with('j') || mnemonic.starts_with("call");
    let operands: AnyElement = match &instruction.target {
        Some(target) => {
            let name = target.name.clone().unwrap_or_else(|| match target.is_call() {
                true => format!("sub_{:x}", target.address),
                false => format!("0x{:x}", target.address),
            });
            let ink = if target.is_call() { t.syntax.function } else { t.syntax.immediate };
            div().text_color(ink).child(name).into_any_element()
        }
        None => {
            let shown = format::Shown {
                text: &instruction.text,
                address: instruction.address,
                size: instruction.size,
                x64,
                ..format::Shown::default()
            };
            let (text, highlights) = format::operands(&format::runs(&shown, &|_| None), t);
            StyledText::new(text).with_highlights(highlights).into_any_element()
        }
    };
    h_flex()
        .flex_none()
        .w_full()
        .h(px(ROW))
        .bg(with_alpha(color, 0x0f))
        .font_family(t.mono_font.clone())
        .whitespace_nowrap()
        .child(div().flex_none().w(px(3.)).h(px(ROW)).bg(color))
        .child(
            div()
                .flex_none()
                .w(px(86.))
                .pl(px(8.))
                .text_size(px(11.))
                .text_color(t.syntax.address)
                .child(fetch::address_label(instruction.address)),
        )
        .child(
            div()
                .flex_none()
                .w(px(124.))
                .overflow_hidden()
                .text_size(px(11.))
                .text_color(t.text_faint)
                .child(fetch::spaced_bytes(&instruction.bytes, 6)),
        )
        .child(
            div()
                .flex_none()
                .w(px(48.))
                .text_size(px(12.))
                .text_color(if branch { t.syntax.branch } else { t.syntax.keyword })
                .child(mnemonic.to_owned()),
        )
        .child(div().flex_none().text_size(px(12.)).text_color(t.code_text).child(operands))
}

impl Focusable for CompareDocument {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Document for CompareDocument {
    fn id(&self, _: &App) -> DocumentId {
        DocumentId { binary: self.key, kind: KIND.name, key: self.other.key() }
    }

    fn icon(&self, _: &App) -> IconName {
        IconName::ArrowLeftRight
    }

    fn title(&self, cx: &App) -> SharedString {
        let comparison = self.comparison.read(cx);
        if comparison.old.label.is_empty() {
            return "Compare".into();
        }
        let builds = format!("{} ↔ {}", comparison.old.label, comparison.new.label);
        match comparison.selected_name() {
            Some(name) => format!("{name} · {builds}").into(),
            None => builds.into(),
        }
    }

    fn crumbs(&self, _: &App) -> Vec<Crumb> {
        vec![Crumb::text("Compare")]
    }

    fn breadcrumb(&self, _: &App) -> bool {
        false
    }

    fn stop(&self, _: &App) -> Stop {
        Stop::Page(page(&self.other))
    }

    fn shown(&self, cx: &App) -> Shown {
        let comparison = self.comparison.read(cx);
        let status = match comparison.load {
            Load::Ready => model::status_words(comparison.changed.len(), comparison.added.len(), comparison.removed.len())
                .into_iter()
                .map(SharedString::from)
                .collect(),
            _ => Vec::new(),
        };
        Shown { binary: Some(self.key), kind: KIND.name, title: "Compare".into(), status, ..Shown::default() }
    }

    fn bar_tools(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let t = tokens(cx);
        let inline = self.comparison.read(cx).inline;
        let option = |id: &'static str, icon: IconName, label: &'static str, on: bool, value: bool, cx: &mut Context<Self>| {
            h_flex()
                .id(id)
                .gap(px(5.))
                .pl(px(8.))
                .pr(px(9.))
                .py(px(3.))
                .rounded(px(5.))
                .cursor_pointer()
                .when(on, |this| this.bg(t.veil(0x1c)))
                .when(!on, |this| this.hover(|this| this.bg(t.veil(0x0a))))
                .child(Icon::new(icon).flex_none().size(px(13.)).text_color(if on { t.text } else { t.text_secondary }))
                .child(
                    div()
                        .text_size(px(12.))
                        .line_height(px(15.))
                        .when(on, |this| this.font_weight(FontWeight::MEDIUM).text_color(t.text))
                        .when(!on, |this| this.text_color(t.text_secondary))
                        .child(label),
                )
                .on_click(cx.listener(move |this, _, _, cx| this.comparison.update(cx, |comparison, cx| comparison.set_inline(value, cx))))
        };
        let side = option("binary-compare-side-by-side", IconName::Columns2, "Side by side", !inline, false, cx);
        let lines = option("binary-compare-inline", IconName::ListTree, "Inline", inline, true, cx);
        Some(h_flex().flex_none().gap(px(2.)).p(px(2.)).rounded(px(7.)).bg(t.veil(0x0d)).child(side).child(lines).into_any_element())
    }

    fn wide(&self, _: &App) -> bool {
        true
    }
}

impl Render for CompareDocument {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let this = cx.entity();
        let entity = self.comparison.clone();
        let comparison = entity.read(cx);
        // Both builds have one architecture (the engine compares no other).
        let x64 = comparison.session().read(cx).get(comparison.key).is_none_or(|binary| binary.is_x64());
        let mut root = v_flex()
            .id("binary-compare-document")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(t.panel_bg)
            .font_family(t.ui_font.clone());
        match &comparison.load {
            Load::Opening(preparing) => {
                let detail = fetch::preparing_label(preparing.as_ref());
                root = root.child(fetch::progress("binary-compare-opening", "Matching the functions of both builds".into(), detail, &t));
            }
            Load::Failed(message) => {
                root = root.child(
                    v_flex().size_full().items_center().justify_center().gap(px(6.)).child(
                        div()
                            .max_w(px(480.))
                            .text_size(px(12.5))
                            .line_height(px(18.))
                            .text_color(t.text_secondary)
                            .child(format!("The builds couldn't be compared: {message}")),
                    ),
                );
            }
            Load::Ready if comparison.selected.is_none() => {
                root = root.child(v_flex().size_full().items_center().justify_center().child(
                    div().text_size(px(12.5)).text_color(t.text_muted).child("Every function of both builds matched, with the same code."),
                ));
            }
            Load::Ready => {
                root = root
                    .children(self.render_summary(comparison, &t))
                    .child(self.render_columns(comparison, &t, &this))
                    .child(Self::render_bottom(comparison, x64, &t));
            }
        }
        root
    }
}
