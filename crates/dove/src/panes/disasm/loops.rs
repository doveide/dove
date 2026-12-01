//! The loop analysis pane: the current loop's cycles per iteration and IPC
//! (llvm-mca), its instruction mix, vector width and bottleneck, and the
//! same loop in another build.

use dove_disasm::{
    analysis::{Analysis, Bottleneck},
    isa,
    tools::{self, Tool},
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _,
    dock::{BasePanel, Panel, PanelControl, PanelEvent, PanelState},
    h_flex,
    menu::{PopupMenu, PopupMenuItem},
    spinner::Spinner,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    LOOPS_PANEL_NAME,
    asm::chip_button,
    session::{Disasm, Lazy, Status},
};
use crate::{
    panes::PaneDeps,
    theme::{Tokens, tokens},
};

pub struct LoopPanel {
    session: Entity<Disasm>,
    focus_handle: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

/// One metric card.
struct Card {
    label: &'static str,
    value: SharedString,
    color: Hsla,
    detail: SharedString,
    /// The comparison build's value.
    compared: Option<SharedString>,
}

impl LoopPanel {
    pub fn new(_: PaneDeps, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let session = super::session(cx);
        let subscriptions = vec![cx.observe(&session, |_, _, cx| {
            cx.emit(PanelEvent::LayoutChanged);
            cx.notify();
        })];
        Self {
            session,
            focus_handle: cx.focus_handle(),
            _subscriptions: subscriptions,
        }
    }

