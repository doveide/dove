//! The machine code pane (E3, "your own build's machine code beside the
//! source"): the function's instructions with their source lines' colours
//! (the same colour behind the source line in the editor, and its bar in
//! the gutter), the profiler's hot instructions, and tooltips for
//! instructions and registers; or its LLVM IR, or the compiler's
//! optimisation remarks (from the ⋯ menu). Open in Binary reads the same
//! build in the Binary view.

use std::{rc::Rc, time::Duration};

use dove_disasm::{analysis::InsightKind, binary::DebugInfo, compile::RemarkKind, isa, tools};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _,
    dock::{BasePanel, Panel, PanelControl, PanelEvent, PanelState, TabGroup},
    h_flex,
    menu::{PopupMenu, PopupMenuItem},
    spinner::Spinner,
    tooltip::{ManagedTooltipExt as _, Tooltip},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    DisasmState, PANEL_NAME,
    picker::{self, FunctionPicker, PickerEvent},
    session::{self, Disasm, Lazy, Status, View, band_color, band_emphasis, band_solid, last_name, short_name},
};
use crate::{
    binary::ShowInBinary,
    motion,
    panes::{PaneDeps, Tool, Tools, mix, panel_state},
    theme::{Tokens, tokens},
};

const ROW_HEIGHT: f32 = 20.;
/// Room above the first instruction.
const LIST_TOP: f32 = 6.;
const PAD_X: f32 = 12.;
/// The address column (3px bar, 10px in), the mnemonic's, and the source
/// line's at the right (242887).
const ADDRESS_WIDTH: f32 = 84.;
const MNEMONIC_WIDTH: f32 = 58.;
const LINE_WIDTH: f32 = 52.;
const CODE_SIZE: f32 = 12.5;
const TIP_WIDTH: f32 = 420.;
const TIP_DELAY: Duration = Duration::from_millis(350);
const TIP_GRACE: Duration = Duration::from_millis(220);
const FADE_IN: Duration = Duration::from_millis(120);

/// The instruction tooltip.
struct Tip {
    row: usize,
    insn: usize,
    /// Where the pointer was over the row, in window coordinates.
    position: Point<Pixels>,
    shown: bool,
    over: bool,
}

pub struct AsmPanel {
    session: Entity<Disasm>,
    focus_handle: FocusHandle,
    scroll: UniformListScrollHandle,
    ir_scroll: UniformListScrollHandle,
    tip: Option<Tip>,
    tip_task: Option<Task<()>>,
    picker: Option<(Entity<FunctionPicker>, Subscription)>,
    tools: Tools,
    deps: PaneDeps,
    _subscriptions: Vec<Subscription>,
}

impl AsmPanel {
    pub fn new(deps: PaneDeps, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let session = super::session(cx);
        let pane = cx.entity_id();
        let subscriptions = vec![
            cx.observe(&session, |this, session, cx| {
                // A new listing: scroll to its top, the tooltip gone.
                if this.tip.as_ref().is_some_and(|tip| tip.row >= session.read(cx).rows.len()) {
                    this.tip = None;
                }
                cx.emit(PanelEvent::LayoutChanged);
                cx.notify();
            }),
            // Dropped without leaving a dock (its window or project went):
            // its bands go with it.
            cx.on_release(move |this, cx| this.session.update(cx, |session, cx| session.detach(pane, cx))),
        ];
        let reload = session.downgrade();
        let tools: Tools = Rc::new([Tool {
            icon: IconName::RefreshCw,
            label: "Reload the binary",
            checked: None,
            run: Box::new(move |_, cx| {
                let _ = reload.update(cx, |session, cx| session.reload(cx));
            }),
        }]);
        Self {
            session,
            focus_handle: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            ir_scroll: UniformListScrollHandle::new(),
            tip: None,
            tip_task: None,
            picker: None,
            tools,
            deps,
            _subscriptions: subscriptions,
        }
    }

    pub(crate) fn tools(&self) -> &Tools {
        &self.tools
    }

    /// "schedule · machine code"; "Machine code" before a function shows.
    fn tab_label(&self, cx: &App) -> SharedString {
        match &self.session.read(cx).listing {
            Some(listing) => format!("{} · machine code", last_name(&listing.function.name)).into(),
            None => "Machine code".into(),
        }
    }

    fn open_picker(&mut self, anchor: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(binary) = self.session.read(cx).binary.clone() else {
            return;
        };
        let picker = cx.new(|cx| FunctionPicker::new(binary, anchor, window, cx));
        let subscription = cx.subscribe(&picker, |this, _, event: &PickerEvent, cx| {
            if let PickerEvent::Chosen(index) = event {
                let index = *index;
                this.session.update(cx, |session, cx| session.show_function(index, cx));
            }
            this.picker = None;
            cx.notify();
        });
        self.picker = Some((picker, subscription));
        cx.notify();
    }

