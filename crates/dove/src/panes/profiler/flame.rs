//! The profile pane (frame 12720's top island): the header's view switch
//! (Icicle, Flame, Top, Diff) and Record again, the CPU timeline (drag to
//! narrow everything to a time range), and the flame graph: click a bar for
//! its numbers and actions, double-click to zoom, Esc to zoom out.
//!
//! Before there is a profile the pane offers what can be profiled, and it
//! shows installs, builds and recordings as they run: on Windows, while
//! Windows asks the user to approve samply's ETW helper, it says so.

use std::{
    cell::Cell,
    collections::HashSet,
    hash::{DefaultHasher, Hash as _, Hasher as _},
    ops::Range,
    path::PathBuf,
    rc::Rc,
    time::Duration,
};

use dove_profile::{
    Profile,
    analysis::{self, ROOT},
    record::Backend,
    sys,
    tools::Tool,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _,
    dock::{BasePanel, Panel, PanelControl, PanelEvent, PanelState},
    h_flex,
    input::{Input, InputEvent, InputState},
    menu::{PopupMenu, PopupMenuItem},
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Loaded, Mode, Phase, Profiler, Request, View, store};
use crate::{
    chrome::flight_bar::bounds_probe,
    motion,
    panes::{PaneDeps, SELECT_EASE, build, ease, ease_id, mix, problems::tile},
    theme::{Tokens, tokens},
};

pub const PANEL_NAME: &str = "dove.profile";

/// A flame graph row, and the bar in it.
const ROW: f32 = 26.;
const BAR: f32 = 24.;
/// The graph's side padding.
const PAD: f32 = 16.;
const TIMELINE: f32 = 26.;
/// Bars narrower than this are left out.
const MIN_BAR: f32 = 2.;
/// Bars narrower than this get no label.
const MIN_LABEL: f32 = 26.;
/// Bars are drawn at 90%; hovered, opaque.
const BAR_OPACITY: f32 = 0.9;
const POPOVER_WIDTH: f32 = 360.;
/// How long a zoom glides.
const ZOOM_EASE: Duration = Duration::from_millis(240);
const SWEEP_WIDTH: f32 = 60.;
const SWEEP_PERIOD: Duration = Duration::from_millis(1200);
const PICKER_ROW: f32 = 28.;
/// The recorder output a failure shows (the newest lines).
const OUTPUT_LINES: usize = 40;

type BoundsSlot = Rc<Cell<Option<Bounds<Pixels>>>>;

/// The bar whose numbers are showing.
struct Popover {
    node: u32,
    position: Point<Pixels>,
}

