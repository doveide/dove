//! The Debug pane (right dock): the threads (goroutines for Go), the
//! selected thread's call stack, the selected frame's variables (opened
//! lazily), watch expressions, breakpoints with their on/off switches, and
//! the adapter's exception breakpoints. Above them, while needed: the
//! adapter install offer and its progress, or how to start.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

use dove_dap::RequestKind;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _,
    dock::{BasePanel, Panel, PanelControl, PanelEvent, PanelState},
    h_flex,
    input::{Input, InputEvent, InputState},
    menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem},
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    AttachToProcess, RemoveAllBreakpoints, StartDebugging, StopDebugging,
    condition::{self, ConditionEditor, ConditionEvent},
    model::{BreakpointField, BreakpointKind, BreakpointSpec, ValueKind, place},
    picker::{PickerEvent, ProcessPicker},
    store::{DebugStore, FrameCode, Phase, VarRow, store},
};
use crate::{
    panes::{PaneDeps, SELECT_EASE, ease, ease_id, file_icon, problems::tile},
    theme::{Tokens, tokens},
};

pub const PANEL_NAME: &str = "dove.debug";

/// Threads listed before "N more".
const THREADS_SHOWN: usize = 12;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Section {
    Threads,
    Stack,
    Variables,
    Watch,
    Breakpoints,
    Exceptions,
}

pub struct DebugPanel {
    deps: PaneDeps,
    store: Entity<DebugStore>,
    focus_handle: FocusHandle,
    collapsed: HashSet<Section>,
    all_threads: bool,
    adding_watch: bool,
    watch_input: Entity<InputState>,
    picker: Option<(Entity<ProcessPicker>, Subscription)>,
    condition: Option<(Entity<ConditionEditor>, Subscription)>,
    _subscriptions: Vec<Subscription>,
}