    fn choose_binary(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths =
            cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: Some("Disassemble".into()) });
        let session = self.session.clone();
        cx.spawn_in(window, async move |_, cx| {
            let Ok(Ok(Some(paths))) = paths.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            session.update(cx, |session, cx| {
                // Its entry point's function, or its first: a start.
                session.show(session::Request { binary: Some(path), source: None, function: Some("main".into()) }, cx)
            });
        })
        .detach();
    }

    /// The pointer moved over row `row` at `position`.
    fn pointer_at(&mut self, row: usize, position: Point<Pixels>, cx: &mut Context<Self>) {
        self.session.update(cx, |session, cx| session.hover(Some(row), cx));
        let insn = self.session.read(cx).insn_of(row);
        match (&mut self.tip, insn) {
            (Some(tip), Some(_)) if tip.row == row => {
                if !tip.shown {
                    tip.position = position;
                }
                tip.over = false;
            }
            (_, Some(insn)) => {
                let was_shown = self.tip.as_ref().is_some_and(|tip| tip.shown);
                self.tip = Some(Tip { row, insn, position, shown: false, over: false });
                // Within the grace of the last one, the next shows at once.
                let delay = if was_shown { Duration::ZERO } else { motion::duration(TIP_DELAY, cx) };
                self.tip_task = Some(cx.spawn(async move |this, cx| {
                    if !delay.is_zero() {
                        cx.background_executor().timer(delay).await;
                    }
                    let _ = this.update(cx, |this, cx| {
                        if let Some(tip) = &mut this.tip
                            && tip.row == row
                        {
                            tip.shown = true;
                            let insn = tip.insn;
                            this.session.update(cx, |session, cx| {
                                session.timing(insn, cx);
                            });
                            cx.notify();
                        }
                    });
                }));
            }
            (_, None) => self.hide_tip_later(cx),
        }
    }

    /// The pointer left a row or the tooltip: hide it unless it comes back.
    fn hide_tip_later(&mut self, cx: &mut Context<Self>) {
        let Some(row) = self.tip.as_ref().map(|tip| tip.row) else {
            return;
        };
        if let Some(tip) = &mut self.tip {
            tip.over = false;
        }
        self.tip_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TIP_GRACE).await;
            let _ = this.update(cx, |this, cx| {
                if this.tip.as_ref().is_some_and(|tip| tip.row == row && !tip.over) {
                    this.tip = None;
                    this.session.update(cx, |session, cx| session.hover(None, cx));
                    cx.notify();
                }
            });
        }));
    }

    fn ask_agent(&mut self, ask: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(prompt) = self.session.read(cx).agent_prompt(ask, cx) else {
            return;
        };
        self.tip = None;
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.ask_agent(prompt, window, cx));
        });
    }

    fn copy_assembly(&self, cx: &mut Context<Self>) {
        let session = self.session.read(cx);
        let mut text = String::new();
        for row in &session.rows {
            text.push_str(&row.address);
            text.push_str("  ");
            text.push_str(&format!("{:<8}", row.mnemonic));
            text.push_str(&row.operand_text());
            text.push('\n');
        }
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    /// Open in Binary: the build in the Binary view, at the function.
    fn open_in_binary(&self, window: &mut Window, cx: &mut Context<Self>) {
        let session = self.session.read(cx);
        let (Some(binary), Some(listing)) = (session.binary.as_ref(), session.listing.as_ref()) else {
            return;
        };
        let show =
            ShowInBinary { binary: binary.path.to_string_lossy().into_owned(), function: None, address: Some(listing.function.addr) };
        window.dispatch_action(Box::new(show), cx);
    }

    /// One instruction (242887): its band's bar, address, mnemonic,
    /// operands and source line.
    fn render_row(&self, ix: usize, session: &Disasm, t: &Tokens, cx: &Context<Self>) -> AnyElement {
        let row = &session.rows[ix];
        let insn = row.insn;
        let selected = session.selected == Some(ix);
        let focus_line = session
            .hovered
            .or(session.selected)
            .and_then(|focus| session.rows.get(focus))
            .and_then(|focus| focus.line)
            .or_else(|| Some((session.main_file?, session.editor_line?)));
        let fill =
            row.band.map(|band| if row.line.is_some() && row.line == focus_line { band_emphasis(band, t) } else { band_color(band, t) });
        let heat = session.hot.get(insn).copied().filter(|share| *share > 0.);
        let max_heat = session.hot.iter().copied().fold(0f32, f32::max);
        let heat_color = heat.map(|share| {
            let level = if max_heat > 0. { share / max_heat } else { 0. };
            (share, mix(t.warning, t.danger, level).opacity(0.35 + 0.65 * level))
        });
        // The profiler's heat takes the bar's place on a hot instruction.
        let bar = heat_color.map(|(_, color)| color).or_else(|| row.band.map(|band| band_solid(band, t)));
        h_flex()
            .id(("disasm-row", ix))
            .relative()
            .w_full()
            .h(px(ROW_HEIGHT))
            .flex_none()
            .items_center()
            .font_family(t.mono_font.clone())
            .whitespace_nowrap()
            .when_some(fill, |this, fill| this.bg(fill))
            .when(selected, |this| this.border_1().border_color(t.accent))
            .child(div().flex_none().w(px(3.)).h(px(ROW_HEIGHT)).when_some(bar, |this, bar| this.bg(bar)))
            .child(
                div()
                    .flex_none()
                    .w(px(ADDRESS_WIDTH))
                    .pl(px(10.))
                    .text_size(px(11.))
                    .line_height(px(15.))
                    .text_color(t.syntax.address)
                    .child(row.address.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(MNEMONIC_WIDTH))
                    .text_size(px(CODE_SIZE))
                    .line_height(px(17.))
                    .text_color(if row.branch { t.syntax.branch } else { t.syntax.keyword })
                    .child(row.mnemonic.clone()),
            )
            .child(self.render_operands(ix, session, t, cx))
            .child(div().flex_1().min_w(px(8.)))
            .when_some(heat_color, |this, (share, color)| {
                this.child(
                    div().flex_none().mr(px(8.)).text_size(px(11.)).text_color(color.opacity(1.)).child(format!("{:.1}%", share * 100.)),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_none()
                    .justify_end()
                    .min_w(px(LINE_WIDTH))
                    .pl(px(4.))
                    .pr(px(12.))
                    .font_family(t.ui_font.clone())
                    .text_size(px(11.))
                    .line_height(px(13.))
                    .text_color(t.line_number)
                    .children(row.line_label.clone()),
            )
            .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                this.pointer_at(ix, event.position, cx);
            }))
            .on_hover(cx.listener(move |this, hovering: &bool, _, cx| {
                if !*hovering && this.tip.as_ref().is_some_and(|tip| tip.row == ix) {
                    this.hide_tip_later(cx);
                }
            }))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                if event.click_count() >= 2 {
                    this.session.update(cx, |session, cx| session.reveal_source(ix, window, cx));
                } else {
                    let next = (this.session.read(cx).selected != Some(ix)).then_some(ix);
                    this.session.update(cx, |session, cx| session.select(next, cx));
                }
            }))
            .into_any_element()
    }

    /// The operands in the design's colours (registers, numbers, the rest),
    /// each register its own hoverable token; then the target, a function
    /// in the function colour.
    fn render_operands(&self, row: usize, session: &Disasm, t: &Tokens, cx: &Context<Self>) -> Div {
        let shown = &session.rows[row];
        let insn = shown.insn;
        let text = shown.operands.to_string();
        let arch = session.listing.as_ref().map_or(dove_disasm::Arch::Other, |listing| listing.arch);
        let windows = session.binary.as_ref().is_some_and(|binary| binary.windows);
        let spans = operand_spans(&text, &isa::register_spans(arch, &text));
        let mut parts: Vec<AnyElement> = Vec::with_capacity(spans.len() + 2);
        for (index, (range, kind)) in spans.into_iter().enumerate() {
            let piece = text[range].to_owned();
            match kind {
                Piece::Plain => parts.push(div().text_color(t.syntax.punctuation).child(piece).into_any_element()),
                Piece::Number => parts.push(div().text_color(t.syntax.immediate).child(piece).into_any_element()),
                Piece::Register(family) => {
                    let hovered = session.hovered_register.as_deref() == Some(family.as_str());
                    let description = isa::describe_register(arch, &piece, windows)
                        .map(|description| SharedString::from(format!("{piece} · {description}")))
                        .unwrap_or_else(|| piece.clone().into());
                    parts.push(
                        div()
                            .id(("disasm-reg", insn * 16 + index))
                            .rounded(px(3.))
                            .text_color(t.syntax.register)
                            .when(hovered, |this| this.bg(t.accent_tint))
                            // An element takes one hover handler: the tooltip lives
                            // on the inner span, the register highlight on this one.
                            .child(
                                div()
                                    .id(("disasm-reg-tip", insn * 16 + index))
                                    .child(piece)
                                    .managed_tooltip(move |window, cx| Tooltip::new(description.clone()).build(window, cx)),
                            )
                            .on_hover(cx.listener(move |this, hovering: &bool, _, cx| {
                                let family = hovering.then(|| family.clone());
                                this.session.update(cx, |session, cx| session.hover_register(family, cx));
                            }))
                            .into_any_element(),
                    );
                }
            }
        }
        if let Some((target, named)) = &shown.target {
            if !text.is_empty() {
                parts.push(div().text_color(t.syntax.punctuation).child(", ").into_any_element());
            }
            let color = if *named { t.syntax.function } else { t.syntax.immediate };
            parts.push(div().text_color(color).child(target.clone()).into_any_element());
        }
        h_flex().flex_none().text_size(px(CODE_SIZE)).line_height(px(17.)).children(parts)
    }

    /// The instruction tooltip: what it does, its timing on the modelled
    /// CPU, what it means in this loop, and a rewrite to try.
    fn render_tip(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let (tip_insn, tip_position) = self.tip.as_ref().filter(|tip| tip.shown).map(|tip| (tip.insn, tip.position))?;
        let info = session_timing(&self.session, tip_insn, cx);
        let cx: &Context<Self> = cx;
        let t = tokens(cx);
        let session = self.session.read(cx);
        let listing = session.listing.as_ref()?;
        let insn = listing.insns.get(tip_insn)?;
        let description = isa::describe(listing.arch, &insn.mnemonic).unwrap_or_else(|| format!("{} instruction", listing.arch.label()));
        let cpu = session.cpu_label();
        let insight = session.insight(tip_insn, cx);
        let action = insight.as_ref().and_then(|(_, kind)| match kind {
            InsightKind::BranchKeepsScalar => Some("Rewrite branchless and compare"),
            InsightKind::Chain => Some("Break the chain and compare"),
            InsightKind::Scalar => Some("Vectorize and compare"),
            InsightKind::Vector => None,
        });
        let comment = insn.comment.clone();
        let mut metrics: Vec<AnyElement> = Vec::new();
        let metric = |text: String, color: Hsla| div().text_color(color).child(text).into_any_element();
        if let Some(info) = &info {
            metrics.push(metric(format!("latency {}", info.latency), t.text_secondary));
            metrics.push(metric(format!("throughput {}", trim_float(info.rthroughput)), t.text_secondary));
            if !info.ports.is_empty() {
                metrics.push(metric(format!("ports {}", info.ports), t.text_secondary));
            }
            if let Some(cpu) = &cpu {
                metrics.push(metric(cpu.clone(), t.text_muted));
            }
        } else if tools::find(tools::Tool::Mca).is_none() {
            metrics.push(metric("Timing needs llvm-mca".into(), t.text_muted));
        } else {
            metrics.push(metric("Timing…".into(), t.text_muted));
        }
        let hot = session.hot.get(tip_insn).copied().filter(|share| *share > 0.);
        let position = tip_position + point(px(-40.), px(ROW_HEIGHT - 4.));
        let fade = motion::duration(FADE_IN, cx);
        let popover = v_flex()
            .id("disasm-tip")
            .w(px(TIP_WIDTH))
            .py(px(10.))
            .px(px(14.))
            .gap(px(6.))
            .rounded(px(14.))
            .bg(t.popover_bg)
            .border_1()
            .border_color(t.glass_border)
            .shadow(t.popover_shadows())
            .font_family(t.ui_font.clone())
            .on_hover(cx.listener(|this, hovering: &bool, _, cx| {
                if *hovering {
                    if let Some(tip) = &mut this.tip {
                        tip.over = true;
                    }
                    this.tip_task = None;
                } else {
                    this.hide_tip_later(cx);
                }
            }))
            .child(
                h_flex()
                    .gap(px(8.))
                    .child(
                        div()
                            .font_family(t.mono_font.clone())
                            .text_size(px(13.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(t.syntax.keyword)
                            .child(insn.mnemonic.clone()),
                    )
                    .child(div().text_size(px(12.5)).text_color(t.text).child(description)),
            )
            .child(h_flex().gap(px(14.)).text_size(px(12.)).children(metrics))
            .when_some(comment, |this, comment| {
                this.child(
                    div()
                        .font_family(t.mono_font.clone())
                        .text_size(px(11.5))
                        .text_color(t.text_muted)
                        .truncate()
                        .child(comment),
                )
            })
            .when_some(hot, |this, share| {
                this.child(
                    div()
                        .text_size(px(12.))
                        .text_color(t.warning)
                        .child(format!("{:.1}% of the profile's samples ran here", share * 100.)),
                )
            })
            .when_some(insight.map(|(text, _)| text), |this, text| {
                this.child(div().w_full().text_size(px(12.5)).text_color(t.text_secondary).child(text))
            })
            .when_some(action, |this, label| {
                this.child(
                    h_flex()
                        .id("disasm-tip-action")
                        .gap(px(6.))
                        .py(px(4.))
                        .px(px(10.))
                        .rounded(px(7.))
                        .bg(t.accent.opacity(0.17))
                        .cursor_pointer()
                        .hover(|style| style.bg(t.accent.opacity(0.26)))
                        .child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(t.accent))
                        .child(
                            div()
                                .text_size(px(12.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.accent)
                                .child(label),
                        )
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            let ask = match label {
                                "Rewrite branchless and compare" => {
                                    "Rewrite this loop without the branch in its body (a branchless select or a masked add) so the compiler can vectorize it. Keep the behaviour identical. Then tell me to use Compare in the loop analysis pane."
                                }
                                "Break the chain and compare" => {
                                    "This loop is bound by a loop-carried dependency chain. Rewrite it with independent accumulators (or another way to break the chain) and keep the result identical where the type allows."
                                }
                                _ => "Rewrite this loop so the compiler vectorizes it, keeping the behaviour identical.",
                            };
                            this.ask_agent(ask, window, cx);
                        })),
                )
            })
            .with_animation("disasm-tip-in", Animation::new(fade), |tip, t| tip.opacity(t));
        Some(deferred(anchored().position(position).snap_to_window_with_margin(px(8.)).child(popover)).with_priority(1))
    }

    /// The function's header (242876), its instructions and the footnote.
    fn render_asm(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let session = self.session.read(cx);
        let count = session.rows.len();
        let header = self.render_header(session, &t, cx);
        let list = uniform_list(
            "disasm-rows",
            count,
            cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                let cx: &Context<Self> = cx;
                let session = this.session.read(cx);
                let t = tokens(cx);
                range.map(|ix| this.render_row(ix, session, &t, cx)).collect::<Vec<_>>()
            }),
        )
        .w_full()
        // As tall as its rows, and shorter (scrolling) when the pane is: the
        // footnote follows the last instruction.
        .h(px(ROW_HEIGHT * count as f32 + LIST_TOP))
        .flex_shrink(1.)
        .min_h_0()
        .pt(px(LIST_TOP))
        .track_scroll(&self.scroll);
        v_flex()
            .size_full()
            .child(header)
            .child(list)
            .child(
                h_flex()
                    .w_full()
                    .flex_none()
                    .gap(px(6.))
                    .pt(px(12.))
                    .px(px(14.))
                    .child(Icon::new(IconName::Info).size(px(12.)).flex_none().text_color(t.text_faint))
                    .child(
                        div().flex_1().min_w_0().text_size(px(11.)).line_height(px(16.)).text_color(t.text_faint).child(session.footnote()),
                    ),
            )
            .into_any_element()
    }

    /// The demangled name; the build's profile, the binary and where its
    /// names and lines come from; Open in Binary (242876).
    fn render_header(&self, session: &Disasm, t: &Tokens, cx: &Context<Self>) -> AnyElement {
        let (Some(binary), Some(listing)) = (session.binary.as_ref(), session.listing.as_ref()) else {
            return div().into_any_element();
        };
        let profile = session.profile();
        h_flex()
            .w_full()
            .h(px(52.))
            .flex_none()
            .gap(px(8.))
            .pl(px(14.))
            .pr(px(12.))
            .border_b_1()
            .border_color(t.veil(0x0f))
            .child(
                v_flex()
                    .min_w_0()
                    .gap(px(3.))
                    .child(
                        div()
                            .font_family(t.mono_font.clone())
                            .text_size(px(12.5))
                            .line_height(px(17.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text)
                            .truncate()
                            .child(short_name(&listing.function.name)),
                    )
                    .child(
                        h_flex()
                            .gap(px(6.))
                            .min_w_0()
                            .when_some(profile, |this, profile| {
                                this.child(
                                    div()
                                        .flex_none()
                                        .px(px(5.))
                                        .rounded(px(4.))
                                        .bg(t.veil(0x12))
                                        .text_size(px(10.5))
                                        .line_height(px(13.))
                                        .text_color(t.text_muted)
                                        .child(profile),
                                )
                            })
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(11.))
                                    .line_height(px(13.))
                                    .text_color(t.text_muted)
                                    .child(provenance(binary)),
                            ),
                    ),
            )
            .child(div().flex_1())
            .child(
                div()
                    .id("disasm-open-in-binary")
                    .flex_none()
                    .text_size(px(12.))
                    .line_height(px(15.))
                    .text_color(t.link)
                    .cursor_pointer()
                    .hover(|style| style.underline())
                    .child("Open in Binary")
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.open_in_binary(window, cx))),
            )
            .into_any_element()
    }

    fn render_ir(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let session = self.session.read(cx);
        match &session.ir {
            Lazy::Idle | Lazy::Loading => {
                loading(if session.is_rust() { "Compiling with cargo for the IR…" } else { "Compiling for the IR…" }, &t)
            }
            Lazy::Failed(message) => message_view(IconName::CircleAlert, message.clone(), &t),
            Lazy::Ready(rows) => {
                let count = rows.len();
                uniform_list(
                    "disasm-ir",
                    count,
                    cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                        let t = tokens(cx);
                        let session = this.session.read(cx);
                        let Some(rows) = session.ir.ready() else {
                            return Vec::new();
                        };
                        range
                            .map(|ix| {
                                let row = &rows[ix];
                                h_flex()
                                    .id(("disasm-ir-row", ix))
                                    .w_full()
                                    .h(px(ROW_HEIGHT))
                                    .px(px(PAD_X))
                                    .font_family(t.mono_font.clone())
                                    .text_size(px(CODE_SIZE))
                                    .when_some(row.band, |this, band| this.bg(band_color(band, &t)))
                                    .child(h_flex().flex_none().whitespace_nowrap().children(ir_tokens(&row.text, &t)))
                                    .child(div().flex_1().min_w(px(8.)))
                                    .when_some(row.line, |this, line| {
                                        this.child(div().flex_none().text_size(px(11.)).text_color(t.line_number).child(format!(":{line}")))
                                    })
                                    .into_any_element()
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .size_full()
                .py(px(10.))
                .track_scroll(&self.ir_scroll)
                .into_any_element()
            }
        }
    }

    fn render_remarks(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let session = self.session.read(cx);
        match &session.remarks {
            Lazy::Idle | Lazy::Loading => {
                loading(if session.is_rust() { "Compiling with cargo for the remarks…" } else { "Compiling for the remarks…" }, &t)
            }
            Lazy::Failed(message) => message_view(IconName::CircleAlert, message.clone(), &t),
            Lazy::Ready(_) => {
                let remarks = session.function_remarks();
                if remarks.is_empty() {
                    let name = session.listing.as_ref().map(|listing| listing.function.name.clone()).unwrap_or_default();
                    return message_view(
                        IconName::Info,
                        format!("The compiler made no remarks about {name} (an unoptimised build makes none)").into(),
                        &t,
                    );
                }
                let rows: Vec<AnyElement> = remarks
                    .into_iter()
                    .enumerate()
                    .map(|(ix, remark)| {
                        let (icon, color) = match remark.kind {
                            RemarkKind::Passed => (IconName::CircleCheck, t.status_done),
                            RemarkKind::Missed => (IconName::TriangleAlert, t.warning),
                            RemarkKind::Analysis => (IconName::Info, t.link),
                        };
                        let line = remark.line;
                        let workspace = session.workspace();
                        let path = session.listing.as_ref().and_then(|listing| listing.main_file().map(|(_, path)| path.to_path_buf()));
                        h_flex()
                            .id(("disasm-remark", ix))
                            .w_full()
                            .min_h(px(ROW_HEIGHT))
                            .px(px(PAD_X))
                            .py(px(3.))
                            .gap(px(8.))
                            .items_start()
                            .cursor_pointer()
                            .hover(|style| style.bg(t.hover_bg))
                            .child(div().pt(px(2.)).child(Icon::new(icon).size(px(13.)).text_color(color)))
                            .child(
                                div()
                                    .flex_none()
                                    .w(px(36.))
                                    .font_family(t.mono_font.clone())
                                    .text_size(px(11.))
                                    .pt(px(1.))
                                    .text_color(t.line_number)
                                    .child(format!(":{line}")),
                            )
                            .when(!remark.pass.is_empty(), |this| {
                                this.child(
                                    div()
                                        .flex_none()
                                        .px(px(6.))
                                        .rounded(px(5.))
                                        .bg(t.pill_bg)
                                        .text_size(px(11.))
                                        .text_color(t.text_muted)
                                        .child(remark.pass.clone()),
                                )
                            })
                            .child(div().flex_1().min_w_0().text_size(px(12.5)).text_color(t.text_secondary).child(remark.message.clone()))
                            .on_click(move |_, window, cx| {
                                if let Some(path) = path.clone() {
                                    let workspace = workspace.clone();
                                    window.defer(cx, move |window, cx| {
                                        let _ = workspace.update(cx, |workspace, cx| workspace.open_file_at(path, line, 0, window, cx));
                                    });
                                }
                            })
                            .into_any_element()
                    })
                    .collect();
                v_flex().id("disasm-remarks").size_full().py(px(10.)).overflow_y_scroll().children(rows).into_any_element()
            }
        }
    }

    /// The empty, loading, error and missing-tool states.
    fn render_status(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let t = tokens(cx);
        let session = self.session.read(cx);
        Some(match &session.status {
            Status::Ready => return None,
            Status::Empty => {
                message_view(IconName::Cpu, "Put the cursor in a function and choose Show machine code (or ⋯ → Choose binary)".into(), &t)
            }
            Status::Loading(message) => loading(message.clone(), &t),
            Status::Error(message) => {
                let session = self.session.clone();
                v_flex()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .gap(px(10.))
                    .px(px(24.))
                    .child(Icon::new(IconName::CircleAlert).size(px(22.)).text_color(t.text_muted))
                    .child(div().text_size(px(12.5)).text_color(t.text_secondary).text_center().child(message.clone()))
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .child(
                                chip_button("disasm-retry", IconName::RefreshCw, "Try again", &t)
                                    .on_click(move |_, _, cx| session.update(cx, |session, cx| session.reload(cx))),
                            )
                            .child(
                                chip_button("disasm-choose", IconName::FolderOpen, "Choose binary…", &t)
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.choose_binary(window, cx))),
                            ),
                    )
                    .into_any_element()
            }
            Status::MissingTools => install_view(&self.session, "llvm-objdump", cx),
        })
    }
}