pub struct ProfilePanel {
    deps: PaneDeps,
    store: Entity<Profiler>,
    focus_handle: FocusHandle,
    graph: BoundsSlot,
    timeline: BoundsSlot,
    /// A range being dragged on the timeline, as fractions.
    drag: Option<(f32, f32)>,
    popover: Option<Popover>,
    search: Entity<InputState>,
    searching: bool,
    filter: Entity<InputState>,
    endpoint: Entity<InputState>,
    processes: Option<Rc<[sys::Process]>>,
    processes_task: Option<Task<()>>,
    picker_scroll: UniformListScrollHandle,
    /// The Top view's open nodes, for the tree they were opened in.
    expanded: HashSet<u32>,
    expanded_for: usize,
    top_scroll: UniformListScrollHandle,
    /// A failure's recorder output is unfolded (folded for each new one).
    output_open: bool,
    output_scroll: ScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl ProfilePanel {
    pub fn new(deps: PaneDeps, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let store = store(cx);
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Find a function…"));
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter processes…"));
        let endpoint = cx.new(|cx| InputState::new(window, cx).placeholder(":6060, host:port or a pprof URL"));
        let subscriptions = vec![
            cx.observe(&store, |this, store, cx| {
                if matches!(store.read(cx).phase, Phase::Picking) {
                    if this.processes.is_none() && this.processes_task.is_none() {
                        this.load_processes(cx);
                    }
                } else {
                    this.processes = None;
                }
                if !matches!(store.read(cx).phase, Phase::Failed { .. }) {
                    this.output_open = false;
                }
                cx.notify();
            }),
            cx.subscribe(&search, |this, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let text = input.read(cx).value().to_string();
                    this.store.update(cx, |store, cx| store.set_search(text, cx));
                }
            }),
            cx.subscribe(&filter, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
            cx.subscribe(&endpoint, |this, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    let endpoint = input.read(cx).value().trim().to_string();
                    if !endpoint.is_empty() {
                        this.request(Request::Pprof { endpoint }, cx);
                    }
                }
            }),
        ];
        Self {
            deps,
            store,
            focus_handle: cx.focus_handle(),
            graph: Rc::new(Cell::new(None)),
            timeline: Rc::new(Cell::new(None)),
            drag: None,
            popover: None,
            search,
            searching: false,
            filter,
            endpoint,
            processes: None,
            processes_task: None,
            picker_scroll: UniformListScrollHandle::new(),
            expanded: HashSet::new(),
            expanded_for: 0,
            top_scroll: UniformListScrollHandle::new(),
            output_open: false,
            output_scroll: ScrollHandle::new(),
            _subscriptions: subscriptions,
        }
    }

    fn root(&self, cx: &App) -> PathBuf {
        self.deps.project.read(cx).root().to_path_buf()
    }

    fn request(&mut self, request: Request, cx: &mut Context<Self>) {
        let root = self.root(cx);
        self.popover = None;
        self.store.update(cx, |store, cx| store.request(root, request, cx));
    }

    fn load_processes(&mut self, cx: &mut Context<Self>) {
        let list = cx.background_executor().spawn(async { sys::processes() });
        self.processes_task = Some(cx.spawn(async move |this, cx| {
            let list = list.await;
            let _ = this.update(cx, |this, cx| {
                this.processes = Some(list.into());
                this.processes_task = None;
                cx.notify();
            });
        }));
    }

    fn open_profile_file(&mut self, compare: bool, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(if compare { "Compare".into() } else { "Open profile".into() }),
        });
        let store = self.store.clone();
        cx.spawn(async move |_, cx| {
            if let Ok(Ok(Some(paths))) = picked.await
                && let Some(path) = paths.into_iter().next()
            {
                store.update(cx, |store, cx| {
                    if compare {
                        store.compare_with(path, cx);
                    } else {
                        store.cancel(cx);
                        store.load(path, None, cx);
                    }
                });
            }
        })
        .detach();
    }

    fn toggle_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.searching = !self.searching;
        if self.searching {
            self.search.update(cx, |input, cx| input.focus(window, cx));
        } else {
            self.search.update(cx, |input, cx| input.set_value("", window, cx));
            self.store.update(cx, |store, cx| store.set_search(String::new(), cx));
            self.focus_handle.focus(window, cx);
        }
        cx.notify();
    }

    /// Esc: close the popover, the search, the focused frame or the time
    /// range, the first that is open. False when none was (the view's Esc
    /// back to Code then takes it).
    fn escape(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.popover.take().is_some() {
            cx.notify();
        } else if self.searching {
            self.toggle_search(window, cx);
        } else if !self.store.read(cx).focus.is_empty() {
            self.store.update(cx, |store, cx| {
                store.focus.clear();
                cx.notify();
            });
        } else if self.store.read(cx).range.is_some() {
            self.store.update(cx, |store, cx| store.set_range(None, cx));
        } else {
            return false;
        }
        true
    }

    /// Open `func`'s source at its hottest line.
    fn open_source(&mut self, func: u32, window: &mut Window, cx: &mut Context<Self>) {
        let Some((path, line)) = source_location(self.store.read(cx), func) else {
            return;
        };
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.open_file_at(path, line, 0, window, cx));
        });
    }

    /// Ask the default agent why `func` is hot, with the numbers.
    fn ask_agent(&mut self, func: u32, window: &mut Window, cx: &mut Context<Self>) {
        let Some(prompt) = agent_prompt(self.store.read(cx), func) else {
            return;
        };
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.ask_agent(prompt, window, cx));
        });
    }

    // Header.

    fn header_button(id: &'static str, t: &Tokens) -> Stateful<Div> {
        h_flex()
            .id(id)
            .flex_none()
            .gap(px(6.))
            .px(px(10.))
            .py(px(4.))
            .rounded(px(8.))
            .bg(t.raised_bg)
            .cursor_pointer()
            .font_weight(FontWeight::NORMAL)
            .text_size(px(12.))
            .text_color(t.text)
            .hover(|style| style.bg(t.hover_bg))
    }

    /// The view switch: the selected segment's tint eases across.
    fn render_modes(&self, mode: Mode, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let id = cx.entity_id().as_u64();
        h_flex()
            .flex_none()
            .gap(px(2.))
            .p(px(2.))
            .rounded(px(8.))
            .bg(t.well_bg)
            .children(Mode::ALL.into_iter().enumerate().map(|(ix, option)| {
                let on = ease(
                    ease_id("profile-mode", id * 8 + ix as u64),
                    if option == mode { 1. } else { 0. },
                    SELECT_EASE,
                    window,
                    cx,
                );
                let store = self.store.clone();
                div()
                    .id(("profile-mode", ix))
                    .px(px(10.))
                    .py(px(3.))
                    .rounded(px(6.))
                    .bg(t.hover_bg.opacity(on))
                    .text_size(px(12.))
                    .font_weight(FontWeight::NORMAL)
                    .text_color(mix(t.text_muted, t.text, on))
                    .cursor_pointer()
                    .hover(|style| style.text_color(t.text_secondary))
                    .child(option.label())
                    .on_click(move |_, _, cx| store.update(cx, |store, cx| store.set_mode(option, cx)))
            }))
    }

    // Body states.

    /// An indeterminate progress sweep (a still bar without motion).
    fn sweep(&self, fraction: Option<f32>, width: f32, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let id = cx.entity_id().as_u64();
        let bar = div()
            .relative()
            .flex_none()
            .w(px(width))
            .h(px(6.))
            .rounded(px(3.))
            .bg(t.border)
            .overflow_hidden();
        match fraction {
            Some(fraction) => {
                let fill = ease(ease_id("profile-progress", id), fraction, SELECT_EASE, window, cx);
                bar.child(
                    div()
                        .absolute()
                        .left_0()
                        .top_0()
                        .h_full()
                        .w(px(width * fill))
                        .rounded(px(3.))
                        .bg(t.accent),
                )
            }
            None if cx.reduce_motion() => bar.child(div().absolute().inset_0().bg(t.accent.opacity(0.35))),
            None => bar.child(
                div()
                    .absolute()
                    .top_0()
                    .h_full()
                    .w(px(SWEEP_WIDTH))
                    .rounded(px(3.))
                    .bg(t.accent)
                    .with_animation(
                        ElementId::NamedInteger("profile-sweep".into(), id),
                        Animation::new(motion::duration(SWEEP_PERIOD, cx).max(SWEEP_PERIOD / 2))
                            .repeat()
                            .with_easing(ease_in_out),
                        move |sweep, p| sweep.left(px(-SWEEP_WIDTH + (width + SWEEP_WIDTH) * p)),
                    ),
            ),
        }
    }

    fn action(id: &'static str, label: impl Into<SharedString>, primary: bool, t: &Tokens) -> Stateful<Div> {
        div()
            .id(id)
            .flex_none()
            .px(px(12.))
            .py(px(5.))
            .rounded(px(8.))
            .when(primary, |this| this.bg(t.accent_tint).text_color(t.accent))
            .when(!primary, |this| this.border_1().border_color(t.border_strong).text_color(t.text_secondary))
            .text_size(px(12.))
            .cursor_pointer()
            .hover(|style| style.bg(t.hover_bg).text_color(t.text))
            .child(label.into())
    }

    /// What can be profiled.
    fn render_idle(&self, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let name = self.deps.project.read(cx).name();
        let run_label = build::run_labels(cx)
            .map(|labels| format!("Profile {}", labels.target))
            .unwrap_or_else(|| "Profile the run configuration".into());
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap(px(8.))
            .p(px(16.))
            .child(tile(IconName::Flame, t.accent))
            .child(div().text_size(t.row_size).text_color(t.text_secondary).child(format!("Profile {name}")))
            .child(
                div()
                    .max_w(px(460.))
                    .text_center()
                    .text_size(px(12.))
                    .text_color(t.text_muted)
                    .child(
                        "CPU samples from samply for native code in any language, py-spy for Python, \
                         dotnet-trace for .NET and Go's own profiler, installed when first needed.",
                    ),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .justify_center()
                    .gap(px(6.))
                    .pt(px(4.))
                    .child(
                        Self::action("profile-run", run_label, true, &t)
                            .on_click(cx.listener(|this, _, _, cx| this.request(Request::Run, cx))),
                    )
                    .child(Self::action("profile-tests", "Profile tests", false, &t).on_click(cx.listener(
                        |this, _, _, cx| {
                            let dir = this.root(cx);
                            this.request(Request::Tests { dir }, cx);
                        },
                    )))
                    .child(
                        Self::action("profile-attach", "Attach to process…", false, &t).on_click(cx.listener(
                            |this, _, _, cx| {
                                let root = this.root(cx);
                                super::pick_process(root, cx);
                            },
                        )),
                    )
                    .child(
                        Self::action("profile-open", "Open profile…", false, &t)
                            .on_click(cx.listener(|this, _, _, cx| this.open_profile_file(false, cx))),
                    ),
            )
    }

    /// A status card: what is happening, progress, the latest output and
    /// buttons.
    fn render_status(
        &self,
        icon: IconName,
        color: Hsla,
        title: SharedString,
        detail: Option<SharedString>,
        progress: Option<Div>,
        actions: Vec<Stateful<Div>>,
        cx: &mut Context<Self>,
    ) -> Div {
        let t = tokens(cx);
        let lines: Vec<SharedString> = self.store.read(cx).lines.iter().rev().take(8).rev().cloned().collect();
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap(px(10.))
            .p(px(16.))
            .child(
                h_flex()
                    .gap(px(10.))
                    .child(tile(icon, color))
                    .child(div().text_size(t.row_size).text_color(t.text).child(title)),
            )
            .children(progress)
            .children(detail.map(|detail| {
                div()
                    .max_w(px(560.))
                    .text_center()
                    .text_size(px(12.))
                    .line_height(px(18.))
                    .text_color(t.text_secondary)
                    .whitespace_normal()
                    .child(detail)
            }))
            .when(!lines.is_empty(), |this| {
                this.child(
                    v_flex()
                        .w_full()
                        .max_w(px(720.))
                        .p(px(8.))
                        .rounded(px(8.))
                        .bg(t.well_bg)
                        .font_family(t.mono_font.clone())
                        .text_size(px(11.5))
                        .text_color(t.text_muted)
                        .children(lines.into_iter().map(|line| div().truncate().child(line))),
                )
            })
            .child(h_flex().gap(px(6.)).children(actions))
    }

    fn render_phase(&mut self, phase: Phase, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        match phase {
            Phase::Idle => self.render_idle(cx).into_any_element(),
            Phase::Picking => self.render_picker(cx).into_any_element(),
            Phase::Installing { tool, fraction, line } => {
                let progress = self.sweep(fraction, 260., window, cx);
                let cancel = Self::action("profile-cancel", "Cancel", false, &t)
                    .on_click(cx.listener(|this, _, _, cx| this.store.update(cx, |store, cx| store.cancel(cx))));
                self.render_status(
                    IconName::Download,
                    t.accent,
                    format!("Installing {}", tool.name()).into(),
                    Some(line),
                    Some(progress),
                    vec![cancel],
                    cx,
                )
                .into_any_element()
            }
            Phase::Building { label } => {
                let progress = self.sweep(None, 260., window, cx);
                let cancel = Self::action("profile-cancel", "Cancel", false, &t)
                    .on_click(cx.listener(|this, _, _, cx| this.store.update(cx, |store, cx| store.cancel(cx))));
                self.render_status(IconName::Hammer, t.accent, label, None, Some(progress), vec![cancel], cx)
                    .into_any_element()
            }
            Phase::Recording {
                label,
                backend,
                started,
                awaiting_approval,
                processing,
                until_stopped,
            } => self.render_recording(label, backend, started, awaiting_approval, processing, until_stopped, window, cx),
            Phase::Loading { path } => {
                let progress = self.sweep(None, 260., window, cx);
                let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
                self.render_status(
                    IconName::Flame,
                    t.accent,
                    format!("Reading {name}").into(),
                    Some("Symbolicating and resolving source lines…".into()),
                    Some(progress),
                    Vec::new(),
                    cx,
                )
                .into_any_element()
            }
            Phase::Failed {
                title,
                guidance,
                permission,
                missing,
                help,
            } => self.render_failed(title, guidance, permission, missing, help, cx),
            Phase::Ready => self.render_profile(window, cx),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_recording(
        &mut self,
        label: SharedString,
        backend: Backend,
        started: std::time::Instant,
        awaiting_approval: bool,
        processing: bool,
        until_stopped: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let cancel = Self::action("profile-cancel", "Cancel", false, &t)
            .on_click(cx.listener(|this, _, _, cx| this.store.update(cx, |store, cx| store.cancel(cx))));
        if awaiting_approval {
            return self
                .render_status(
                    IconName::ShieldAlert,
                    t.warning,
                    "Waiting for administrator approval".into(),
                    Some(
                        "Windows samples CPUs through ETW, which only administrators can start. Choose Yes \
                         when Windows asks whether samply may make changes; recording starts right after. \
                         Declining stops here and says how to record instead. To record without being asked, \
                         turn on Settings › General › Run Dove as administrator."
                            .into(),
                    ),
                    Some(self.sweep(None, 260., window, cx)),
                    vec![cancel],
                    cx,
                )
                .into_any_element();
        }
        if processing {
            return self
                .render_status(
                    IconName::Flame,
                    t.accent,
                    format!("Processing the recording of {label}").into(),
                    Some(format!("{} is writing and symbolicating the profile.", backend.label()).into()),
                    Some(self.sweep(None, 260., window, cx)),
                    vec![cancel],
                    cx,
                )
                .into_any_element();
        }
        // Tick the elapsed time.
        window.request_animation_frame();
        let elapsed = started.elapsed().as_secs_f64();
        let stop = Self::action("profile-stop", "Stop and keep", true, &t)
            .on_click(cx.listener(|this, _, _, cx| this.store.update(cx, |store, cx| store.stop(cx))));
        let id = cx.entity_id().as_u64();
        let dot = div().size(px(8.)).rounded_full().bg(t.danger);
        let dot = if cx.reduce_motion() {
            dot.into_any_element()
        } else {
            dot.with_animation(
                ElementId::NamedInteger("profile-rec-dot".into(), id),
                Animation::new(Duration::from_millis(1400)).repeat().with_easing(ease_in_out),
                |dot, p| dot.opacity(0.35 + 0.65 * (1. - (2. * p - 1.).abs())),
            )
            .into_any_element()
        };
        let detail: SharedString = if until_stopped {
            format!("{} records until you stop it.", backend.label()).into()
        } else {
            format!("{} records until the program exits, or until you stop it.", backend.label()).into()
        };
        let lines: Vec<SharedString> = self.store.read(cx).lines.iter().rev().take(10).rev().cloned().collect();
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap(px(10.))
            .p(px(16.))
            .child(
                h_flex()
                    .gap(px(10.))
                    .child(dot)
                    .child(div().text_size(t.row_size).text_color(t.text).child(format!("Recording {label}")))
                    .child(
                        div()
                            .font_family(t.mono_font.clone())
                            .text_size(px(12.))
                            .text_color(t.text_muted)
                            .child(format!("{elapsed:.1} s")),
                    ),
            )
            .child(div().text_size(px(12.)).text_color(t.text_secondary).child(detail))
            .when(!lines.is_empty(), |this| {
                this.child(
                    v_flex()
                        .w_full()
                        .max_w(px(720.))
                        .p(px(8.))
                        .rounded(px(8.))
                        .bg(t.well_bg)
                        .font_family(t.mono_font.clone())
                        .text_size(px(11.5))
                        .text_color(t.text_muted)
                        .children(lines.into_iter().map(|line| div().truncate().child(line))),
                )
            })
            .child(h_flex().gap(px(6.)).child(stop).child(cancel))
            .into_any_element()
    }

    /// A failure: what happened in a few words, a sentence on what to do,
    /// the ways on, and the recorder's output folded beneath.
    fn render_failed(
        &mut self,
        title: SharedString,
        guidance: SharedString,
        permission: bool,
        missing: Option<Tool>,
        help: Option<(&'static str, &'static str)>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let store = self.store.read(cx);
        let can_retry = store.can_record_again();
        let lines: Vec<SharedString> = store.lines.iter().cloned().collect();
        let mut actions = Vec::new();
        if can_retry {
            actions.push(
                Self::action("profile-retry", "Record again", true, &t)
                    .on_click(cx.listener(|this, _, _, cx| this.store.update(cx, |store, cx| store.record_again(cx)))),
            );
        }
        if let Some((label, url)) = help {
            actions.push(Self::action("profile-help", label, false, &t).on_click(move |_, _, cx| cx.open_url(url)));
        }
        if let Some(tool) = missing {
            let url = match tool {
                Tool::Go => "https://go.dev/dl/",
                Tool::PySpy => "https://github.com/benfred/py-spy#installation",
                Tool::DotnetTrace => "https://learn.microsoft.com/dotnet/core/diagnostics/dotnet-trace",
                Tool::Samply => "https://github.com/mstange/samply#installation",
                Tool::Xperf => "https://learn.microsoft.com/windows-hardware/test/wpt/",
            };
            actions.push(
                Self::action("profile-install-help", format!("How to install {}", tool.name()), false, &t)
                    .on_click(move |_, _, cx| cx.open_url(url)),
            );
        }
        actions.push(
            Self::action("profile-back", "Back", false, &t)
                .on_click(cx.listener(|this, _, _, cx| this.store.update(cx, |store, cx| store.dismiss(cx)))),
        );
        let (icon, color) = if permission {
            (IconName::ShieldAlert, t.warning)
        } else {
            (IconName::CircleX, t.danger)
        };
        let output = (!lines.is_empty()).then(|| self.render_output(&lines, &t, cx));
        // Centred; in a short pane the output box gives up its height first.
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .p(px(16.))
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(560.))
                    .max_h_full()
                    .min_h_0()
                    .items_start()
                    .gap(px(10.))
                    .child(
                        h_flex()
                            .flex_none()
                            .gap(px(10.))
                            .child(tile(icon, color))
                            .child(div().text_size(t.row_size).text_color(t.text).child(title)),
                    )
                    .child(
                        div()
                            .flex_none()
                            .w_full()
                            .text_size(px(12.))
                            .line_height(px(18.))
                            .text_color(t.text_secondary)
                            .whitespace_normal()
                            .child(guidance),
                    )
                    .child(h_flex().flex_none().flex_wrap().gap(px(6.)).children(actions))
                    .children(output),
            )
            .into_any_element()
    }

    /// "Recorder output": folded by default; unfolded, its newest
    /// [`OUTPUT_LINES`] lines in a scrolling box. Copy takes all of it.
    fn render_output(&self, lines: &[SharedString], t: &Tokens, cx: &mut Context<Self>) -> Div {
        let open = self.output_open;
        let shown = &lines[lines.len().saturating_sub(OUTPUT_LINES)..];
        let count = if shown.len() < lines.len() {
            format!("last {} of {} lines", shown.len(), lines.len())
        } else if lines.len() == 1 {
            "1 line".to_owned()
        } else {
            format!("{} lines", lines.len())
        };
        let all = lines.iter().map(|line| line.as_ref()).collect::<Vec<_>>().join("\n");
        let (muted, hover, hover_bg) = (t.text_muted, t.text, t.hover_bg);
        let copy = h_flex()
            .id("profile-output-copy")
            .flex_none()
            .gap(px(4.))
            .px(px(6.))
            .h(px(22.))
            .rounded(px(5.))
            .text_size(px(11.5))
            .text_color(muted)
            .cursor_pointer()
            .hover(move |style| style.bg(hover_bg).text_color(hover))
            .child(Icon::new(IconName::Copy).size(px(12.)))
            .child("Copy")
            .tooltip(|window, cx| Tooltip::new("Copy the recorder output").build(window, cx))
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                cx.write_to_clipboard(ClipboardItem::new_string(all.clone()));
            });
        let header = h_flex()
            .id("profile-output-toggle")
            .w_full()
            .h(px(30.))
            .pl(px(8.))
            .pr(px(4.))
            .gap(px(6.))
            .items_center()
            .cursor_pointer()
            .child(
                Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight })
                    .size(px(12.))
                    .text_color(t.text_muted),
            )
            .child(div().text_size(px(12.)).text_color(t.text_secondary).child("Recorder output"))
            .child(div().text_size(px(11.5)).text_color(t.text_muted).child(count))
            .child(div().flex_1())
            .child(copy)
            .on_click(cx.listener(|this, _, _, cx| {
                this.output_open = !this.output_open;
                if this.output_open {
                    this.output_scroll.scroll_to_bottom();
                }
                cx.notify();
            }));
        let body = open.then(|| {
            div()
                .id("profile-output")
                .w_full()
                .min_h_0()
                .max_h(px(220.))
                .overflow_scroll()
                .track_scroll(&self.output_scroll)
                .border_t_1()
                .border_color(t.border)
                .px(px(10.))
                .py(px(8.))
                .font_family(t.mono_font.clone())
                .text_size(px(11.5))
                .line_height(px(17.))
                .text_color(t.text_muted)
                .children(shown.iter().cloned().map(|line| div().whitespace_nowrap().child(line)))
        });
        v_flex()
            .w_full()
            .min_h_0()
            .rounded(px(8.))
            .bg(t.well_bg)
            .child(header.flex_none())
            .children(body)
    }

    /// The process picker, and a Go service's pprof endpoint.
    fn render_picker(&mut self, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let query = self.filter.read(cx).value().to_lowercase();
        let rows: Rc<[sys::Process]> = match &self.processes {
            Some(list) => list
                .iter()
                .filter(|process| {
                    query.is_empty() || process.name.to_lowercase().contains(&query) || process.pid.to_string().contains(&query)
                })
                .cloned()
                .collect(),
            None => Rc::from([]),
        };
        let count = rows.len();
        let loading = self.processes.is_none();
        let field = |input: &Entity<InputState>, icon: IconName| {
            h_flex()
                .flex_none()
                .gap(px(8.))
                .h(px(30.))
                .px(px(10.))
                .rounded(px(8.))
                .bg(t.well_bg)
                .border_1()
                .border_color(t.border)
                .child(Icon::new(icon).size(px(14.)).text_color(t.text_muted))
                .child(div().flex_1().min_w_0().child(Input::new(input).small().appearance(false).cleanable(true)))
        };
        v_flex()
            .size_full()
            .gap(px(8.))
            .px(px(PAD))
            .py(px(10.))
            .child(
                h_flex()
                    .gap(px(8.))
                    .child(div().flex_1().child(field(&self.filter, IconName::Search)))
                    .child(
                        Self::action("profile-picker-back", "Back", false, &t)
                            .on_click(cx.listener(|this, _, _, cx| this.store.update(cx, |store, cx| store.dismiss(cx)))),
                    ),
            )
            .child(
                h_flex()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(12.))
                            .text_color(t.text_muted)
                            .child("Go service (net/http/pprof)"),
                    )
                    .child(div().flex_1().child(field(&self.endpoint, IconName::Plug)))
                    .child(
                        Self::action("profile-pprof", format!("Record {} s", super::PPROF_SECONDS), false, &t).on_click(
                            cx.listener(|this, _, _, cx| {
                                let endpoint = this.endpoint.read(cx).value().trim().to_string();
                                if !endpoint.is_empty() {
                                    this.request(Request::Pprof { endpoint }, cx);
                                }
                            }),
                        ),
                    ),
            )
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(t.text_muted)
                    .child(if loading {
                        SharedString::new_static("Listing processes…")
                    } else {
                        format!("{count} processes · samply attaches to native code; Python processes use py-spy").into()
                    }),
            )
            .child(
                uniform_list(
                    "profile-processes",
                    count,
                    cx.processor(move |this, range: Range<usize>, _, cx| {
                        range.map(|ix| this.render_process(&rows[ix], ix, cx)).collect::<Vec<_>>()
                    }),
                )
                .flex_1()
                .track_scroll(&self.picker_scroll),
            )
    }

    fn render_process(&self, process: &sys::Process, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let pid = process.pid;
        let name = process.name.clone();
        let memory = process
            .memory_kb
            .map(|kb| if kb >= 1024 * 1024 { format!("{:.1} GB", kb as f64 / 1048576.) } else { format!("{} MB", kb / 1024) });
        h_flex()
            .id(("profile-process", ix))
            .h(px(PICKER_ROW))
            .px(px(10.))
            .gap(px(10.))
            .rounded(px(6.))
            .cursor_pointer()
            .hover(|style| style.bg(t.hover_bg))
            .child(
                div()
                    .w(px(64.))
                    .flex_none()
                    .font_family(t.mono_font.clone())
                    .text_size(px(11.5))
                    .text_color(t.text_muted)
                    .child(pid.to_string()),
            )
            .child(div().flex_1().min_w_0().truncate().text_size(px(12.5)).text_color(t.text).child(name.clone()))
            .children(memory.map(|memory| {
                div()
                    .flex_none()
                    .font_family(t.mono_font.clone())
                    .text_size(px(11.5))
                    .text_color(t.text_muted)
                    .child(memory)
            }))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.request(Request::Attach { pid, name: name.clone() }, cx);
            }))
            .into_any_element()
    }

    // The profile.

    fn render_profile(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let store = self.store.read(cx);
        let (Some(loaded), Some(view)) = (store.loaded.clone(), store.view.clone()) else {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .child(self.sweep(None, 200., window, cx))
                .into_any_element();
        };
        let mode = store.mode;
        let t = tokens(cx);
        let search_row = self.searching.then(|| {
            let matched = view.matched;
            let total = view.weights.total;
            let count = view.matches.iter().filter(|matched| **matched).count();
            h_flex()
                .flex_none()
                .mx(px(PAD))
                .mb(px(6.))
                .h(px(28.))
                .px(px(10.))
                .gap(px(8.))
                .rounded(px(8.))
                .bg(t.well_bg)
                .border_1()
                .border_color(t.border)
                .child(Icon::new(IconName::Search).size(px(14.)).text_color(t.text_muted))
                .child(div().flex_1().min_w_0().child(Input::new(&self.search).small().appearance(false)))
                .when(!store.search.trim().is_empty(), |this| {
                    this.child(
                        div()
                            .flex_none()
                            .text_size(px(11.5))
                            .text_color(t.text_muted)
                            .child(format!(
                                "{count} functions · {} of samples",
                                analysis::format_percent(if total > 0. { matched / total } else { 0. })
                            )),
                    )
                })
        });
        let body = match mode {
            Mode::Top => self.render_top(&loaded, &view, cx).into_any_element(),
            Mode::Diff if view.diff.is_none() => self.render_no_baseline(cx).into_any_element(),
            _ => self.render_graph(&loaded, &view, mode, window, cx).into_any_element(),
        };
        v_flex()
            .size_full()
            .pt(px(2.))
            .child(self.render_timeline(&loaded, window, cx))
            .children(search_row)
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    fn render_no_baseline(&self, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap(px(8.))
            .child(tile(IconName::GitCompare, t.accent))
            .child(div().text_size(t.row_size).text_color(t.text_secondary).child("Nothing to compare with yet"))
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(t.text_muted)
                    .child("Record again to compare with this run, or pick another profile."),
            )
            .child(
                h_flex()
                    .gap(px(6.))
                    .when(self.store.read(cx).can_record_again(), |this| {
                        this.child(
                            Self::action("profile-diff-again", "Record again", true, &t).on_click(cx.listener(
                                |this, _, _, cx| this.store.update(cx, |store, cx| store.record_again(cx)),
                            )),
                        )
                    })
                    .child(
                        Self::action("profile-diff-open", "Compare with a profile…", false, &t)
                            .on_click(cx.listener(|this, _, _, cx| this.open_profile_file(true, cx))),
                    ),
            )
    }

    /// The CPU line over the recording, the selected range on it.
    fn render_timeline(&mut self, loaded: &Rc<Loaded>, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let id = cx.entity_id().as_u64();
        let row = div().flex_none().mx(px(PAD)).h(px(TIMELINE)).mb(px(6.)).relative();
        if loaded.timeline.is_empty() {
            return row.flex().items_center().child(
                div()
                    .text_size(px(11.5))
                    .text_color(t.text_muted)
                    .child(format!("{} profiles carry no sample times: no timeline", source_label(&loaded.profile))),
            ).into_any_element();
        }
        let duration = loaded.profile.duration;
        let range = self.store.read(cx).range;
        // The selection in view: the one being dragged, else the store's.
        let (sel_x, sel_w, shown) = match (self.drag, range) {
            (Some((a, b)), _) => (a.min(b), (a - b).abs(), 1.),
            (None, Some((start, end))) if duration > 0. => {
                ((start / duration) as f32, ((end - start) / duration) as f32, 1.)
            }
            _ => (0., 1., 0.),
        };
        let sel_x = ease(ease_id("profile-sel-x", id), sel_x, SELECT_EASE, window, cx);
        let sel_w = ease(ease_id("profile-sel-w", id), sel_w, SELECT_EASE, window, cx);
        let shown = ease(ease_id("profile-sel-shown", id), shown, SELECT_EASE, window, cx);
        let points = loaded.timeline.clone();
        let stroke = t.text_secondary;
        let line = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                if points.len() < 2 {
                    return;
                }
                let mut path = PathBuilder::stroke(px(1.5));
                let w = f32::from(bounds.size.width);
                let h = f32::from(bounds.size.height);
                let top = f32::from(bounds.origin.y) + 5.6;
                let span = h - 5.6 - 6.4;
                for (ix, value) in points.iter().enumerate() {
                    let x = f32::from(bounds.origin.x) + w * ix as f32 / (points.len() - 1) as f32;
                    let y = top + span * (1. - value.clamp(0., 1.));
                    if ix == 0 {
                        path.move_to(point(px(x), px(y)));
                    } else {
                        path.line_to(point(px(x), px(y)));
                    }
                }
                if let Ok(path) = path.build() {
                    window.paint_path(path, stroke);
                }
            },
        )
        .absolute()
        .inset_0();
        let slot = self.timeline.clone();
        let fraction_at = move |position: Point<Pixels>| -> Option<f32> {
            let bounds = slot.get()?;
            let w = f32::from(bounds.size.width);
            (w > 0.).then(|| (f32::from(position.x - bounds.origin.x) / w).clamp(0., 1.))
        };
        let down = fraction_at.clone();
        let moved = fraction_at.clone();
        row.id("profile-timeline")
            .cursor(CursorStyle::Crosshair)
            .child(bounds_probe(self.timeline.clone()))
            .when(shown > 0.01, |this| {
                this.child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(relative(sel_x))
                        .w(relative(sel_w))
                        .rounded(px(4.))
                        .bg(t.accent.opacity(0.12 * shown))
                        .border_1()
                        .border_color(t.accent.opacity(0.4 * shown)),
                )
            })
            .child(line)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    if let Some(at) = down(event.position) {
                        this.drag = Some((at, at));
                        cx.notify();
                    }
                }),
            )
            .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                if event.pressed_button == Some(MouseButton::Left)
                    && let (Some((start, _)), Some(at)) = (this.drag, moved(event.position))
                {
                    this.drag = Some((start, at));
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseUpEvent, _, cx| {
                    let Some((a, b)) = this.drag.take() else {
                        return;
                    };
                    // A click (no drag) clears the range.
                    let range = ((a - b).abs() > 0.004)
                        .then(|| (f64::from(a.min(b)) * duration, f64::from(a.max(b)) * duration));
                    this.popover = None;
                    this.store.update(cx, |store, cx| store.set_range(range, cx));
                    cx.notify();
                }),
            )
            .tooltip(|window, cx| Tooltip::new("Drag to look at a stretch of time; click to see it all").build(window, cx))
            .into_any_element()
    }

    /// The icicle (root on top), the flame (root at the bottom) or the diff.
    fn render_graph(
        &mut self,
        loaded: &Rc<Loaded>,
        view: &Rc<View>,
        mode: Mode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let t = tokens(cx);
        let id = cx.entity_id().as_u64();
        let store = self.store.read(cx);
        let focus = store.focus_node();
        let selected = store.selected;
        let searching = !store.search.trim().is_empty();
        let tree = &view.tree;
        let width = self.graph.get().map_or(0., |bounds| f32::from(bounds.size.width) - 2. * PAD).max(0.);
        let bars = if width > 0. {
            analysis::flame_bars(tree, focus, f64::from(MIN_BAR / width))
        } else {
            Vec::new()
        };
        let depth = bars.iter().map(|bar| bar.depth).max().unwrap_or(0);
        // The zoom glides: the view of the unzoomed graph eases to the focus.
        let (fx, fw) = tree.span(focus);
        let vx = ease(ease_id("profile-view-x", id), fx as f32, ZOOM_EASE, window, cx) as f64;
        let vw = (ease(ease_id("profile-view-w", id), fw as f32, ZOOM_EASE, window, cx) as f64).max(1e-9);
        let focus_depth = tree.nodes[focus as usize].depth;
        let hot = view.stats.first().map(|stat| stat.func);
        let profile = loaded.profile.clone();
        let diff_scale = view.diff.as_ref().map(|diff| diff.values().fold(0f64, |max, delta| max.max(delta.abs())));
        let total = tree.total();

        let mut children = Vec::with_capacity(bars.len());
        for bar in &bars {
            let node = &tree.nodes[bar.node as usize];
            let (x, w) = if bar.depth <= focus_depth {
                (0., 1.)
            } else {
                // Relative to the focus → unzoomed → the view in motion.
                let abs = fx + bar.x * fw;
                ((abs - vx) / vw, bar.width * fw / vw)
            };
            let left = PAD + (x as f32) * width;
            let bar_width = (w as f32) * width - 2.;
            if bar_width < MIN_BAR - 2. || left > PAD + width || left + bar_width < PAD {
                continue;
            }
            let row_ix = match mode {
                Mode::Flame => depth - bar.depth,
                _ => bar.depth,
            };
            let name: SharedString = match node.func {
                Some(func) => profile.funcs[func as usize].name.clone().into(),
                None => format!("root · {}", analysis::format_time_compact(total)).into(),
            };
            let color = match (mode, node.func) {
                (Mode::Diff, Some(func)) => {
                    let delta = view
                        .diff
                        .as_ref()
                        .and_then(|diff| diff.get(&profile.funcs[func as usize].name))
                        .copied()
                        .unwrap_or(0.);
                    diff_color(delta, diff_scale.unwrap_or(0.), &t)
                }
                (_, func) => bar_color(&profile, func, hot, &t),
            };
            let dimmed = searching && node.func.is_none_or(|func| !view.matches[func as usize]);
            let is_selected = node.func.is_some() && node.func == selected;
            let node_id = bar.node;
            let func = node.func;
            let ancestor = bar.depth < focus_depth || (bar.depth == focus_depth && focus != ROOT);
            let graph = self.graph.clone();
            children.push(
                div()
                    .id(("flame-bar", node_id as usize))
                    .absolute()
                    .left(px(left))
                    .top(px(row_ix as f32 * ROW))
                    .w(px(bar_width.max(1.)))
                    .h(px(BAR))
                    .rounded(px(4.))
                    .bg(color.opacity(if dimmed { 0.25 } else { BAR_OPACITY }))
                    .when(is_selected, |this| border_width(this, 1.5).border_color(t.text))
                    .overflow_hidden()
                    .flex()
                    .items_center()
                    .px(px(6.))
                    .cursor_pointer()
                    .hover(|style| style.bg(color))
                    .when(bar_width >= MIN_LABEL, |this| {
                        this.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_family(t.mono_font.clone())
                                .text_size(px(11.5))
                                .text_color(t.flame.text.opacity(if dimmed { 0.5 } else { 1. }))
                                .child(name),
                        )
                    })
                    .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                        if event.click_count() >= 2 || ancestor {
                            this.popover = None;
                            this.store.update(cx, |store, cx| store.zoom(node_id, cx));
                            return;
                        }
                        this.store.update(cx, |store, cx| store.select(func, cx));
                        // Under the bar's left end.
                        let origin = graph.get().map_or(point(px(0.), px(0.)), |bounds| bounds.origin);
                        let position = point(
                            origin.x + px(left.max(PAD)),
                            origin.y + px(row_ix as f32 * ROW + BAR + 6.),
                        );
                        this.popover = func.map(|_| Popover { node: node_id, position });
                        cx.notify();
                    })),
            );
        }
        let rows = depth + 1;
        let popover = self.popover.as_ref().map(|popover| (popover.node, popover.position));
        div()
            .id("profile-graph")
            .relative()
            .size_full()
            .overflow_y_scroll()
            .child(bounds_probe(self.graph.clone()))
            .child(
                div()
                    .relative()
                    .w_full()
                    .h(px(rows as f32 * ROW + 8.))
                    .overflow_hidden()
                    .children(children),
            )
            .children(popover.and_then(|(node, position)| self.render_popover(node, position, view, cx)))
    }

    /// A bar's numbers, where it is, and what to do about it.
    fn render_popover(&self, node: u32, position: Point<Pixels>, view: &Rc<View>, cx: &mut Context<Self>) -> Option<AnyElement> {
        let t = tokens(cx);
        let store = self.store.read(cx);
        let loaded = store.loaded.as_ref()?;
        let profile = &loaded.profile;
        let tree_node = view.tree.nodes.get(node as usize)?;
        let func_id = tree_node.func?;
        let func = &profile.funcs[func_id as usize];
        let total = view.weights.total.max(1.);
        let stat = view.stat(func_id);
        let (self_share, total_share, samples) = stat.map_or((0., 0., 0), |stat| {
            (stat.self_weight / total, stat.total / total, stat.samples)
        });
        let time = stat.map_or(0., |stat| stat.total);
        let location = source_location(store, func_id);
        let module = func.module.map(|module| profile.modules[module as usize].name.clone());
        let mut place = Vec::new();
        if let Some((path, line)) = &location {
            let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
            place.push(if *line > 0 { format!("{name}:{line}") } else { name });
        }
        if let Some(module) = module {
            place.push(module);
        }
        if let Some(diff) = view.diff.as_ref().and_then(|diff| diff.get(&func.name)) {
            place.push(format!(
                "{}{} vs the previous run",
                if *diff >= 0. { "+" } else { "−" },
                analysis::format_percent(diff.abs())
            ));
        }
        let has_source = location.is_some();
        let card = v_flex()
            .id(("profile-popover", cx.entity_id().as_u64()))
            .w(px(POPOVER_WIDTH))
            .py(px(10.))
            .px(px(14.))
            .gap(px(6.))
            .rounded(px(14.))
            .bg(t.popover_bg)
            .border_1()
            .border_color(t.glass_border)
            .shadow(t.popover_shadows())
            .font_family(t.ui_font.clone())
            .occlude()
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.popover = None;
                cx.notify();
            }))
            .child(
                div()
                    .font_family(t.mono_font.clone())
                    .text_size(px(13.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(t.text)
                    .whitespace_normal()
                    .child(func.name.clone()),
            )
            .child(
                h_flex()
                    .gap(px(14.))
                    .text_size(px(12.))
                    .child(div().text_color(t.text_secondary).child(format!("total {}", analysis::format_percent(total_share))))
                    .child(div().text_color(t.accent).child(format!("self {}", analysis::format_percent(self_share))))
                    .child(div().text_color(t.text_secondary).child(analysis::format_time(time)))
                    .child(div().text_color(t.text_muted).child(format!("{} samples", super::short_count(u64::from(samples))))),
            )
            .when(!place.is_empty(), |this| {
                this.child(
                    div()
                        .text_size(px(12.5))
                        .text_color(t.text_secondary)
                        .whitespace_normal()
                        .child(place.join(" · ")),
                )
            })
            .child(
                h_flex()
                    .gap(px(8.))
                    .child(
                        h_flex()
                            .id("profile-popover-source")
                            .gap(px(5.))
                            .px(px(9.))
                            .py(px(3.))
                            .rounded(px(7.))
                            .bg(t.raised_bg)
                            .text_size(px(12.))
                            .text_color(if has_source { t.text } else { t.text_muted })
                            .when(has_source, |this| this.cursor_pointer().hover(|style| style.bg(t.hover_bg)))
                            .child("Open source")
                            .when(!has_source, |this| {
                                this.tooltip(|window, cx| Tooltip::new("The profile has no source location for it").build(window, cx))
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.popover = None;
                                this.open_source(func_id, window, cx);
                            })),
                    )
                    .child(
                        h_flex()
                            .id("profile-popover-ask")
                            .gap(px(5.))
                            .px(px(9.))
                            .py(px(3.))
                            .rounded(px(7.))
                            .bg(t.accent_tint)
                            .text_size(px(12.))
                            .text_color(t.accent)
                            .cursor_pointer()
                            .hover(|style| style.bg(t.accent.opacity(0.28)))
                            .child(Icon::new(IconName::Sparkles).size(px(12.)))
                            .child("Ask agent")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.popover = None;
                                this.ask_agent(func_id, window, cx);
                            })),
                    )
                    .child(
                        h_flex()
                            .id("profile-popover-zoom")
                            .gap(px(5.))
                            .px(px(9.))
                            .py(px(3.))
                            .rounded(px(7.))
                            .text_size(px(12.))
                            .text_color(t.text_muted)
                            .cursor_pointer()
                            .hover(|style| style.bg(t.hover_bg).text_color(t.text))
                            .child("Zoom")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.popover = None;
                                this.store.update(cx, |store, cx| store.zoom(node, cx));
                            })),
                    ),
            )
            .with_spring(
                ("profile-popover-in", node as u64),
                SpringAnimation::new(motion::spring_pop()).to(1f32).from(0f32),
                |card, p| card.opacity(p.clamp(0., 1.)).mt(px((1. - p) * -6.)),
            );
        Some(
            deferred(anchored().position(position).snap_to_window_with_margin(px(8.)).child(card))
                .with_priority(1)
                .into_any_element(),
        )
    }

    /// The call tree as a table, top down or bottom up.
    fn render_top(&mut self, loaded: &Rc<Loaded>, view: &Rc<View>, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let store = self.store.read(cx);
        let bottom_up = store.bottom_up;
        let selected = store.selected;
        let tree = if bottom_up { &view.bottom_up } else { &view.tree };
        let key = Rc::as_ptr(view) as usize ^ usize::from(bottom_up);
        if self.expanded_for != key {
            // A new tree: open the heaviest path a few levels down.
            self.expanded_for = key;
            self.expanded.clear();
            let mut node = ROOT;
            self.expanded.insert(node);
            for _ in 0..8 {
                let Some(&child) = tree.nodes[node as usize].children.first() else {
                    break;
                };
                self.expanded.insert(child);
                node = child;
            }
        }
        let mut rows: Vec<u32> = Vec::new();
        let mut pending: Vec<u32> = tree.nodes[ROOT as usize].children.iter().rev().copied().collect();
        while let Some(node) = pending.pop() {
            rows.push(node);
            if self.expanded.contains(&node) {
                pending.extend(tree.nodes[node as usize].children.iter().rev().copied());
            }
        }
        let rows: Rc<[u32]> = rows.into();
        let count = rows.len();
        let toggle = |label: &'static str, on: bool, value: bool, cx: &mut Context<Self>| {
            div()
                .id(label)
                .px(px(9.))
                .py(px(2.))
                .rounded(px(6.))
                .text_size(px(11.5))
                .when(on, |this| this.bg(t.hover_bg).text_color(t.text))
                .when(!on, |this| this.text_color(t.text_muted).cursor_pointer().hover(|style| style.text_color(t.text_secondary)))
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| this.store.update(cx, |store, cx| store.set_bottom_up(value, cx))))
        };
        let header = h_flex()
            .flex_none()
            .px(px(PAD + 4.))
            .h(px(24.))
            .gap(px(10.))
            .text_size(px(11.5))
            .text_color(t.text_muted)
            .child(
                h_flex()
                    .gap(px(2.))
                    .p(px(2.))
                    .rounded(px(7.))
                    .bg(t.well_bg)
                    .child(toggle("Call tree", !bottom_up, false, cx))
                    .child(toggle("Bottom up", bottom_up, true, cx)),
            )
            .child(div().flex_1())
            .child(div().w(px(56.)).text_right().child("total"))
            .child(div().w(px(56.)).text_right().child("self"))
            .child(div().w(px(72.)).text_right().child("time"));
        let profile = loaded.profile.clone();
        let view = view.clone();
        v_flex()
            .size_full()
            .child(header)
            .child(
                uniform_list(
                    "profile-top",
                    count,
                    cx.processor(move |this, range: Range<usize>, _, cx| {
                        range
                            .map(|ix| this.render_top_row(&profile, &view, bottom_up, rows[ix], selected, cx))
                            .collect::<Vec<_>>()
                    }),
                )
                .flex_1()
                .px(px(PAD - 8.))
                .track_scroll(&self.top_scroll),
            )
    }

    fn render_top_row(
        &self,
        profile: &Profile,
        view: &View,
        bottom_up: bool,
        node: u32,
        selected: Option<u32>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let tree = if bottom_up { &view.bottom_up } else { &view.tree };
        let n = &tree.nodes[node as usize];
        let total = tree.total().max(1.);
        let func = n.func.unwrap_or(0);
        let open = self.expanded.contains(&node);
        let has_children = !n.children.is_empty();
        let is_selected = n.func.is_some() && n.func == selected;
        h_flex()
            .id(("profile-top-row", node as usize))
            .h(px(24.))
            .px(px(12.))
            .gap(px(10.))
            .rounded(px(6.))
            .when(is_selected, |this| this.bg(t.accent_tint))
            .when(!is_selected, |this| this.hover(|style| style.bg(t.hover_bg)))
            .cursor_pointer()
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(4.))
                    .pl(px((n.depth.saturating_sub(1)) as f32 * 14.))
                    .child(
                        div()
                            .flex_none()
                            .w(px(14.))
                            .when(has_children, |this| {
                                this.child(Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight }).size(px(12.)).text_color(t.text_muted))
                            }),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(t.mono_font.clone())
                            .text_size(px(12.))
                            .text_color(t.text_secondary)
                            .child(profile.funcs[func as usize].name.clone()),
                    ),
            )
            .child(mono_cell(analysis::format_percent(n.total / total), 56., t.text, &t))
            .child(mono_cell(analysis::format_percent(n.self_weight / total), 56., t.text_muted, &t))
            .child(mono_cell(analysis::format_time(n.total), 72., t.text_muted, &t))
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                if (event.click_count() >= 2 || has_children)
                    && !this.expanded.remove(&node) {
                        this.expanded.insert(node);
                    }
                this.store.update(cx, |store, cx| store.select(Some(func), cx));
                cx.notify();
            }))
            .into_any_element()
    }
}