impl DebugPanel {
    pub fn new(deps: PaneDeps, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let store = store(cx);
        let root = deps.project.read(cx).root().to_path_buf();
        store.update(cx, |store, cx| store.ensure_root(&root, cx));
        let watch_input = cx.new(|cx| InputState::new(window, cx).placeholder("Expression to watch"));
        let subscriptions = vec![
            cx.observe(&store, |_, _, cx| cx.notify()),
            cx.subscribe_in(&watch_input, window, |this, input, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => {
                    let expression = input.read(cx).value().to_string();
                    input.update(cx, |input, cx| input.set_value("", window, cx));
                    this.adding_watch = false;
                    this.store.update(cx, |store, cx| store.add_watch(expression, cx));
                    cx.notify();
                }
                InputEvent::Blur
                    if this.adding_watch && input.read(cx).value().is_empty() => {
                        this.adding_watch = false;
                        cx.notify();
                    }
                _ => {}
            }),
            cx.observe(&deps.project, |this, project, cx| {
                let root = project.read(cx).root().to_path_buf();
                this.store.update(cx, |store, cx| store.ensure_root(&root, cx));
            }),
        ];
        Self {
            deps,
            store,
            focus_handle: cx.focus_handle(),
            collapsed: HashSet::new(),
            all_threads: false,
            adding_watch: false,
            watch_input,
            picker: None,
            condition: None,
            _subscriptions: subscriptions,
        }
    }

    /// Show the attach picker over the pane.
    pub fn open_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picker = cx.new(|cx| ProcessPicker::new(window, cx));
        let subscription = cx.subscribe_in(&picker, window, |this, _, event: &PickerEvent, window, cx| {
            if let PickerEvent::Picked(process) = event {
                let handle = window.window_handle();
                this.store.update(cx, |store, cx| store.attach(process, Some(handle), cx));
            }
            this.picker = None;
            cx.notify();
        });
        self.picker = Some((picker, subscription));
        cx.notify();
    }

    fn edit_condition(&mut self, spec: &BreakpointSpec, field: BreakpointField, anchor: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let editor = cx.new(|cx| ConditionEditor::new(spec.path.clone(), spec.line, field, anchor, window, cx));
        let subscription = cx.subscribe(&editor, |this, _, ConditionEvent::Closed, cx| {
            this.condition = None;
            cx.notify();
        });
        self.condition = Some((editor, subscription));
        cx.notify();
    }

    fn open_at(&self, path: PathBuf, line: u32, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.open_file_at(path, line, 1, window, cx));
        });
    }

    fn toggle_section(&mut self, section: Section, cx: &mut Context<Self>) {
        if !self.collapsed.remove(&section) {
            self.collapsed.insert(section);
        }
        cx.notify();
    }

    fn section_header(
        &self,
        section: Section,
        label: SharedString,
        trailing: Option<AnyElement>,
        t: &Tokens,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let open = !self.collapsed.contains(&section);
        h_flex()
            .id(("debug-section", section as usize))
            .flex_none()
            .w_full()
            .h(px(28.))
            .pt(px(6.))
            .px(px(8.))
            .gap(px(6.))
            .cursor_pointer()
            .child(
                Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight })
                    .size(px(12.))
                    .text_color(t.text_muted),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text_secondary)
                    .child(label),
            )
            .child(div().flex_1())
            .children(trailing)
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_section(section, cx)))
    }

    fn count(count: usize, t: &Tokens) -> AnyElement {
        div()
            .text_size(px(11.5))
            .text_color(t.text_muted)
            .child(count.to_string())
            .into_any_element()
    }

    /// The install offer, its progress, what is starting, or how to start.
    fn render_state(&self, t: &Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        let store = self.store.read(cx);
        let card = || {
            v_flex()
                .flex_none()
                .w_full()
                .mx(px(0.))
                .my(px(4.))
                .p(px(10.))
                .gap(px(8.))
                .rounded(px(9.))
                .bg(t.well_bg)
                .border_1()
                .border_color(t.border)
        };
        let button = |id: &'static str, label: &'static str, primary: bool| {
            div()
                .id(id)
                .flex_none()
                .h(px(26.))
                .px(px(10.))
                .flex()
                .items_center()
                .rounded(px(7.))
                .text_size(px(12.))
                .font_weight(FontWeight::MEDIUM)
                .cursor_pointer()
                .when(primary, |this| this.bg(t.primary).text_color(t.on_primary))
                .when(!primary, |this| {
                    this.bg(t.raised_bg).border_1().border_color(t.border).text_color(t.text_secondary)
                })
                .hover(|style| style.opacity(0.9))
                .child(label)
        };
        let element = match store.phase() {
            Phase::NeedsAdapter { adapter, config, how } => card()
                .child(
                    h_flex()
                        .gap(px(8.))
                        .child(Icon::new(IconName::Download).size(px(14.)).text_color(t.accent))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .child(format!("{} needs {}", config.name, adapter.label())),
                        ),
                )
                .child(
                    div()
                        .font_family(t.mono_font.clone())
                        .text_size(px(11.5))
                        .text_color(t.text_muted)
                        .child(how.clone()),
                )
                .child(
                    h_flex()
                        .gap(px(6.))
                        .child(button("debug-install", "Install", true).on_click(cx.listener(|this, _, _, cx| {
                            this.store.update(cx, |store, cx| store.install_adapter(cx))
                        })))
                        .child(button("debug-not-now", "Not now", false).on_click(cx.listener(|this, _, _, cx| {
                            this.store.update(cx, |store, cx| store.dismiss(cx))
                        }))),
                )
                .into_any_element(),
            Phase::Installing { adapter, progress, .. } => {
                let fraction = progress.fraction;
                card()
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .child(crate::kit::spinner(14., t.accent))
                            .child(
                                div()
                                    .flex_1()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(format!("Installing {}", adapter.label())),
                            )
                            .child(button("debug-install-cancel", "Cancel", false).on_click(cx.listener(
                                |this, _, _, cx| this.store.update(cx, |store, cx| store.cancel_install(cx)),
                            ))),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(4.))
                            .rounded(px(2.))
                            .bg(t.border)
                            .child(
                                div()
                                    .h_full()
                                    .rounded(px(2.))
                                    .bg(t.accent)
                                    .map(|bar| match fraction {
                                        Some(fraction) => bar.w(relative(fraction.clamp(0.02, 1.))),
                                        None => bar.w(relative(1.)).opacity(0.35),
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .truncate()
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.))
                            .text_color(t.text_muted)
                            .child(progress.message.clone()),
                    )
                    .into_any_element()
            }
            Phase::Preparing | Phase::Starting { .. } | Phase::Building { .. } => {
                let text = match store.phase() {
                    Phase::Building { config, .. } => format!("Building {}…", config.name),
                    Phase::Starting { config } => match config.request {
                        RequestKind::Launch => format!("Starting {}…", config.name),
                        RequestKind::Attach => format!("Attaching to {}…", config.name),
                    },
                    _ if store.is_configuring() => "Building the project first (it has no run target yet)…".to_owned(),
                    _ => "Finding what to debug…".to_owned(),
                };
                h_flex()
                    .flex_none()
                    .h(px(30.))
                    .px(px(8.))
                    .gap(px(8.))
                    .child(crate::kit::spinner(13., t.accent))
                    .child(div().text_size(px(12.)).text_color(t.text_secondary).child(text))
                    .into_any_element()
            }
            Phase::Idle | Phase::Ended { .. } => {
                let ended = match store.phase() {
                    Phase::Ended { message } => Some(message.clone()),
                    _ => None,
                };
                v_flex()
                    .flex_none()
                    .w_full()
                    .px(px(8.))
                    .py(px(6.))
                    .gap(px(8.))
                    .when_some(ended, |this, message| {
                        this.child(div().text_size(px(12.)).text_color(t.text_muted).child(message))
                    })
                    .child(
                        h_flex()
                            .gap(px(6.))
                            .child(button("debug-start", "Start debugging  F5", true).on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(StartDebugging), cx)
                            }))
                            .child(button("debug-attach", "Attach to process…", false).on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(AttachToProcess), cx)
                            })),
                    )
                    .into_any_element()
            }
            Phase::Live(_) => return None,
        };
        Some(element)
    }

    fn render_threads(&self, rows: &mut Vec<AnyElement>, t: &Tokens, cx: &mut Context<Self>) {
        let store = self.store.read(cx);
        let Some(live) = store.live() else { return };
        let label: SharedString = SharedString::new_static(live.adapter().thread_label());
        let count = live.threads.len();
        rows.push(
            self.section_header(Section::Threads, label, Some(Self::count(count, t)), t, cx)
                .into_any_element(),
        );
        if self.collapsed.contains(&Section::Threads) {
            return;
        }
        let selected = live.thread;
        let limit = if self.all_threads { usize::MAX } else { THREADS_SHOWN };
        for thread in live.threads.iter().take(limit) {
            let id = thread.id;
            let on = selected == Some(id);
            rows.push(
                h_flex()
                    .id(("debug-thread", id as u64))
                    .flex_none()
                    .w_full()
                    .h(px(26.))
                    .pl(px(26.))
                    .pr(px(8.))
                    .gap(px(8.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .when(on, |this| this.bg(t.accent_tint))
                    .when(!on, |this| this.hover(|style| style.bg(t.hover_bg)))
                    .child(
                        div()
                            .flex_none()
                            .size(px(7.))
                            .rounded_full()
                            .bg(if thread.paused { t.warning } else { t.status_done }),
                    )
                    .child(
                        div()
                            .flex_none()
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.5))
                            .text_color(t.text_muted)
                            .child(id.to_string()),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(t.mono_font.clone())
                            .text_size(px(12.))
                            .text_color(t.text)
                            .when(on, |this| this.font_weight(FontWeight::SEMIBOLD))
                            .child(thread.name.clone()),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(11.5))
                            .text_color(t.text_muted)
                            .child(if thread.paused { "paused" } else { "running" }),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.store.update(cx, |store, cx| store.select_thread(id, cx))
                    }))
                    .into_any_element(),
            );
        }
        if count > limit {
            rows.push(
                div()
                    .id("debug-more-threads")
                    .flex_none()
                    .h(px(24.))
                    .pl(px(26.))
                    .flex()
                    .items_center()
                    .text_size(px(11.5))
                    .text_color(t.link)
                    .cursor_pointer()
                    .child(format!("{} more", count - limit))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.all_threads = true;
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
    }

    fn render_stack(&self, rows: &mut Vec<AnyElement>, t: &Tokens, cx: &mut Context<Self>) {
        let store = self.store.read(cx);
        let Some(live) = store.live() else { return };
        rows.push(
            self.section_header(Section::Stack, "Call stack".into(), None, t, cx)
                .into_any_element(),
        );
        if self.collapsed.contains(&Section::Stack) {
            return;
        }
        if !live.is_paused() {
            rows.push(Self::note("Running", t));
            return;
        }
        for (ix, frame) in live.frames.iter().enumerate() {
            let on = ix == live.frame;
            let code = live.code.get(ix);
            let subtle = matches!(frame.presentation_hint.as_deref(), Some("subtle" | "deemphasize"))
                || frame.source.as_ref().is_none_or(|source| source.presentation_hint.as_deref() == Some("deemphasize"));
            let source_path = frame.source.as_ref().and_then(|source| source.path.as_deref()).map(Path::new);
            // A file shows as `main.cpp:8`; disassembly by its module
            // (`ntdll.dll`: its lines are instructions); a missing file by
            // its name and line.
            let location: SharedString = match (code, frame.source.as_ref()) {
                (Some(FrameCode::File(path)), _) => place(path, frame.line).into(),
                (_, Some(source)) => match (source.module(), source_path) {
                    (Some(module), _) => module.to_owned().into(),
                    (None, Some(path)) => place(path, frame.line).into(),
                    (None, None) => source.name.clone().unwrap_or_default().into(),
                },
                (_, None) => SharedString::default(),
            };
            let icon = if code.is_some_and(FrameCode::is_disassembly) {
                Icon::new(IconName::Binary).text_color(t.text_muted)
            } else {
                let icon_path = source_path.map_or_else(|| PathBuf::from(frame.name.as_str()), Path::to_path_buf);
                file_icon(&icon_path, t.text_muted, t)
            };
            rows.push(
                h_flex()
                    .id(("debug-frame", ix))
                    .flex_none()
                    .w_full()
                    .h(px(26.))
                    .pl(px(26.))
                    .pr(px(8.))
                    .gap(px(8.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .when(on, |this| this.bg(t.accent_tint))
                    .when(!on, |this| this.hover(|style| style.bg(t.hover_bg)))
                    .child(icon.flex_none().size(px(13.)))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(t.mono_font.clone())
                            .text_size(px(12.))
                            .text_color(if on {
                                t.text
                            } else if subtle {
                                t.text_muted
                            } else {
                                t.text_secondary
                            })
                            .when(on, |this| this.font_weight(FontWeight::SEMIBOLD))
                            .child(short_function(&frame.name)),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(11.5))
                            .text_color(t.text_muted)
                            .child(location),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.store.update(cx, |store, cx| store.select_frame(ix, cx))
                    }))
                    .into_any_element(),
            );
        }
        if let Some(total) = live.total_frames {
            rows.push(Self::note(format!("{} more frames", total as usize - live.frames.len()), t));
        }
    }

    fn note(text: impl Into<SharedString>, t: &Tokens) -> AnyElement {
        div()
            .flex_none()
            .h(px(24.))
            .pl(px(26.))
            .flex()
            .items_center()
            .text_size(px(11.5))
            .text_color(t.text_muted)
            .child(text.into())
            .into_any_element()
    }

    fn render_var_row(&self, row: VarRow, ix: usize, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let expandable = row.reference > 0;
        let value_color = value_color(row.kind, t);
        let watch = row.watch;
        let header = row.header;
        let indent = if watch.is_some() && row.depth == 0 { 12. } else { 12. + row.depth as f32 * 14. };
        let toggle_row = row.clone();
        h_flex()
            .id(("debug-var", ix))
            .group("debug-var")
            .flex_none()
            .w_full()
            .h(px(24.))
            .pl(px(indent))
            .pr(px(8.))
            .gap(px(6.))
            .rounded(px(7.))
            .hover(|style| style.bg(t.hover_bg))
            .when(expandable, |this| this.cursor_pointer())
            .child(if expandable {
                Icon::new(if row.expanded { IconName::ChevronDown } else { IconName::ChevronRight })
                    .size(px(12.))
                    .text_color(t.text_muted)
                    .flex_none()
                    .into_any_element()
            } else {
                div().flex_none().w(px(12.)).into_any_element()
            })
            .child(
                div()
                    .flex_none()
                    .max_w(relative(0.55))
                    .truncate()
                    .font_family(if header { t.ui_font.clone() } else { t.mono_font.clone() })
                    .text_size(px(12.))
                    .when(header, |this| this.font_weight(FontWeight::MEDIUM).text_color(t.text_secondary))
                    .when(!header, |this| this.text_color(t.text))
                    .child(row.name.clone()),
            )
            .when_some(row.type_.clone(), |this, type_| {
                this.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_family(t.mono_font.clone())
                        .text_size(px(11.))
                        .text_color(t.text_muted)
                        .child(type_),
                )
            })
            .child(div().flex_1())
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_family(t.mono_font.clone())
                    .text_size(px(12.))
                    .text_color(value_color)
                    .child(if row.loading {
                        SharedString::new_static("…")
                    } else {
                        super::model::one_line(&row.value, 200).into()
                    }),
            )
            .when_some(watch.filter(|_| row.depth == 0), |this, watch| {
                this.child(
                    div()
                        .id(("debug-unwatch", watch))
                        .flex_none()
                        .invisible()
                        .group_hover("debug-var", |style| style.visible())
                        .cursor_pointer()
                        .child(Icon::new(IconName::X).size(px(12.)).text_color(t.text_muted))
                        .tooltip(|window, cx| Tooltip::new("Remove watch").build(window, cx))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.store.update(cx, |store, cx| store.remove_watch(watch, cx))
                        })),
                )
            })
            .when_some(row.tooltip.clone().or_else(|| (!row.value.is_empty()).then(|| row.value.clone())), |this, tip| {
                this.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                if toggle_row.reference > 0 {
                    let row = toggle_row.clone();
                    this.store.update(cx, |store, cx| store.toggle_row(&row, cx));
                }
            }))
            .into_any_element()
    }

    fn render_variables(&self, rows: &mut Vec<AnyElement>, t: &Tokens, cx: &mut Context<Self>) {
        let store = self.store.read(cx);
        let Some(live) = store.live() else { return };
        let paused = live.is_paused();
        let vars = store.variable_rows();
        rows.push(
            self.section_header(Section::Variables, "Variables".into(), None, t, cx)
                .into_any_element(),
        );
        if self.collapsed.contains(&Section::Variables) {
            return;
        }
        if !paused {
            rows.push(Self::note("Pause to see variables", t));
            return;
        }
        if store.no_locals() {
            rows.push(Self::note("No locals in this frame", t));
        }
        for (ix, row) in vars.into_iter().enumerate() {
            rows.push(self.render_var_row(row, ix, t, cx));
        }
    }

    fn render_watch(&self, rows: &mut Vec<AnyElement>, t: &Tokens, cx: &mut Context<Self>) {
        let plus = div()
            .id("debug-add-watch")
            .size(px(22.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(7.))
            .cursor_pointer()
            .hover(|style| style.bg(t.hover_bg))
            .child(Icon::new(IconName::Plus).size(px(13.)).text_color(t.text_muted))
            .tooltip(|window, cx| Tooltip::new("Add watch expression").build(window, cx))
            .on_click(cx.listener(|this, _, window, cx| {
                cx.stop_propagation();
                this.adding_watch = true;
                this.collapsed.remove(&Section::Watch);
                this.watch_input.update(cx, |input, cx| input.focus(window, cx));
                cx.notify();
            }))
            .into_any_element();
        rows.push(
            self.section_header(Section::Watch, "Watch".into(), Some(plus), t, cx)
                .into_any_element(),
        );
        if self.collapsed.contains(&Section::Watch) {
            return;
        }
        let watch_rows = self.store.read(cx).watch_rows();
        for (ix, row) in watch_rows.into_iter().enumerate() {
            rows.push(self.render_var_row(row, 10_000 + ix, t, cx));
        }
        if self.adding_watch {
            rows.push(
                div()
                    .flex_none()
                    .w_full()
                    .h(px(28.))
                    .pl(px(30.))
                    .pr(px(8.))
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .w_full()
                            .h(px(24.))
                            .px(px(6.))
                            .flex()
                            .items_center()
                            .rounded(px(6.))
                            .bg(t.raised_bg)
                            .border_1()
                            .border_color(t.border)
                            .font_family(t.mono_font.clone())
                            .child(Input::new(&self.watch_input).xsmall().appearance(false).px_0().text_size(px(12.))),
                    )
                    .into_any_element(),
            );
        }
    }

    fn switch(&self, id: u64, on: bool, t: &Tokens, window: &mut Window, cx: &mut App) -> Div {
        let shown = ease(ease_id("debug-switch", id), if on { 1. } else { 0. }, SELECT_EASE, window, cx);
        div()
            .relative()
            .flex_none()
            .w(px(28.))
            .h(px(16.))
            .rounded(px(8.))
            .bg(crate::panes::mix(t.border_strong, t.accent, shown))
            .child(
                div()
                    .absolute()
                    .top(px(2.))
                    .left(px(2. + 12. * shown))
                    .size(px(12.))
                    .rounded_full()
                    .bg(gpui_kit::white()),
            )
    }

    fn render_breakpoints(&self, rows: &mut Vec<AnyElement>, t: &Tokens, window: &mut Window, cx: &mut Context<Self>) {
        let specs: Vec<BreakpointSpec> = self.store.read(cx).breakpoints().to_vec();
        rows.push(
            self.section_header(Section::Breakpoints, "Breakpoints".into(), Some(Self::count(specs.len(), t)), t, cx)
                .into_any_element(),
        );
        if self.collapsed.contains(&Section::Breakpoints) {
            return;
        }
        if specs.is_empty() {
            rows.push(Self::note("Click left of a line number (or press F9) to add one", t));
            return;
        }
        for (ix, spec) in specs.into_iter().enumerate() {
            let status = self.store.read(cx).status_of(&spec).cloned();
            let live = self.store.read(cx).live().is_some();
            let unverified = live && !status.as_ref().is_some_and(|status| status.verified);
            let detail: Option<SharedString> = spec
                .log_message
                .as_ref()
                .map(|message| format!("log {message}"))
                .or_else(|| spec.condition.as_ref().map(|condition| format!("when {condition}")))
                .or_else(|| spec.hit_condition.as_ref().map(|hits| format!("hit {hits}")))
                .map(Into::into);
            let key = ix as u64 * 100_003 + spec.line as u64;
            let switch = self.switch(key, spec.enabled, t, window, cx);
            let marker = breakpoint_marker(spec.kind(), spec.enabled, unverified, t);
            let message = status.and_then(|status| status.message);
            let (open_path, open_line) = (spec.path.clone(), spec.line);
            let (switch_path, enabled) = (spec.path.clone(), spec.enabled);
            let menu_spec = spec.clone();
            rows.push(
                h_flex()
                    .id(("debug-bp", ix))
                    .flex_none()
                    .w_full()
                    .h(px(26.))
                    .pl(px(26.))
                    .pr(px(8.))
                    .gap(px(8.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .hover(|style| style.bg(t.hover_bg))
                    .child(marker)
                    .child(
                        div()
                            .flex_none()
                            .font_family(t.mono_font.clone())
                            .text_size(px(12.))
                            .text_color(t.text_secondary)
                            .child(place(&spec.path, spec.line)),
                    )
                    .when_some(detail, |this, detail| {
                        this.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_family(t.mono_font.clone())
                                .text_size(px(11.))
                                .text_color(t.text_muted)
                                .child(detail),
                        )
                    })
                    .child(div().flex_1())
                    .child(
                        div()
                            .id(("debug-bp-switch", ix))
                            .cursor_pointer()
                            .child(switch)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                let path = switch_path.clone();
                                this.store
                                    .update(cx, |store, cx| store.set_enabled(&path, open_line, !enabled, cx));
                            })),
                    )
                    .when_some(message.filter(|_| unverified), |this, message| {
                        this.tooltip(move |window, cx| Tooltip::new(message.clone()).build(window, cx))
                    })
                    .on_click(cx.listener(move |this, _, window, cx| this.open_at(open_path.clone(), open_line, window, cx)))
                    .context_menu({
                        let this = cx.weak_entity();
                        move |menu, _, _| breakpoint_menu(menu, &menu_spec, this.clone())
                    })
                    .into_any_element(),
            );
        }
    }

    fn render_exceptions(&self, rows: &mut Vec<AnyElement>, t: &Tokens, window: &mut Window, cx: &mut Context<Self>) {
        let filters = self.store.read(cx).exception_filters();
        if filters.is_empty() {
            return;
        }
        rows.push(
            self.section_header(Section::Exceptions, "Exceptions".into(), None, t, cx)
                .into_any_element(),
        );
        if self.collapsed.contains(&Section::Exceptions) {
            return;
        }
        for (ix, (filter, on)) in filters.into_iter().enumerate() {
            let switch = self.switch(900_000 + ix as u64, on, t, window, cx);
            let id = filter.filter.clone();
            let description = filter.description.clone();
            rows.push(
                h_flex()
                    .id(("debug-exception", ix))
                    .flex_none()
                    .w_full()
                    .h(px(26.))
                    .pl(px(26.))
                    .pr(px(8.))
                    .gap(px(8.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .hover(|style| style.bg(t.hover_bg))
                    .child(Icon::new(IconName::Zap).size(px(12.)).text_color(t.warning))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.))
                            .text_color(t.text_secondary)
                            .child(filter.label.clone()),
                    )
                    .child(div().flex_1())
                    .child(switch)
                    .when_some(description, |this, description| {
                        this.tooltip(move |window, cx| Tooltip::new(description.clone()).build(window, cx))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let id = id.clone();
                        this.store.update(cx, |store, cx| store.set_exception_filter(&id, !on, cx));
                    }))
                    .into_any_element(),
            );
        }
    }

    /// "dlv · api" for the header.
    fn meta(&self, cx: &App) -> Option<SharedString> {
        let store = self.store.read(cx);
        let config = match store.phase() {
            Phase::Live(live) => &live.config,
            Phase::Starting { config }
            | Phase::Building { config, .. }
            | Phase::Installing { config, .. }
            | Phase::NeedsAdapter { config, .. } => config,
            _ => return None,
        };
        Some(format!("{} · {}", config.adapter.short(), config.name).into())
    }
}