/// The timing the session has (or starts fetching) for `insn`.
fn session_timing(session: &Entity<Disasm>, insn: usize, cx: &mut App) -> Option<dove_disasm::mca::InsnInfo> {
    session.update(cx, |session, cx| session.timing(insn, cx))
}

/// 0.5 as "0.5", 1.0 as "1".
fn trim_float(value: f32) -> String {
    let text = format!("{value:.2}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// LLVM IR tokens coloured like the design's code: keywords, values,
/// globals, types, numbers and comments.
fn ir_tokens(text: &str, t: &Tokens) -> Vec<AnyElement> {
    const KEYWORDS: [&str; 34] = [
        "define",
        "declare",
        "ret",
        "br",
        "label",
        "call",
        "load",
        "store",
        "alloca",
        "getelementptr",
        "icmp",
        "fcmp",
        "phi",
        "select",
        "add",
        "sub",
        "mul",
        "fadd",
        "fsub",
        "fmul",
        "fdiv",
        "and",
        "or",
        "xor",
        "shl",
        "lshr",
        "ashr",
        "zext",
        "sext",
        "trunc",
        "switch",
        "inbounds",
        "nuw",
        "nsw",
    ];
    if let Some(comment) = text.find(';') {
        let mut parts = ir_tokens(&text[..comment], t);
        parts.push(div().text_color(t.syntax.comment).child(text[comment..].to_owned()).into_any_element());
        return parts;
    }
    let mut parts = Vec::new();
    let mut word = String::new();
    let flush = |word: &mut String, parts: &mut Vec<AnyElement>| {
        if word.is_empty() {
            return;
        }
        let color = if KEYWORDS.contains(&word.as_str()) {
            t.syntax.keyword
        } else if word.starts_with('@') {
            t.syntax.function
        } else if word.starts_with('%') {
            t.text
        } else if word.starts_with('i') && word[1..].bytes().all(|b| b.is_ascii_digit()) && word.len() > 1
            || matches!(word.as_str(), "float" | "double" | "ptr" | "void" | "half")
            || word.starts_with('<')
        {
            t.syntax.type_
        } else if word.bytes().next().is_some_and(|b| b.is_ascii_digit() || b == b'-') {
            t.syntax.number
        } else {
            t.text_secondary
        };
        parts.push(div().text_color(color).child(std::mem::take(word)).into_any_element());
    };
    for ch in text.chars() {
        if ch.is_whitespace() || matches!(ch, ',' | '(' | ')' | '[' | ']' | '{' | '}' | '=' | '*') {
            flush(&mut word, &mut parts);
            parts.push(div().text_color(t.text).child(ch.to_string()).into_any_element());
        } else {
            word.push(ch);
        }
    }
    flush(&mut word, &mut parts);
    parts
}

/// "dove.exe · names and lines from dove.pdb": the binary, and where its
/// names and source lines come from.
fn provenance(binary: &dove_disasm::Binary) -> String {
    let file_name = |path: &std::path::Path| path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let name = file_name(&binary.path);
    match &binary.debug {
        DebugInfo::Pdb(pdb) => format!("{name} · names and lines from {}", file_name(pdb)),
        DebugInfo::Dwarf(path) if session::same_path(path, &binary.path) => format!("{name} · names and lines from its DWARF"),
        DebugInfo::Dwarf(path) => {
            // A .dSYM bundle's DWARF is deep inside it: name the bundle.
            let bundle = path.ancestors().find(|dir| dir.extension().is_some_and(|extension| extension == "dSYM")).unwrap_or(path);
            format!("{name} · names and lines from {}", file_name(bundle))
        }
        DebugInfo::None => format!("{name} · names from its symbols, no lines"),
    }
}

/// What a part of the operands is, for its colour.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Piece {
    /// A register, with its family ("rax" is in "rax").
    Register(String),
    Number,
    /// Brackets, signs, commas, sizes.
    Plain,
}

/// The operands cut into registers (from `registers`), numbers and the
/// rest, covering the whole text in order.
fn operand_spans(text: &str, registers: &[(std::ops::Range<usize>, String)]) -> Vec<(std::ops::Range<usize>, Piece)> {
    let mut spans: Vec<(std::ops::Range<usize>, Piece)> = Vec::new();
    let push_plain = |spans: &mut Vec<(std::ops::Range<usize>, Piece)>, range: std::ops::Range<usize>| {
        // Numbers inside the plain text: "0x48", "8", "-0x10" (the sign
        // stays plain).
        let bytes = text.as_bytes();
        let mut at = range.start;
        let mut plain_from = range.start;
        while at < range.end {
            let starts_word = at == 0 || !(bytes[at - 1].is_ascii_alphanumeric() || bytes[at - 1] == b'_');
            if starts_word && bytes[at].is_ascii_digit() {
                let mut end = at + 1;
                if bytes[at] == b'0' && end < range.end && bytes[end] == b'x' {
                    end += 1;
                }
                while end < range.end && bytes[end].is_ascii_hexdigit() {
                    end += 1;
                }
                let whole_word = end >= range.end || !(bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_');
                if whole_word {
                    if plain_from < at {
                        spans.push((plain_from..at, Piece::Plain));
                    }
                    spans.push((at..end, Piece::Number));
                    plain_from = end;
                }
                at = end;
                continue;
            }
            at += 1;
        }
        if plain_from < range.end {
            spans.push((plain_from..range.end, Piece::Plain));
        }
    };
    let mut at = 0;
    for (range, family) in registers {
        if range.start > at {
            push_plain(&mut spans, at..range.start);
        }
        spans.push((range.clone(), Piece::Register(family.clone())));
        at = range.end;
    }
    if at < text.len() {
        push_plain(&mut spans, at..text.len());
    }
    spans
}

fn loading(message: impl Into<SharedString>, t: &Tokens) -> AnyElement {
    h_flex()
        .size_full()
        .justify_center()
        .gap(px(8.))
        .text_size(px(12.5))
        .text_color(t.text_muted)
        .child(Spinner::new().xsmall().color(t.text_muted))
        .child(message.into())
        .into_any_element()
}

fn message_view(icon: IconName, message: SharedString, t: &Tokens) -> AnyElement {
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .gap(px(10.))
        .px(px(24.))
        .child(Icon::new(icon).size(px(22.)).text_color(t.text_muted))
        .child(div().text_size(px(12.5)).text_color(t.text_secondary).text_center().child(message))
        .into_any_element()
}

/// A small bordered button (the design's "Compare with -O3" style).
pub(crate) fn chip_button(id: &'static str, icon: IconName, label: impl Into<SharedString>, t: &Tokens) -> Stateful<Div> {
    h_flex()
        .id(id)
        .flex_none()
        .gap(px(6.))
        .py(px(4.))
        .px(px(10.))
        .rounded(px(8.))
        .border_1()
        .border_color(t.border_strong)
        .cursor_pointer()
        .hover(|style| style.bg(t.hover_bg))
        .child(Icon::new(icon).size(px(12.)).text_color(t.text_secondary))
        .child(div().text_size(px(12.)).text_color(t.text).child(label.into()))
}

/// The row offering to install LLVM, or showing the install's progress.
pub(crate) fn install_view(session: &Entity<Disasm>, missing: &str, cx: &App) -> AnyElement {
    let t = tokens(cx);
    let state = session.read(cx);
    let plan = tools::install_plan(&state.missing_tools());
    let body = match (&state.install, plan) {
        (Some(install), _) if install.error.is_none() => {
            let elapsed = install.started.elapsed().as_secs();
            let session = session.clone();
            h_flex()
                .gap(px(10.))
                .px(px(12.))
                .py(px(8.))
                .rounded(px(10.))
                .bg(t.well_bg)
                .border_1()
                .border_color(t.border)
                .child(Spinner::new().xsmall().color(t.accent))
                .child(
                    v_flex()
                        .gap(px(2.))
                        .child(div().text_size(px(12.5)).text_color(t.text).child(format!("Installing {}… {elapsed}s", install.plan.what)))
                        .child(
                            div()
                                .font_family(t.mono_font.clone())
                                .text_size(px(11.))
                                .text_color(t.text_muted)
                                .child(install.plan.display.clone()),
                        ),
                )
                .child(
                    chip_button("disasm-install-cancel", IconName::X, "Cancel", &t)
                        .on_click(move |_, _, cx| session.update(cx, |session, cx| session.cancel_install(cx))),
                )
                .into_any_element()
        }
        (install, Some(plan)) => {
            let session = session.clone();
            let error = install.as_ref().and_then(|install| install.error.clone());
            v_flex()
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(t.text_secondary)
                        .child(format!("{missing} is not installed. dove can install {} with:", plan.what)),
                )
                .child(div().font_family(t.mono_font.clone()).text_size(px(11.5)).text_color(t.text_muted).child(plan.display.clone()))
                .when_some(error, |this, error| this.child(div().text_size(px(12.)).text_color(t.danger).child(error)))
                .child(
                    chip_button("disasm-install", IconName::Download, format!("Install {}", plan.what), &t)
                        .on_click(move |_, _, cx| session.update(cx, |session, cx| session.install_tools(cx))),
                )
                .into_any_element()
        }
        (_, None) => div()
            .text_size(px(12.5))
            .text_color(t.text_secondary)
            .child(format!("{missing} is not installed. {}.", tools::manual_install_hint()))
            .into_any_element(),
    };
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .gap(px(12.))
        .child(Icon::new(IconName::Binary).size(px(22.)).text_color(t.text_muted))
        .child(body)
        .into_any_element()
}

impl EventEmitter<PanelEvent> for AsmPanel {}

impl Focusable for AsmPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for AsmPanel {
    fn panel_name(&self) -> &'static str {
        PANEL_NAME
    }

    /// In a dock: the source file shows the bands.
    fn on_added_to(&mut self, _: WeakEntity<TabGroup>, _: &mut Window, cx: &mut Context<Self>) {
        let pane = cx.entity_id();
        self.session.update(cx, |session, _| session.attach(pane));
        super::relink_later(cx);
    }

    /// Closed: the bands fade out of the source file.
    fn on_removed(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let pane = cx.entity_id();
        self.session.update(cx, |session, cx| session.detach(pane, cx));
    }

    fn dump(&self, cx: &App) -> PanelState {
        let session = self.session.read(cx);
        panel_state(
            PANEL_NAME,
            &DisasmState {
                binary: session.binary.as_ref().map(|binary| binary.path.clone()),
                function: session.listing.as_ref().map(|listing| listing.function.name.clone()),
            },
        )
    }
}