fn mono_cell(text: String, width: f32, color: Hsla, t: &Tokens) -> Div {
    div()
        .flex_none()
        .w(px(width))
        .text_right()
        .font_family(t.mono_font.clone())
        .text_size(px(11.5))
        .text_color(color)
        .child(text)
}

/// `el` with a border `width` pixels wide on every side.
fn border_width<E: Styled>(mut el: E, width: f32) -> E {
    let width: AbsoluteLength = px(width).into();
    el.style().border_widths = EdgesRefinement {
        top: Some(width),
        right: Some(width),
        bottom: Some(width),
        left: Some(width),
    };
    el
}

fn source_label(profile: &Profile) -> &'static str {
    profile.source.map_or("These", |source| source.label())
}

/// Where `func`'s source is, at its hottest line (else where it starts).
pub(super) fn source_location(store: &Profiler, func: u32) -> Option<(PathBuf, u32)> {
    let loaded = store.loaded.as_ref()?;
    let profile = &loaded.profile;
    let f = profile.funcs.get(func as usize)?;
    let path = f.file.clone()?;
    let path = if path.is_relative() { store.root().join(path) } else { path };
    if !path.is_file() {
        return None;
    }
    let line = store
        .view
        .as_ref()
        .map(|view| analysis::func_lines(profile, &view.weights, func).0)
        .and_then(|lines| lines.into_iter().max_by(|a, b| a.total.total_cmp(&b.total)))
        .map_or(f.line, |stat| stat.line);
    Some((path, line))
}