/// The gutter mark of a breakpoint, small, for its row.
pub(crate) fn breakpoint_marker(kind: BreakpointKind, enabled: bool, unverified: bool, t: &Tokens) -> AnyElement {
    let color = if unverified { t.danger.opacity(0.55) } else { t.danger };
    let base = div().flex_none().size(px(10.));
    match (enabled, kind) {
        (false, _) => base.rounded_full().border_1().border_color(color).into_any_element(),
        (true, BreakpointKind::Logpoint) => div()
            .flex_none()
            .size(px(10.))
            .flex()
            .items_center()
            .justify_center()
            .child(Icon::new(IconName::Diamond).size(px(10.)).text_color(color))
            .into_any_element(),
        (true, BreakpointKind::Conditional) => base
            .rounded_full()
            .bg(color)
            .flex()
            .items_center()
            .justify_center()
            .child(div().w(px(5.)).h(px(1.5)).bg(t.panel_bg))
            .into_any_element(),
        (true, BreakpointKind::Plain) => base.rounded_full().bg(color).into_any_element(),
    }
}

/// The right-click menu of a breakpoint (its row, or its gutter mark).
pub(crate) fn breakpoint_menu(menu: PopupMenu, spec: &BreakpointSpec, panel: WeakEntity<DebugPanel>) -> PopupMenu {
    let path = spec.path.clone();
    let line = spec.line;
    let enabled = spec.enabled;
    let mut menu = menu;
    for field in [BreakpointField::Condition, BreakpointField::HitCondition, BreakpointField::LogMessage] {
        let spec = spec.clone();
        let panel = panel.clone();
        let label = match field {
            BreakpointField::Condition => "Edit condition…",
            BreakpointField::HitCondition => "Edit hit count…",
            BreakpointField::LogMessage => "Edit log message…",
        };
        menu = menu.item(PopupMenuItem::new(label).on_click(move |event, window, cx| {
            let anchor = event_anchor(event, window);
            let _ = panel.update(cx, |panel, cx| panel.edit_condition(&spec, field, anchor, window, cx));
        }));
    }
    let toggle_path = path.clone();
    menu.separator()
        .item(
            PopupMenuItem::new(if enabled { "Disable breakpoint" } else { "Enable breakpoint" }).on_click(
                move |_, _, cx| {
                    let path = toggle_path.clone();
                    store(cx).update(cx, |store, cx| store.set_enabled(&path, line, !enabled, cx));
                },
            ),
        )
        .item(PopupMenuItem::new("Remove breakpoint").on_click(move |_, _, cx| {
            let path = path.clone();
            store(cx).update(cx, |store, cx| store.remove_breakpoint(&path, line, cx));
        }))
}

