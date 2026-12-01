//! The assembly pane: the function's instructions with their source lines'
//! colour bands, jump arrows, the profiler's hot instructions, and tooltips
//! for instructions and registers; or its LLVM IR, or the compiler's
//! optimisation remarks.

use std::{rc::Rc, time::Duration};

use dove_disasm::{analysis::InsightKind, compile::RemarkKind, isa, tools};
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
    session::{self, ArrowRow, Disasm, Lazy, RowKind, Status, View, band_color, band_emphasis},
};
use crate::{
    motion,
    panes::{PaneDeps, SELECT_EASE, Tool, Tools, ease, ease_id, mix, panel_state, problems::tile},
    theme::{Tokens, tokens},
};

/// Jump arrow lanes in the gutter.
pub const MAX_LANES: usize = 4;
const ROW_HEIGHT: f32 = 21.;
const PAD_X: f32 = 12.;
/// The gutter between the padding and the mnemonic, where arrows run.
const GUTTER: f32 = 34.;
const LANE_STEP: f32 = 6.;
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
            id: "disasm-reload",
            icon: IconName::RefreshCw,
            label: "Reload the binary",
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
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Disassemble".into()),
        });
        let session = self.session.clone();
        cx.spawn_in(window, async move |_, cx| {
            let Ok(Ok(Some(paths))) = paths.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            let _ = session.update(cx, |session, cx| {
                // Its entry point's function, or its first: a start.
                session.show(
                    session::Request {
                        binary: Some(path),
                        source: None,
                        function: Some("main".into()),
                    },
                    cx,
                )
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
                self.tip = Some(Tip {
                    row,
                    insn,
                    position,
                    shown: false,
                    over: false,
                });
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
            match row.kind {
                RowKind::Insn { .. } => {
                    text.push_str("    ");
                    text.push_str(&row.mnemonic);
                    text.push_str(&row.operands);
                }
                _ => text.push_str(&row.mnemonic),
            }
            text.push('\n');
        }
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    /// One listing row.
    fn render_row(&self, ix: usize, session: &Disasm, t: &Tokens, cx: &Context<Self>) -> AnyElement {
        let row = &session.rows[ix];
        let selected = session.selected == Some(ix);
        let focus_line = session
            .hovered
            .or(session.selected)
            .and_then(|focus| session.rows.get(focus))
            .and_then(|focus| focus.line)
            .or_else(|| Some((session.main_file?, session.editor_line?)));
        let band = row.band.map(|band| {
            if row.line.is_some() && row.line == focus_line {
                band_emphasis(band, t)
            } else {
                band_color(band, t)
            }
        });
        let arrows = arrows_through(&session.arrows, ix);
        let active = session.hovered.or(session.selected);
        let arrows_canvas = (!arrows.is_empty()).then(|| {
            let accent = t.accent;
            let muted = t.line_number;
            let strong = t.text_secondary;
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _| paint_arrows(&arrows, active, bounds, accent, muted, strong, window),
            )
            .absolute()
            .left(px(PAD_X))
            .top_0()
            .w(px(GUTTER))
            .h(px(ROW_HEIGHT))
        });
        let base = h_flex()
            .id(("disasm-row", ix))
            .relative()
            .w_full()
            .h(px(ROW_HEIGHT))
            .px(px(PAD_X))
            .flex_none()
            .font_family(t.mono_font.clone())
            .text_size(px(CODE_SIZE))
            .when_some(band, |this, band| this.bg(band))
            .when(selected, |this| this.border_1().border_color(t.accent))
            .children(arrows_canvas);
        match &row.kind {
            RowKind::Function => base
                .child(
                    div()
                        .id("disasm-function")
                        .cursor_pointer()
                        .text_color(t.syntax.function)
                        .hover(|style| style.text_color(t.text))
                        .child(row.mnemonic.clone())
                        .managed_tooltip(|window, cx| Tooltip::new("Go to function…").build(window, cx))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, event: &MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                this.open_picker(event.position, window, cx)
                            }),
                        ),
                )
                .into_any_element(),
            RowKind::Label { block, .. } => {
                let tooltip = label_tooltip(session, *block);
                base.child(
                    div()
                        .id(("disasm-label", ix))
                        .text_color(t.syntax.function)
                        .child(row.mnemonic.clone())
                        .when_some(tooltip, |this, text| {
                            this.managed_tooltip(move |window, cx| Tooltip::new(text.clone()).build(window, cx))
                        }),
                )
                .on_mouse_move(cx.listener(move |this, _: &MouseMoveEvent, _, cx| {
                    this.session.update(cx, |session, cx| session.hover(Some(ix), cx));
                }))
                .into_any_element()
            }
            RowKind::Insn { insn } => {
                let insn = *insn;
                let heat = session.hot.get(insn).copied().filter(|share| *share > 0.);
                let max_heat = session.hot.iter().copied().fold(0f32, f32::max);
                base.child(div().w(px(GUTTER)).flex_none())
                    .child(
                        div()
                            .flex_none()
                            .whitespace_nowrap()
                            .text_color(t.syntax.keyword)
                            .child(row.mnemonic.clone()),
                    )
                    .child(self.render_operands(ix, insn, session, t, cx))
                    .child(div().flex_1().min_w(px(8.)))
                    .when_some(heat, |this, share| {
                        let level = if max_heat > 0. { share / max_heat } else { 0. };
                        let color = mix(t.warning, t.danger, level);
                        this.child(
                            div()
                                .absolute()
                                .left_0()
                                .top_0()
                                .w(px(3.))
                                .h(px(ROW_HEIGHT))
                                .bg(color.opacity(0.35 + 0.65 * level)),
                        )
                        .child(
                            div()
                                .flex_none()
                                .mr(px(10.))
                                .text_size(px(11.))
                                .text_color(color)
                                .child(format!("{:.1}%", share * 100.)),
                        )
                    })
                    .when_some(row.line_label.clone(), |this, label| {
                        this.child(div().flex_none().text_size(px(11.)).text_color(t.line_number).child(label))
                    })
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
        }
    }

    /// The operands, each register its own hoverable token.
    fn render_operands(&self, row: usize, insn: usize, session: &Disasm, t: &Tokens, cx: &Context<Self>) -> Div {
        let text = session.rows[row].operands.to_string();
        let Some(listing) = session.listing.as_ref() else {
            return div().child(text);
        };
        let arch = listing.arch;
        let windows = session.binary.as_ref().is_some_and(|binary| binary.windows);
        let spans = isa::register_spans(arch, &text);
        let mut parts: Vec<AnyElement> = Vec::with_capacity(spans.len() * 2 + 1);
        let mut at = 0;
        for (index, (range, family)) in spans.into_iter().enumerate() {
            if range.start > at {
                parts.push(text[at..range.start].to_owned().into_any_element());
            }
            let name = text[range.clone()].to_owned();
            let hovered = session.hovered_register.as_deref() == Some(family.as_str());
            let description = isa::describe_register(arch, &name, windows)
                .map(|description| SharedString::from(format!("{name} · {description}")))
                .unwrap_or_else(|| name.clone().into());
            let family_for_hover = family.clone();
            parts.push(
                div()
                    .id(("disasm-reg", insn * 16 + index))
                    .rounded(px(3.))
                    .when(hovered, |this| this.bg(t.accent_tint).text_color(t.text))
                    // An element takes one hover handler: the tooltip lives
                    // on the inner span, the register highlight on this one.
                    .child(
                        div()
                            .id(("disasm-reg-tip", insn * 16 + index))
                            .child(name)
                            .managed_tooltip(move |window, cx| Tooltip::new(description.clone()).build(window, cx)),
                    )
                    .on_hover(cx.listener(move |this, hovering: &bool, _, cx| {
                        let family = hovering.then(|| family_for_hover.clone());
                        this.session.update(cx, |session, cx| session.hover_register(family, cx));
                    }))
                    .into_any_element(),
            );
            at = range.end;
        }
        if at < text.len() {
            parts.push(text[at..].to_owned().into_any_element());
        }
        h_flex()
            .flex_none()
            .whitespace_nowrap()
            .text_color(t.text)
            .children(parts)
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
        let description = isa::describe(listing.arch, &insn.mnemonic)
            .unwrap_or_else(|| format!("{} instruction", listing.arch.label()));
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
            .backdrop_blur(t.popover_blur)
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
        Some(
            deferred(anchored().position(position).snap_to_window_with_margin(px(8.)).child(popover)).with_priority(1),
        )
    }

    fn render_asm(&self, cx: &mut Context<Self>) -> AnyElement {
        let count = self.session.read(cx).rows.len();
        uniform_list(
            "disasm-rows",
            count,
            cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                let cx: &Context<Self> = cx;
                let session = this.session.read(cx);
                let t = tokens(cx);
                range
                    .map(|ix| this.render_row(ix, session, &t, cx))
                    .collect::<Vec<_>>()
            }),
        )
        .size_full()
        .py(px(10.))
        .track_scroll(&self.scroll)
        .into_any_element()
    }

    fn render_ir(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let session = self.session.read(cx);
        match &session.ir {
            Lazy::Idle | Lazy::Loading => loading(
                if session.is_rust() { "Compiling with cargo for the IR…" } else { "Compiling for the IR…" },
                &t,
            ),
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
                                    .child(
                                        h_flex()
                                            .flex_none()
                                            .whitespace_nowrap()
                                            .children(ir_tokens(&row.text, &t)),
                                    )
                                    .child(div().flex_1().min_w(px(8.)))
                                    .when_some(row.line, |this, line| {
                                        this.child(
                                            div()
                                                .flex_none()
                                                .text_size(px(11.))
                                                .text_color(t.line_number)
                                                .child(format!(":{line}")),
                                        )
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
            Lazy::Idle | Lazy::Loading => loading(
                if session.is_rust() {
                    "Compiling with cargo for the remarks…"
                } else {
                    "Compiling for the remarks…"
                },
                &t,
            ),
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
                        let path = session
                            .listing
                            .as_ref()
                            .and_then(|listing| listing.main_file().map(|(_, path)| path.to_path_buf()));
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
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(12.5))
                                    .text_color(t.text_secondary)
                                    .child(remark.message.clone()),
                            )
                            .on_click(move |_, window, cx| {
                                if let Some(path) = path.clone() {
                                    let workspace = workspace.clone();
                                    window.defer(cx, move |window, cx| {
                                        let _ = workspace
                                            .update(cx, |workspace, cx| workspace.open_file_at(path, line, 0, window, cx));
                                    });
                                }
                            })
                            .into_any_element()
                    })
                    .collect();
                v_flex()
                    .id("disasm-remarks")
                    .size_full()
                    .py(px(10.))
                    .overflow_y_scroll()
                    .children(rows)
                    .into_any_element()
            }
        }
    }

    /// The empty, loading, error and missing-tool states.
    fn render_status(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let t = tokens(cx);
        let session = self.session.read(cx);
        Some(match &session.status {
            Status::Ready => return None,
            Status::Empty => message_view(
                IconName::Binary,
                "Put the cursor in a function and choose Show disassembly (or ⋯ → Choose binary)".into(),
                &t,
            ),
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
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(t.text_secondary)
                            .text_center()
                            .child(message.clone()),
                    )
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .child(chip_button("disasm-retry", IconName::RefreshCw, "Try again", &t).on_click(
                                move |_, _, cx| session.update(cx, |session, cx| session.reload(cx)),
                            ))
                            .child(chip_button("disasm-choose", IconName::FolderOpen, "Choose binary…", &t).on_click(
                                cx.listener(|this, _: &ClickEvent, window, cx| this.choose_binary(window, cx)),
                            )),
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

/// What a loop header label's tooltip says: depth, size and trip hint.
fn label_tooltip(session: &Disasm, block: usize) -> Option<SharedString> {
    let listing = session.listing.as_ref()?;
    let (index, lp) = listing.cfg.loops.iter().enumerate().find(|(_, lp)| lp.header == block)?;
    let mut text = format!(
        "Loop header · depth {} · {} blocks",
        lp.depth,
        lp.blocks.len()
    );
    if let Some(analysis) = session.analyses.get(&index).and_then(Lazy::ready) {
        if let Some(trip) = &analysis.facts.trip {
            text.push_str(" · ");
            text.push_str(&trip.describe());
        }
    }
    Some(text.into())
}

/// An arrow's part in one row.
#[derive(Clone, Copy)]
struct ArrowPart {
    lane: usize,
    starts: bool,
    ends: bool,
    /// The row is the arrow's top or bottom end.
    top: bool,
    bottom: bool,
    backward: bool,
    from: usize,
    to: usize,
}

fn arrows_through(arrows: &[ArrowRow], row: usize) -> Vec<ArrowPart> {
    arrows
        .iter()
        .filter(|arrow| arrow.from.min(arrow.to) <= row && row <= arrow.from.max(arrow.to))
        .map(|arrow| ArrowPart {
            lane: arrow.lane,
            starts: arrow.from == row,
            ends: arrow.to == row,
            top: arrow.from.min(arrow.to) == row,
            bottom: arrow.from.max(arrow.to) == row,
            backward: arrow.backward,
            from: arrow.from,
            to: arrow.to,
        })
        .collect()
}

/// Draw the arrows' segments in one row's gutter: the lane's vertical, the
/// stub at each end, and the head where it lands.
fn paint_arrows(
    parts: &[ArrowPart],
    active: Option<usize>,
    bounds: Bounds<Pixels>,
    accent: Hsla,
    muted: Hsla,
    strong: Hsla,
    window: &mut Window,
) {
    let mid = bounds.origin.y + bounds.size.height / 2.;
    let end_x = bounds.origin.x + px(GUTTER - 3.);
    for part in parts {
        let lit = active.is_some_and(|row| row == part.from || row == part.to);
        let color = match (part.backward, lit) {
            (true, true) => accent,
            (true, false) => accent.opacity(0.6),
            (false, true) => strong,
            (false, false) => muted,
        };
        let width = if lit { px(1.5) } else { px(1.) };
        let x = bounds.origin.x + px(GUTTER - 6. - LANE_STEP * part.lane as f32);
        let top = if part.top { mid } else { bounds.origin.y };
        let bottom = if part.bottom { mid } else { bounds.origin.y + bounds.size.height };
        if bottom > top {
            window.paint_quad(fill(Bounds::new(point(x, top), size(width, bottom - top)), color));
        }
        if part.starts || part.ends {
            let stub_end = if part.ends { end_x - px(4.) } else { end_x };
            window.paint_quad(fill(
                Bounds::new(point(x, mid - width / 2.), size(stub_end - x, width)),
                color,
            ));
        }
        if part.ends {
            let mut head = PathBuilder::fill();
            head.move_to(point(end_x - px(4.5), mid - px(3.)));
            head.line_to(point(end_x, mid));
            head.line_to(point(end_x - px(4.5), mid + px(3.)));
            head.close();
            if let Ok(path) = head.build() {
                window.paint_path(path, color);
            }
        }
    }
}

/// LLVM IR tokens coloured like the design's code: keywords, values,
/// globals, types, numbers and comments.
fn ir_tokens(text: &str, t: &Tokens) -> Vec<AnyElement> {
    const KEYWORDS: [&str; 34] = [
        "define", "declare", "ret", "br", "label", "call", "load", "store", "alloca", "getelementptr", "icmp",
        "fcmp", "phi", "select", "add", "sub", "mul", "fadd", "fsub", "fmul", "fdiv", "and", "or", "xor", "shl",
        "lshr", "ashr", "zext", "sext", "trunc", "switch", "inbounds", "nuw", "nsw",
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
        .child(
            div()
                .text_size(px(12.5))
                .text_color(t.text_secondary)
                .text_center()
                .child(message),
        )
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
                        .child(
                            div()
                                .text_size(px(12.5))
                                .text_color(t.text)
                                .child(format!("Installing {}… {elapsed}s", install.plan.what)),
                        )
                        .child(
                            div()
                                .font_family(t.mono_font.clone())
                                .text_size(px(11.))
                                .text_color(t.text_muted)
                                .child(install.plan.display.clone()),
                        ),
                )
                .child(chip_button("disasm-install-cancel", IconName::X, "Cancel", &t).on_click(move |_, _, cx| {
                    session.update(cx, |session, cx| session.cancel_install(cx))
                }))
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
                .child(
                    div()
                        .font_family(t.mono_font.clone())
                        .text_size(px(11.5))
                        .text_color(t.text_muted)
                        .child(plan.display.clone()),
                )
                .when_some(error, |this, error| {
                    this.child(div().text_size(px(12.)).text_color(t.danger).child(error))
                })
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
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        Some("Assembly".into())
    }

    /// The tile, "Assembly" and "18 lines · 64 bytes".
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let meta = self.session.read(cx).meta.clone();
        h_flex()
            .gap(px(8.))
            .child(tile(IconName::Binary, t.accent))
            .child("Assembly")
            .when(!meta.is_empty(), |this| {
                this.child(
                    div()
                        .text_size(px(12.))
                        .font_weight(FontWeight::NORMAL)
                        .text_color(t.text_muted)
                        .child(meta),
                )
            })
    }

    /// Asm | LLVM IR | Opt remarks.
    fn title_suffix(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let t = tokens(cx);
        let session = self.session.read(cx);
        session.listing.as_ref()?;
        let view = session.view;
        let ir_reason: Option<SharedString> = match &session.source {
            Some(source) => source.no_ir_reason().map(Into::into),
            None => Some("No compile command found for the source".into()),
        };
        let remarks_reason: Option<SharedString> = match &session.source {
            Some(source) if source.has_remarks() => None,
            Some(_) => Some("This compiler writes no remarks dove can read".into()),
            None => Some("No compile command found for the source".into()),
        };
        let selected_ix = match view {
            View::Asm => 0.,
            View::Ir => 1.,
            View::Remarks => 2.,
        };
        let shown = ease(
            ease_id("disasm-view", cx.entity_id().as_u64()),
            selected_ix,
            SELECT_EASE,
            window,
            cx,
        );
        let segment = |id: &'static str, label: &'static str, ix: f32, value: View, reason: Option<SharedString>| {
            let on = (1. - (shown - ix).abs()).clamp(0., 1.);
            let session = self.session.clone();
            let disabled = reason.is_some();
            div()
                .id(id)
                .py(px(3.))
                .px(px(10.))
                .rounded(px(6.))
                .text_size(px(12.))
                .bg(t.hover_bg.opacity(on))
                .text_color(if disabled { t.line_number } else { mix(t.text_muted, t.text, on) })
                .when(!disabled, |this| {
                    this.cursor_pointer()
                        .hover(|style| style.text_color(t.text))
                        .on_click(move |_, _, cx| session.update(cx, |session, cx| session.set_view(value, cx)))
                })
                .when_some(reason, |this, reason| {
                    this.managed_tooltip(move |window, cx| Tooltip::new(reason.clone()).build(window, cx))
                })
                .child(label)
        };
        Some(
            h_flex()
                .p(px(2.))
                .gap(px(2.))
                .rounded(px(8.))
                .bg(t.well_bg)
                .child(segment("disasm-seg-asm", "Asm", 0., View::Asm, None))
                .child(segment("disasm-seg-ir", "LLVM IR", 1., View::Ir, ir_reason))
                .child(segment("disasm-seg-remarks", "Opt remarks", 2., View::Remarks, remarks_reason)),
        )
    }

    /// Go to function, choose binary, reload, copy.
    fn dropdown_menu(&mut self, menu: PopupMenu, window: &mut Window, cx: &mut Context<Self>) -> PopupMenu {
        let has_binary = self.session.read(cx).binary.is_some();
        let this = cx.weak_entity();
        let anchor = window.mouse_position();
        let picker = this.clone();
        let chooser = this.clone();
        let copier = this.clone();
        let session = self.session.clone();
        menu.item(
            PopupMenuItem::new("Go to function…")
                .icon(IconName::SquareFunction)
                .disabled(!has_binary)
                .on_click(move |_, window, cx| {
                    let _ = picker.update(cx, |this, cx| this.open_picker(anchor, window, cx));
                }),
        )
        .item(
            PopupMenuItem::new("Choose binary…")
                .icon(IconName::FolderOpen)
                .on_click(move |_, window, cx| {
                    let _ = chooser.update(cx, |this, cx| this.choose_binary(window, cx));
                }),
        )
        .item(
            PopupMenuItem::new("Reload")
                .icon(IconName::RefreshCw)
                .disabled(!has_binary)
                .on_click(move |_, _, cx| session.update(cx, |session, cx| session.reload(cx))),
        )
        .item(
            PopupMenuItem::new("Copy assembly")
                .icon(IconName::Copy)
                .disabled(!has_binary)
                .on_click(move |_, _, cx| {
                    let _ = copier.update(cx, |this, cx| this.copy_assembly(cx));
                }),
        )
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