    /// The five cards for `analysis` of the loop `insns`.
    fn cards(&self, analysis: &Analysis, session: &Disasm, t: &Tokens) -> Vec<Card> {
        let facts = &analysis.facts;
        let bottleneck = analysis.bottleneck();
        let compared = session.compare.as_ref().and_then(|(_, state)| state.ready()).and_then(|compared| {
            Some((compared.label.clone(), compared.analysis.clone()?))
        });
        let arch = session.listing.as_ref().map_or(dove_disasm::Arch::Other, |listing| listing.arch);
        let dash: SharedString = "—".into();

        let cycles = analysis.cycles_per_iteration();
        let cycles_detail: SharedString = match (&analysis.mca, &bottleneck) {
            (None, _) => "needs llvm-mca".into(),
            (_, Bottleneck::Dependency { register, .. }) => format!("bound by the {register} chain").into(),
            (_, Bottleneck::Ports { busiest }) if !busiest.is_empty() => format!("bound by ports {busiest}").into(),
            (_, Bottleneck::Ports { .. }) => "bound by port pressure".into(),
            (_, Bottleneck::Throughput) => "bound by the front end".into(),
            (_, Bottleneck::None) => "no single bound".into(),
        };
        let compared_cycles = compared.as_ref().map(|(label, other)| -> SharedString {
            match (cycles, other.cycles_per_iteration()) {
                (Some(ours), Some(theirs)) if theirs > 0. => {
                    let ratio = ours / theirs;
                    let change = if ratio >= 1.05 {
                        format!(" · {ratio:.1}× faster")
                    } else if ratio <= 0.95 {
                        format!(" · {:.1}× slower", 1. / ratio)
                    } else {
                        " · the same".to_owned()
                    };
                    format!("{label}: {theirs:.2}{change}").into()
                }
                _ => format!("{label}: —").into(),
            }
        });

        let ipc = analysis.mca.as_ref().map(|report| report.ipc);
        let ipc_detail: SharedString = match &analysis.mca {
            Some(report) => format!("of {} wide", report.dispatch_width).into(),
            None => "needs llvm-mca".into(),
        };
        let compared_ipc = compared.as_ref().map(|(label, other)| -> SharedString {
            match &other.mca {
                Some(report) => format!("{label}: {:.2}", report.ipc).into(),
                None => format!("{label}: —").into(),
            }
        });

        let mut mix = vec![
            format!("{} branch", facts.branches),
            format!("{} load", facts.loads),
        ];
        if facts.stores > 0 {
            mix.push(format!("{} store", facts.stores));
        }
        if facts.calls > 0 {
            mix.push(format!("{} call", facts.calls));
        }
        let compared_count = compared
            .as_ref()
            .map(|(label, other)| -> SharedString { format!("{label}: {}", other.facts.instructions).into() });

        let host = isa::host_simd(arch);
        let width = |analysis: &Analysis| -> (String, bool) {
            match analysis.facts.vector {
                Some(simd) => (format!("{}-bit", simd.bits), false),
                None => ("scalar".to_owned(), true),
            }
        };
        let (vector, scalar) = width(analysis);
        let vector_detail: SharedString = match (facts.vector, host) {
            (Some(simd), Some((name, bits))) if simd.bits < bits => format!("{name} available").into(),
            (Some(simd), _) => match simd.element {
                Some(element) => format!(
                    "{} × {element}-bit {}",
                    simd.bits / element,
                    if simd.float { "floats" } else { "ints" }
                )
                .into(),
                None => "scalable vectors".into(),
            },
            (None, Some((name, _))) => format!("{name} available").into(),
            (None, None) => "no vector instructions".into(),
        };
        let compared_vector = compared
            .as_ref()
            .map(|(label, other)| -> SharedString { format!("{label}: {}", width(other).0).into() });

        let (bottleneck_value, bottleneck_detail): (SharedString, SharedString) = match (&analysis.mca, &bottleneck) {
            (None, _) => (dash.clone(), "needs llvm-mca".into()),
            (_, Bottleneck::Dependency { chain, cycles, .. }) => (
                "dependency".into(),
                format!("{chain}, {cycles} cycle{}", if *cycles == 1 { "" } else { "s" }).into(),
            ),
            (_, Bottleneck::Ports { busiest }) => (
                "ports".into(),
                if busiest.is_empty() { "execution ports busy".into() } else { busiest.clone().into() },
            ),
            (Some(report), Bottleneck::Throughput) => (
                "front end".into(),
                format!("{} cycles per block", trim(report.block_rthroughput)).into(),
            ),
            (_, Bottleneck::None) => ("none".into(), "llvm-mca sees no bottleneck".into()),
        };
        let compared_bottleneck = compared.as_ref().map(|(label, other)| -> SharedString {
            let name = match other.bottleneck() {
                Bottleneck::Dependency { cycles, .. } => format!("dependency, {cycles} cycles"),
                Bottleneck::Ports { .. } => "ports".to_owned(),
                Bottleneck::Throughput => "front end".to_owned(),
                Bottleneck::None => "none".to_owned(),
            };
            format!("{label}: {name}").into()
        });

        vec![
            Card {
                label: "Cycles / iteration",
                value: cycles.map_or(dash.clone(), |cycles| format!("{cycles:.2}").into()),
                color: if cycles.is_some() { t.warning } else { t.text_muted },
                detail: cycles_detail,
                compared: compared_cycles,
            },
            Card {
                label: "IPC",
                value: ipc.map_or(dash.clone(), |ipc| format!("{ipc:.2}").into()),
                color: if ipc.is_some() { t.text } else { t.text_muted },
                detail: ipc_detail,
                compared: compared_ipc,
            },
            Card {
                label: "Instructions",
                value: facts.instructions.to_string().into(),
                color: t.text,
                detail: mix.join(" · ").into(),
                compared: compared_count,
            },
            Card {
                label: "Vector width",
                value: vector.into(),
                color: if scalar { t.danger } else { t.text },
                detail: vector_detail,
                compared: compared_vector,
            },
            Card {
                label: "Bottleneck",
                value: bottleneck_value,
                color: t.text,
                detail: bottleneck_detail,
                compared: compared_bottleneck,
            },
        ]
    }

    fn render_card(card: Card, t: &Tokens) -> Div {
        v_flex()
            .flex_1()
            .min_w_0()
            .gap(px(4.))
            .py(px(12.))
            .px(px(14.))
            .rounded(px(12.))
            .bg(t.well_bg)
            .border_1()
            .border_color(t.border)
            .child(
                div()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.text_muted)
                    .child(card.label),
            )
            .child(
                div()
                    .text_size(px(22.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(card.color)
                    .truncate()
                    .child(card.value),
            )
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(t.text_secondary)
                    .truncate()
                    .child(card.detail),
            )
            .when_some(card.compared, |this, compared| {
                this.child(
                    h_flex()
                        .gap(px(5.))
                        .text_size(px(11.5))
                        .text_color(t.text_muted)
                        .child(Icon::new(IconName::GitCompare).size(px(11.)).text_color(t.text_muted))
                        .child(div().truncate().child(compared)),
                )
            })
    }