/// What to ask the agent about `func`: the numbers, where it is and its
/// hottest lines.
fn agent_prompt(store: &Profiler, func: u32) -> Option<String> {
    let loaded = store.loaded.as_ref()?;
    let view = store.view.as_ref()?;
    let profile = &loaded.profile;
    let f = profile.funcs.get(func as usize)?;
    let total = view.weights.total.max(1.);
    let stat = view.stat(func)?;
    let mut prompt = format!(
        "A CPU profile of {} ({}, {} recorded) shows `{}` at {} of the time ({} self, {}).",
        loaded.label,
        source_label(profile),
        analysis::format_time(profile.duration),
        f.name,
        analysis::format_percent(stat.total / total),
        analysis::format_percent(stat.self_weight / total),
        analysis::format_time(stat.total),
    );
    if let Some(file) = &f.file {
        let (lines, _) = analysis::func_lines(profile, &view.weights, func);
        let mut hot: Vec<_> = lines.into_iter().filter(|line| line.total > 0.).collect();
        hot.sort_by(|a, b| b.total.total_cmp(&a.total));
        prompt.push_str(&format!("\nIt is in {}", file.display()));
        if f.line > 0 {
            prompt.push_str(&format!(" (from line {})", f.line));
        }
        prompt.push('.');
        if !hot.is_empty() {
            prompt.push_str("\nHottest lines: ");
            prompt.push_str(
                &hot.iter()
                    .take(5)
                    .map(|line| format!("{} ({})", line.line, analysis::format_time(line.total)))
                    .collect::<Vec<_>>()
                    .join(", "),
            );
            prompt.push('.');
        }
    }
    // Who calls it, heaviest first.
    if let Some(node) = view.bottom_up.nodes[ROOT as usize]
        .children
        .iter()
        .find(|child| view.bottom_up.nodes[**child as usize].func == Some(func))
    {
        let callers: Vec<String> = view.bottom_up.nodes[*node as usize]
            .children
            .iter()
            .take(3)
            .filter_map(|caller| view.bottom_up.nodes[*caller as usize].func)
            .map(|caller| profile.funcs[caller as usize].name.clone())
            .collect();
        if !callers.is_empty() {
            prompt.push_str(&format!("\nIts self time comes mostly through: {}.", callers.join(", ")));
        }
    }
    prompt.push_str("\nWhy is it this expensive, and how can it be made faster? Look at the code before suggesting changes.");
    Some(prompt)
}