/// Where a menu click happened, in window coordinates (for the editor
/// card that opens from it).
fn event_anchor(_: &ClickEvent, window: &Window) -> Point<Pixels> {
    window.mouse_position()
}

/// The colour a value is drawn in.
pub(crate) fn value_color(kind: ValueKind, t: &Tokens) -> Hsla {
    match kind {
        ValueKind::String => t.syntax.string,
        ValueKind::Number => t.syntax.number,
        ValueKind::Nil => t.accent,
        ValueKind::Bool => t.syntax.keyword,
        ValueKind::Other => t.text_secondary,
    }
}

/// A frame's function without its package path: `GetOrder` for
/// `api.(*Handler).GetOrder`'s top frame is what the frame shows; the rest
/// keep the receiver (`(*ServeMux).ServeHTTP`).
fn short_function(name: &str) -> SharedString {
    // Drop a Go/Java-style package path (`net/http.`, `main.`), keep the
    // receiver and the function; C++ and Rust paths (`::`) stay whole.
    if name.contains("::") || name.contains(' ') {
        return name.to_owned().into();
    }
    let without_dirs = name.rsplit('/').next().unwrap_or(name);
    match without_dirs.split_once('.') {
        Some((package, rest)) if !package.is_empty() && !package.starts_with('(') => rest.to_owned().into(),
        _ => without_dirs.to_owned().into(),
    }
}