    fn message(icon: IconName, text: impl Into<SharedString>, t: &Tokens) -> AnyElement {
        h_flex()
            .size_full()
            .justify_center()
            .gap(px(8.))
            .text_size(px(12.5))
            .text_color(t.text_muted)
            .child(Icon::new(icon).size(px(14.)).text_color(t.text_muted))
            .child(text.into())
            .into_any_element()
    }

    /// The row offering llvm-mca, or LLVM's install in progress.
    fn render_mca_missing(&self, t: &Tokens, cx: &Context<Self>) -> AnyElement {
        let session = self.session.read(cx);
        if let Some(install) = &session.install
            && install.error.is_none()
        {
            let elapsed = install.started.elapsed().as_secs();
            let handle = self.session.clone();
            return h_flex()
                .gap(px(10.))
                .text_size(px(12.))
                .text_color(t.text_secondary)
                .child(Spinner::new().xsmall().color(t.accent))
                .child(format!("Installing {}… {elapsed}s", install.plan.what))
                .child(
                    div()
                        .font_family(t.mono_font.clone())
                        .text_size(px(11.))
                        .text_color(t.text_muted)
                        .child(install.plan.display.clone()),
                )
                .child(chip_button("loops-install-cancel", IconName::X, "Cancel", t).on_click(move |_, _, cx| {
                    handle.update(cx, |session, cx| session.cancel_install(cx))
                }))
                .into_any_element();
        }
        let error = session.install.as_ref().and_then(|install| install.error.clone());
        let plan = tools::install_plan(&session.missing_tools());
        let handle = self.session.clone();
        h_flex()
            .gap(px(10.))
            .text_size(px(12.))
            .text_color(t.text_secondary)
            .child(Icon::new(IconName::Info).size(px(13.)).text_color(t.text_muted))
            .child("llvm-mca is not installed: cycles, IPC and the bottleneck need it.")
            .when_some(error, |this, error| this.child(div().text_color(t.danger).child(error)))
            .map(|this| match plan {
                Some(plan) => this.child(
                    chip_button("loops-install", IconName::Download, format!("Install {}", plan.what), t)
                        .on_click(move |_, _, cx| handle.update(cx, |session, cx| session.install_tools(cx))),
                ),
                None => this.child(div().text_color(t.text_muted).child(tools::manual_install_hint())),
            })
            .into_any_element()
    }
}

/// 1.20 as "1.2".
fn trim(value: f32) -> String {
    let text = format!("{value:.2}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

impl EventEmitter<PanelEvent> for LoopPanel {}

impl Focusable for LoopPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for LoopPanel {
    fn panel_name(&self) -> &'static str {
        LOOPS_PANEL_NAME
    }

    fn dump(&self, _: &App) -> PanelState {
        PanelState::new(LOOPS_PANEL_NAME)
    }
}

impl Panel for LoopPanel {
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        Some("Loop analysis".into())
    }

    /// The tile, "Loop analysis" and "llvm-mca · .LBB0_4 · 100 iterations".
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let session = self.session.read(cx);
        let meta: Option<SharedString> = session.loop_insns().map(|(_, label)| {
            match session.analysis() {
                Some(analysis) if analysis.mca.is_some() => {
                    format!("llvm-mca · {label} · {} iterations", analysis.iterations).into()
                }
                _ if tools::find(Tool::Mca).is_none() => format!("static · {label}").into(),
                _ => format!("llvm-mca · {label}").into(),
            }
        });
        h_flex()
            .gap(px(8.))
            .child(
                div()
                    .flex_none()
                    .size(px(22.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(6.))
                    .bg(t.raised_bg)
                    .child(Icon::new(IconName::Gauge).size(px(14.)).text_color(t.text_secondary)),
            )
            .child("Loop analysis")
            .when_some(meta, |this, meta| {
                this.child(
                    div()
                        .text_size(px(12.))
                        .font_weight(FontWeight::NORMAL)
                        .text_color(t.text_muted)
                        .child(meta),
                )
            })
    }

    /// "Compare with -O3".
    fn title_suffix(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let t = tokens(cx);
        let session = self.session.read(cx);
        session.analysis()?;
        let variants = session.variants();
        let rust = session.is_rust();
        let first = *variants.first()?;
        let (variant, loading) = match &session.compare {
            Some((variant, Lazy::Loading)) => (*variant, true),
            Some((variant, _)) => (*variant, false),
            None => (first, false),
        };
        let label: SharedString = if loading {
            format!("Building {}…", variant.label(rust)).into()
        } else {
            format!("Compare with {}", variant.label(rust)).into()
        };
        let handle = self.session.clone();
        let failed = match &session.compare {
            Some((_, Lazy::Failed(message))) => Some(message.clone()),
            _ => None,
        };
        Some(
            h_flex()
                .gap(px(8.))
                .when_some(failed, |this, message| {
                    this.child(
                        div()
                            .max_w(px(320.))
                            .truncate()
                            .text_size(px(12.))
                            .text_color(t.danger)
                            .child(message),
                    )
                })
                .child(
                    chip_button("loops-compare", IconName::GitCompare, label, &t)
                        .when(loading, |this| this.opacity(0.7))
                        .when(!loading, |this| {
                            this.on_click(move |_, _, cx| handle.update(cx, |session, cx| session.compare(variant, cx)))
                        }),
                ),
        )
    }

    /// The other comparisons, and clearing one.
    fn dropdown_menu(&mut self, menu: PopupMenu, _: &mut Window, cx: &mut Context<Self>) -> PopupMenu {
        let session = self.session.read(cx);
        let rust = session.is_rust();
        let mut menu = menu;
        for variant in session.variants() {
            let handle = self.session.clone();
            menu = menu.item(
                PopupMenuItem::new(format!("Compare with {}", variant.label(rust)))
                    .icon(IconName::GitCompare)
                    .on_click(move |_, _, cx| handle.update(cx, |session, cx| session.compare(variant, cx))),
            );
        }
        let has_compare = session.compare.is_some();
        let handle = self.session.clone();
        menu.item(
            PopupMenuItem::new("Clear comparison")
                .icon(IconName::X)
                .disabled(!has_compare)
                .on_click(move |_, _, cx| {
                    handle.update(cx, |session, cx| {
                        session.compare = None;
                        cx.notify();
                    })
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

impl Render for LoopPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let cx: &Context<Self> = cx;
        let session = self.session.read(cx);
        let body = match (&session.status, session.listing.as_ref()) {
            (Status::Ready, Some(listing)) => match (session.loop_insns(), session.analysis()) {
                (None, _) => Self::message(IconName::Info, format!("No loops in {}", listing.function.name), &t),
                (Some(_), None) if session.analysis_loading() => {
                    h_flex()
                        .size_full()
                        .justify_center()
                        .gap(px(8.))
                        .text_size(px(12.5))
                        .text_color(t.text_muted)
                        .child(Spinner::new().xsmall().color(t.text_muted))
                        .child("Simulating the loop with llvm-mca…")
                        .into_any_element()
                }
                (Some(_), None) => Self::message(IconName::Info, "Select an instruction in a loop", &t),
                (Some(_), Some(analysis)) => {
                    let cards = self.cards(analysis, session, &t);
                    v_flex()
                        .size_full()
                        .gap(px(10.))
                        .child(h_flex().w_full().gap(px(10.)).items_start().children(
                            cards.into_iter().map(|card| Self::render_card(card, &t)),
                        ))
                        .when(analysis.mca.is_none(), |this| this.child(self.render_mca_missing(&t, cx)))
                        .when_some(
                            session
                                .compare
                                .as_ref()
                                .and_then(|(_, state)| state.ready())
                                .and_then(|compared| Some((compared.label.clone(), compared.note.clone()?))),
                            |this, (label, note)| {
                                this.child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(t.text_muted)
                                        .child(format!("{label}: {note}")),
                                )
                            },
                        )
                        .into_any_element()
                }
            },
            (Status::Loading(_), _) => Self::message(IconName::Binary, "Disassembling…", &t),
            _ => Self::message(IconName::Gauge, "Show a function's disassembly to analyse its loops", &t),
        };
        v_flex()
            .id("dove-disasm-loops")
            .track_focus(&self.focus_handle)
            .size_full()
            .py(px(12.))
            .px(px(14.))
            .font_family(t.ui_font.clone())
            .child(body)
    }
}