/// A function's group for colouring: its package, namespace, crate or
/// module.
fn package_key(profile: &Profile, func: u32) -> String {
    let f = &profile.funcs[func as usize];
    let name = f.name.as_str();
    if let Some((head, _)) = name.split_once("::") {
        return head.trim_start_matches(['<', '&', '*']).to_owned();
    }
    if name.contains('/') {
        // Go: `net/http.(*conn).serve` → `net/http`.
        let slash = name.rfind('/').unwrap_or(0);
        let end = name[slash..].find('.').map_or(name.len(), |dot| slash + dot);
        return name[..end].to_owned();
    }
    if let Some(file) = &f.file
        && file.extension().is_some_and(|ext| ext == "py")
    {
        return file.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default();
    }
    if let Some((head, _)) = name.split_once('.') {
        return head.to_owned();
    }
    f.module
        .map(|module| profile.modules[module as usize].name.clone())
        .unwrap_or_else(|| name.to_owned())
}

/// Runtimes, the OS and system libraries: drawn in the quiet colour.
fn is_system(profile: &Profile, func: u32) -> bool {
    let f = &profile.funcs[func as usize];
    let name = f.name.as_str();
    const PREFIXES: &[&str] = &[
        "runtime.", "syscall.", "internal/", "std::", "core::", "alloc::", "__", "_start", "Rtl", "Nt", "Zw", "Ki",
        "BaseThreadInitThunk", "<unknown>", "0x",
    ];
    if PREFIXES.iter().any(|prefix| name.starts_with(prefix)) {
        return true;
    }
    let Some(module) = f.module.map(|module| &profile.modules[module as usize]) else {
        return false;
    };
    let module_name = module.name.to_ascii_lowercase();
    const MODULES: &[&str] = &[
        "ntdll.dll", "kernel32.dll", "kernelbase.dll", "ntoskrnl.exe", "ucrtbase.dll", "vcruntime140.dll", "msvcp140.dll",
        "libc.so.6", "libm.so.6", "libpthread.so.0", "libgcc_s.so.1", "libstdc++.so.6", "libsystem_kernel.dylib",
        "libsystem_c.dylib", "libdyld.dylib", "dyld", "[vdso]", "[kernel.kallsyms]",
    ];
    MODULES.iter().any(|known| module_name == *known)
        || module_name.starts_with("ld-linux")
        || module_name.starts_with("libstdc++")
        || module.path.as_ref().is_some_and(|path| {
            let path = path.to_string_lossy().to_ascii_lowercase().replace('\\', "/");
            path.contains("/windows/system32/") || path.starts_with("/usr/lib/system/")
        })
}