impl Panel for AsmPanel {
    fn tab_name(&self, cx: &App) -> Option<SharedString> {
        Some(self.tab_label(cx))
    }

    /// The chip, then "schedule · machine code" (242872).
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        h_flex()
            .gap(px(7.))
            .child(Icon::new(IconName::Cpu).size(px(14.)).flex_none().text_color(t.text_secondary))
            .child(div().min_w_0().truncate().child(self.tab_label(cx)))
    }

    /// Machine code, LLVM IR or remarks; go to function, choose binary,
    /// reload, copy.
    fn dropdown_menu(&mut self, menu: PopupMenu, window: &mut Window, cx: &mut Context<Self>) -> PopupMenu {
        let session_state = self.session.read(cx);
        let has_binary = session_state.binary.is_some();
        let has_listing = session_state.listing.is_some();
        let view = session_state.view;
        let ir_reason: Option<&'static str> = match &session_state.source {
            Some(source) => source.no_ir_reason(),
            None => Some("No compile command found for the source"),
        };
        let remarks_off = !matches!(&session_state.source, Some(source) if source.has_remarks());
        let this = cx.weak_entity();
        let anchor = window.mouse_position();
        let picker = this.clone();
        let chooser = this.clone();
        let copier = this.clone();
        let session = self.session.clone();
        let view_item = |label: &'static str, value: View, disabled: bool| {
            let session = self.session.clone();
            PopupMenuItem::new(label)
                .checked(view == value)
                .disabled(!has_listing || disabled)
                .on_click(move |_, _, cx| session.update(cx, |session, cx| session.set_view(value, cx)))
        };
        menu.item(view_item("Machine code", View::Asm, false))
            .item(view_item("LLVM IR", View::Ir, ir_reason.is_some()))
            .item(view_item("Optimisation remarks", View::Remarks, remarks_off))
            .separator()
            .item(PopupMenuItem::new("Go to function…").icon(IconName::SquareFunction).disabled(!has_binary).on_click(
                move |_, window, cx| {
                    let _ = picker.update(cx, |this, cx| this.open_picker(anchor, window, cx));
                },
            ))
            .item(PopupMenuItem::new("Choose binary…").icon(IconName::FolderOpen).on_click(move |_, window, cx| {
                let _ = chooser.update(cx, |this, cx| this.choose_binary(window, cx));
            }))
            .item(
                PopupMenuItem::new("Reload")
                    .icon(IconName::RefreshCw)
                    .disabled(!has_binary)
                    .on_click(move |_, _, cx| session.update(cx, |session, cx| session.reload(cx))),
            )
            .item(PopupMenuItem::new("Loop analysis").icon(IconName::Gauge).disabled(!has_listing).on_click({
                let workspace = self.deps.workspace.clone();
                move |_, window, cx| {
                    let _ = workspace.update(cx, |workspace, cx| super::open_loops(workspace, window, cx));
                }
            }))
            .item(PopupMenuItem::new("Copy machine code").icon(IconName::Copy).disabled(!has_binary).on_click(move |_, _, cx| {
                let _ = copier.update(cx, |this, cx| this.copy_assembly(cx));
            }))
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        Some(PanelControl::Menu)
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Render for AsmPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let status = self.render_status(cx);
        let view = self.session.read(cx).view;
        let body = match status {
            Some(status) => status,
            None => match view {
                View::Asm => self.render_asm(cx),
                View::Ir => self.render_ir(cx),
                View::Remarks => self.render_remarks(cx),
            },
        };
        let tip = self.render_tip(cx);
        v_flex()
            .id("dove-disasm")
            .track_focus(&self.focus_handle)
            .size_full()
            .on_hover(cx.listener(|this, hovering: &bool, _, cx| {
                if !*hovering {
                    this.session.update(cx, |session, cx| {
                        session.hover(None, cx);
                        session.hover_register(None, cx);
                    });
                }
            }))
            .child(body)
            .children(tip)
            .when_some(self.picker.as_ref(), |this, (picker, _)| this.child(picker::overlay(picker, cx)))
    }
}