impl EventEmitter<PanelEvent> for DebugPanel {}

impl Focusable for DebugPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for DebugPanel {
    fn panel_name(&self) -> &'static str {
        PANEL_NAME
    }

    fn dump(&self, _: &App) -> PanelState {
        PanelState::new(PANEL_NAME)
    }
}

impl Panel for DebugPanel {
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        Some("Debug".into())
    }

    /// The bug tile, "Debug" and the adapter and configuration ("dlv · api").
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let meta = self.meta(cx);
        h_flex()
            .gap(px(8.))
            .child(tile(IconName::Bug, t.accent))
            .child("Debug")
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

    fn dropdown_menu(&mut self, menu: PopupMenu, _: &mut Window, cx: &mut Context<Self>) -> PopupMenu {
        let active = self.store.read(cx).is_active();
        let has_breakpoints = !self.store.read(cx).breakpoints().is_empty();
        let root = self.deps.project.read(cx).root().to_path_buf();
        let workspace = self.deps.workspace.clone();
        let menu = if active {
            menu.menu_with_icon("Stop debugging", IconName::Square, Box::new(StopDebugging))
        } else {
            menu.menu_with_icon("Start debugging", IconName::Play, Box::new(StartDebugging))
        };
        menu.menu_with_icon("Attach to process…", IconName::Unplug, Box::new(AttachToProcess))
            .item(
                PopupMenuItem::new("Edit launch.json")
                    .icon(IconName::FileCog)
                    .on_click(move |_, window, cx| {
                        let path = launch_json(&root, cx);
                        let _ = workspace.update(cx, |workspace, cx| workspace.open_file(path, window, cx));
                    }),
            )
            .separator()
            .menu_with_disabled("Remove all breakpoints", Box::new(RemoveAllBreakpoints), !has_breakpoints)
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        Some(PanelControl::Menu)
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

/// The start of a new `launch.json`: the adapters' type names explained,
/// then its configurations.
const LAUNCH_JSON_HEAD: &str = r#"{
    // F5 debugs the first configuration. "type" picks the adapter:
    // "lldb-dap" or "lldb" (CodeLLDB) for C, C++, Rust, Zig and Swift,
    // "go" (Delve), "debugpy" (Python), "pwa-node" (JavaScript, TypeScript)
    // and "coreclr" (netcoredbg, .NET). Without this file dove debugs what
    // Run runs. ${workspaceFolder}, ${file} and ${env:NAME} are expanded.
    "configurations": [
"#;

/// The project's `.dove/launch.json`, written first (with a configuration
/// for what Run runs) when there is none.
pub(crate) fn launch_json(root: &Path, cx: &App) -> PathBuf {
    let path = root.join(".dove").join("launch.json");
    if !path.exists() {
        let _ = write_launch_json(&path, &configuration_for_run(root, &[], cx));
    }
    path
}

/// Add a configuration for what Run runs, named apart from the others, to
/// the project's `launch.json` (`.dove`'s, else `.vscode`'s; `.dove`'s is
/// written when there is neither): the file and the line its name is on.
pub(crate) fn add_configuration(root: &Path, cx: &App) -> Result<(PathBuf, u32), String> {
    let taken: Vec<String> = dove_dap::launch::load_file(root, None).map(|configs| configs.into_iter().map(|config| config.name).collect()).unwrap_or_default();
    let entry = configuration_for_run(root, &taken, cx);
    let Some(path) = [".dove", ".vscode"].iter().map(|dir| root.join(dir).join("launch.json")).find(|path| path.is_file()) else {
        let path = root.join(".dove").join("launch.json");
        write_launch_json(&path, &entry).map_err(|err| format!("Couldn't write {}: {err}", path.display()))?;
        return Ok((path, LAUNCH_JSON_HEAD.matches('\n').count() as u32 + 2));
    };
    let text = std::fs::read_to_string(&path).map_err(|err| format!("Couldn't read {}: {err}", path.display()))?;
    let (text, line) = dove_dap::launch::add_entry(&text, &entry).ok_or_else(|| format!("{} has no \"configurations\" list to add to", path.display()))?;
    std::fs::write(&path, text).map_err(|err| format!("Couldn't write {}: {err}", path.display()))?;
    Ok((path, line as u32 + 2))
}

fn write_launch_json(path: &Path, entry: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, format!("{LAUNCH_JSON_HEAD}{entry}\n    ]\n}}\n"))
}

/// A `launch.json` configuration for what Run runs (the project's kind
/// picks the adapter and where its program is), else a program named
/// after the folder to fill in; its name is not one of `taken`.
fn configuration_for_run(root: &Path, taken: &[String], cx: &App) -> String {
    let config = crate::panes::build::run_target(cx).and_then(|(project, options, selection)| dove_dap::launch::target_config(&project, &options, &selection).ok());
    let base = config.as_ref().map_or_else(|| root.file_name().map_or_else(|| "app".to_owned(), |name| name.to_string_lossy().into_owned()), |config| config.name.clone());
    let name = (1..).map(|n| if n == 1 { base.clone() } else { format!("{base} {n}") }).find(|name| !taken.contains(name)).unwrap_or_default();
    match config {
        Some(mut config) => {
            config.name = name;
            dove_dap::launch::entry_text(&config, root)
        }
        None => {
            let name = serde_json::Value::String(name).to_string();
            let names: Vec<String> = std::fs::read_dir(root)
                .map(|entries| entries.flatten().map(|entry| entry.file_name().to_string_lossy().into_owned()).collect())
                .unwrap_or_default();
            let (kind, program) = fill_in(&names);
            format!(
                "        {{\n            \"name\": {name},\n            \"type\": \"{kind}\",\n            \"request\": \"launch\",\n            \"program\": \"{program}\",\n            \"args\": [],\n            \"cwd\": \"${{workspaceFolder}}\"\n        }}"
            )
        }
    }
}

/// The debugger and the program to fill in for a project whose program
/// dove can't name, by the files at its top (`names`): Node for a
/// package.json, debugpy for Python, .NET's for a project file, Delve for
/// Go, else lldb-dap.
fn fill_in(names: &[String]) -> (&'static str, &'static str) {
    let has = |name: &str| names.iter().any(|each| each == name);
    let ends = |suffix: &str| names.iter().any(|each| each.ends_with(suffix));
    if has("package.json") {
        ("node", "${workspaceFolder}/index.js")
    } else if has("pyproject.toml") || has("requirements.txt") || has("setup.py") || ends(".py") {
        ("debugpy", "${workspaceFolder}/main.py")
    } else if ends(".csproj") || ends(".fsproj") {
        ("coreclr", "${workspaceFolder}/bin/Debug/")
    } else if has("go.mod") {
        ("go", "${workspaceFolder}")
    } else {
        ("lldb-dap", "${workspaceFolder}/")
    }
}

impl Render for DebugPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let mut rows: Vec<AnyElement> = Vec::new();
        if let Some(state) = self.render_state(&t, cx) {
            rows.push(state);
        }
        self.render_threads(&mut rows, &t, cx);
        self.render_stack(&mut rows, &t, cx);
        self.render_variables(&mut rows, &t, cx);
        self.render_watch(&mut rows, &t, cx);
        self.render_breakpoints(&mut rows, &t, window, cx);
        self.render_exceptions(&mut rows, &t, window, cx);
        v_flex()
            .id("dove-debug")
            .track_focus(&self.focus_handle)
            .size_full()
            .child(
                v_flex()
                    .id("dove-debug-body")
                    .size_full()
                    .overflow_y_scroll()
                    .px(px(8.))
                    .py(px(4.))
                    .gap(px(1.))
                    .font_family(t.ui_font.clone())
                    .children(rows),
            )
            .when_some(self.picker.as_ref(), |this, (picker, _)| {
                this.child(
                    deferred(anchored().snap_to_window_with_margin(px(8.)).child(
                        div().mt(px(8.)).child(picker.clone()),
                    ))
                    .with_priority(1),
                )
            })
            .when_some(self.condition.as_ref(), |this, (editor, _)| this.child(condition::overlay(editor, cx)))
    }
}

#[cfg(test)]
mod tests {
    use super::{fill_in, short_function};

    #[test]
    fn frame_names_drop_package_paths() {
        assert_eq!(short_function("api.(*Handler).GetOrder"), "(*Handler).GetOrder");
        assert_eq!(short_function("net/http.(*ServeMux).ServeHTTP"), "(*ServeMux).ServeHTTP");
        assert_eq!(short_function("main.main"), "main");
        assert_eq!(short_function("render::Queue::submit(Command)"), "render::Queue::submit(Command)");
        assert_eq!(short_function("main"), "main");
    }

    #[test]
    fn a_configuration_to_fill_in_fits_the_project() {
        let names = |list: &[&str]| list.iter().map(|name| (*name).to_owned()).collect::<Vec<_>>();
        assert_eq!(fill_in(&names(&["package.json", "src"])).0, "node");
        assert_eq!(fill_in(&names(&["pyproject.toml"])).0, "debugpy");
        assert_eq!(fill_in(&names(&["App.csproj"])).0, "coreclr");
        assert_eq!(fill_in(&names(&["Makefile", "main.c"])), ("lldb-dap", "${workspaceFolder}/"));
    }
}