fn bar_color(profile: &Profile, func: Option<u32>, hot: Option<u32>, t: &Tokens) -> Hsla {
    let Some(func) = func else {
        return t.flame.system;
    };
    if Some(func) == hot {
        return t.flame.hot;
    }
    if is_system(profile, func) {
        return t.flame.system;
    }
    let mut hasher = DefaultHasher::new();
    package_key(profile, func).hash(&mut hasher);
    t.flame.palette[(hasher.finish() % t.flame.palette.len() as u64) as usize]
}

/// Slower than the previous run in the danger colour, faster in green,
/// stronger the bigger the change.
fn diff_color(delta: f64, scale: f64, t: &Tokens) -> Hsla {
    if scale <= 0. || delta.abs() < 0.0005 {
        return t.flame.system;
    }
    let strength = (delta.abs() / scale).sqrt().clamp(0., 1.) as f32;
    let target = if delta > 0. { t.danger } else { t.status_done };
    mix(t.flame.system, target, 0.25 + 0.75 * strength)
}

impl EventEmitter<PanelEvent> for ProfilePanel {}

impl Focusable for ProfilePanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for ProfilePanel {
    fn panel_name(&self) -> &'static str {
        PANEL_NAME
    }

    fn dump(&self, _: &App) -> PanelState {
        PanelState::new(PANEL_NAME)
    }
}

impl Panel for ProfilePanel {
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        Some("Profile".into())
    }

    /// The flame tile, "Profile" and what is in view: "cpu · 30 s · api".
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let meta = self.store.read(cx).meta();
        h_flex()
            .gap(px(8.))
            .min_w_0()
            .child(tile(IconName::Flame, t.accent))
            .child(div().flex_none().child("Profile"))
            .when_some(meta, |this, meta| {
                this.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(12.))
                        .font_weight(FontWeight::NORMAL)
                        .text_color(t.text_muted)
                        .child(meta),
                )
            })
    }

    /// The view switch, and Record again (Stop while recording).
    fn title_suffix(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let t = tokens(cx);
        let store = self.store.read(cx);
        let mode = store.mode;
        let recording = matches!(store.phase, Phase::Recording { .. });
        let busy = store.is_busy();
        let has_profile = store.loaded.is_some();
        let can_again = store.can_record_again();
        let again_tip = store.last_label().map(|label| format!("Record {label} again"));
        let action = if recording {
            Some(
                Self::header_button("profile-stop", &t)
                    .child(Icon::new(IconName::Square).size(px(10.)).text_color(t.danger))
                    .child("Stop")
                    .on_click(cx.listener(|this, _, _, cx| this.store.update(cx, |store, cx| store.stop(cx)))),
            )
        } else if can_again && !busy {
            Some(
                Self::header_button("profile-again", &t)
                    .child(div().size(px(8.)).rounded_full().bg(t.danger))
                    .child("Record again")
                    .when_some(again_tip, |this, tip| {
                        this.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.popover = None;
                        this.store.update(cx, |store, cx| store.record_again(cx));
                    })),
            )
        } else {
            None
        };
        Some(
            h_flex()
                .gap(px(8.))
                .when(has_profile, |this| this.child(self.render_modes(mode, window, cx)))
                .children(action),
        )
    }

    fn dropdown_menu(&mut self, menu: PopupMenu, _: &mut Window, cx: &mut Context<Self>) -> PopupMenu {
        let this = cx.entity();
        let store = self.store.read(cx);
        let has_profile = store.loaded.is_some();
        let zoomed = !store.focus.is_empty();
        let ranged = store.range.is_some();
        let item = |label: &'static str, icon: IconName, run: fn(&mut ProfilePanel, &mut Window, &mut Context<ProfilePanel>)| {
            let this = this.clone();
            PopupMenuItem::new(label)
                .icon(icon)
                .on_click(move |_, window, cx| this.update(cx, |panel, cx| run(panel, window, cx)))
        };
        menu.item(item("Profile the run configuration", IconName::Play, |this, _, cx| this.request(Request::Run, cx)))
            .item(item("Profile tests", IconName::FlaskConical, |this, _, cx| {
                let dir = this.root(cx);
                this.request(Request::Tests { dir }, cx);
            }))
            .item(item("Attach to process…", IconName::Plug, |this, _, cx| {
                let root = this.root(cx);
                super::pick_process(root, cx);
            }))
            .item(item("Open profile…", IconName::FolderOpen, |this, _, cx| this.open_profile_file(false, cx)))
            .separator()
            .item(item("Find function…", IconName::Search, |this, window, cx| this.toggle_search(window, cx)).disabled(!has_profile))
            .item(item("Compare with a profile…", IconName::GitCompare, |this, _, cx| this.open_profile_file(true, cx)).disabled(!has_profile))
            .item(
                item("Zoom out", IconName::ZoomOut, |this, _, cx| {
                    this.store.update(cx, |store, cx| {
                        store.focus.clear();
                        cx.notify();
                    })
                })
                .disabled(!zoomed),
            )
            .item(
                item("Show the whole recording", IconName::Undo2, |this, _, cx| {
                    this.store.update(cx, |store, cx| store.set_range(None, cx))
                })
                .disabled(!ranged),
            )
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        Some(PanelControl::Menu)
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Render for ProfilePanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let phase = self.store.read(cx).phase.clone();
        v_flex()
            .id("dove-profile")
            .key_context("DoveProfile")
            .track_focus(&self.focus_handle)
            .size_full()
            .font_family(t.ui_font.clone())
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let key = event.keystroke.key.as_str();
                if key == "escape" {
                    if this.escape(window, cx) {
                        cx.stop_propagation();
                    }
                } else if key == "f"
                    && (event.keystroke.modifiers.control || event.keystroke.modifiers.platform)
                    && this.store.read(cx).loaded.is_some()
                {
                    if !this.searching {
                        this.toggle_search(window, cx);
                    }
                    cx.stop_propagation();
                }
            }))
            .child(self.render_phase(phase, window, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dove_profile::{Builder, Source};
    // `super::*` brings in `gpui::test` (through `gpui_kit::*`); these are plain tests.
    use std::prelude::rust_2024::test;

    fn profile(names: &[(&str, Option<&str>)]) -> Profile {
        let mut b = Builder::new("t", Source::Samply, "cpu");
        for (name, module) in names {
            let module = module.map(|module| b.module(module, None, None));
            b.func(name, None, 0, module);
        }
        b.profile
    }

    #[test]
    fn packages_group_bars() {
        let p = profile(&[
            ("net/http.(*conn).serve", None),
            ("net/http.(*ServeMux).ServeHTTP", None),
            ("database/sql.convertAssign", None),
            ("api.(*Handler).GetOrder", None),
            ("kestrel::render::Queue::submit", None),
            ("<kestrel::Thing as Drop>::drop", None),
            ("main", Some("hot.exe")),
        ]);
        let keys: Vec<String> = (0..p.funcs.len() as u32).map(|f| package_key(&p, f)).collect();
        assert_eq!(keys, ["net/http", "net/http", "database/sql", "api", "kestrel", "kestrel", "hot.exe"]);
    }

    #[test]
    fn system_frames_are_quiet() {
        let p = profile(&[
            ("runtime.gcDrain", None),
            ("syscall.WSARecv", None),
            ("RtlUserThreadStart", Some("ntdll.dll")),
            ("memcpy", Some("libc.so.6")),
            ("hot_spin", Some("hot")),
        ]);
        let system: Vec<bool> = (0..p.funcs.len() as u32).map(|f| is_system(&p, f)).collect();
        assert_eq!(system, [true, true, true, true, false]);
    }
}
