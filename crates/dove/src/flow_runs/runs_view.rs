//! A flow's Runs tab (frame 152337, sheet 154744): four tiles (runs in the
//! range, finished · failed · stopped, a typical run's cost and time, the
//! step with the biggest share of the cost), filters (All / Finished /
//! Failed / Stopped / Tries), a search over what runs were asked, the range,
//! and the table; the selected run's detail on the right (its graph, each
//! step, what happened, Replay / Run again from a step / Open task).
//! Right-click a run: Replay, Open the task, Run again with the same request
//! or from a step, Compare with…, Copy a summary, Delete this run.
//!
//! The flow editor draws the header and puts this under it when Runs is
//! picked; while a run replays, [`RunsView::header_title`] and
//! [`RunsView::header_right`] say which.

use std::{collections::HashMap, sync::Arc, time::Duration};

use dove_agents::{FlowChoice, TriggerPayload};
use dove_flow::{
    FlowId,
    runs::{self, Filter, Mark, Range, RunRecord, Status, StepKind, Tone},
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    live::{LiveRun, LiveRunEvent},
    node_hue,
    replay::Replay,
    when,
};
use crate::{
    ai::picker,
    kit::{Btn, Menu, MenuEvent, MenuItem, Segmented, menu_overlay},
    theme::{Tokens, tokens, with_alpha},
};

/// How often the list looks for new and changed runs.
const POLL: Duration = Duration::from_secs(2);
/// Rows shown, and how many more "Show 12 more" adds.
const PAGE: usize = 12;

/// "Run again from a step": the run, the step, a model for it, and whether
/// that model is saved to the flow.
#[derive(Clone, Debug)]
struct Again {
    run: Arc<RunRecord>,
    node: String,
    model: Option<Arc<str>>,
    save: bool,
}

pub struct RunsView {
    flow: FlowId,
    runs: Vec<Arc<RunRecord>>,
    loaded: bool,
    filter: Filter,
    range: Range,
    search: Entity<InputState>,
    selected: Option<String>,
    shown: usize,
    menu: Option<(Entity<Menu>, Subscription)>,
    /// Compare: two runs side by side.
    compare: Option<(Arc<RunRecord>, Arc<RunRecord>)>,
    /// "Compare with…" picked this run; the next row clicked is the other.
    comparing: Option<String>,
    again: Option<Again>,
    replay: Option<Entity<Replay>>,
    live_view: Option<Entity<LiveRun>>,
    focus: FocusHandle,
    /// Drawn since the list was last read: the tab shows.
    drawn: bool,
    _subscriptions: Vec<Subscription>,
    _poll: Task<()>,
}

impl Focusable for RunsView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OpenMode {
    Select,
    Replay,
    Live,
}

/// Runs another part of dove asked to show (Ctrl K's runs, a notification's
/// Replay, or Watch live ↗), taken by the flow's Runs tab when it opens.
#[derive(Default)]
struct OpenRequest(Option<(FlowId, String, OpenMode)>);

impl Global for OpenRequest {}

/// Whether something asked to show one of `flow`'s runs: the editor opens
/// on its Runs tab.
pub fn wants_runs(flow: &FlowId, cx: &App) -> bool {
    cx.try_global::<OpenRequest>().and_then(|request| request.0.as_ref()).is_some_and(|(wanted, _, _)| wanted == flow)
}

/// Clear any pending [`OpenRequest`] for `flow` (e.g. when the user switches
/// to Edit or closes the flow editor before a pending request was consumed).
pub fn clear_request(flow: &FlowId, cx: &mut App) {
    if cx.has_global::<OpenRequest>() {
        let request = cx.global_mut::<OpenRequest>();
        if request.0.as_ref().is_some_and(|(wanted, _, _)| wanted == flow) {
            request.0 = None;
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum OpenAction {
    /// Request targets another flow or is still waiting for the initial disk load.
    Keep,
    /// Clear the request and open the live run.
    StartLive(String),
    /// Clear the request and open the finished run in replay.
    StartReplay(String),
    /// Clear the request and select the finished run in the list.
    Select(String),
    /// The run ended before `RunsView` rendered and disk runs have not finished
    /// loading yet: downgrade `Live` to `Replay` so `loaded_runs` opens or clears it.
    DowngradeToReplay,
    /// Clear an unresolvable/stale request so future `Edit` clicks are never hijacked.
    Clear,
}

fn resolve_open_request(
    request: Option<&(FlowId, String, OpenMode)>,
    flow: &FlowId,
    loaded: bool,
    is_live: bool,
    has_record: bool,
) -> OpenAction {
    let Some((req_flow, run, mode)) = request else {
        return OpenAction::Keep;
    };
    if req_flow != flow {
        return OpenAction::Keep;
    }
    match mode {
        OpenMode::Live => {
            if is_live {
                OpenAction::StartLive(run.clone())
            } else if has_record {
                OpenAction::StartReplay(run.clone())
            } else if !loaded {
                OpenAction::DowngradeToReplay
            } else {
                OpenAction::Clear
            }
        }
        OpenMode::Replay => {
            if has_record {
                OpenAction::StartReplay(run.clone())
            } else if !loaded {
                OpenAction::Keep
            } else {
                OpenAction::Clear
            }
        }
        OpenMode::Select => {
            if has_record {
                OpenAction::Select(run.clone())
            } else if !loaded {
                OpenAction::Keep
            } else {
                OpenAction::Clear
            }
        }
    }
}

/// Show run `run` of `flow` in its Runs tab: selected, or replaying. The
/// flow opens where it is now, else as the run kept it ([`super::open_flow`]).
pub fn open_run(flow: FlowId, run: String, replay: bool, window: &mut Window, cx: &mut App) {
    open_run_with(flow, run, replay, None, window, cx);
}

/// Like [`open_run`], with a fallback snapshot `fallback` of the flow when the
/// run record has not finished loading yet.
pub fn open_run_with(flow: FlowId, run: String, replay: bool, fallback: Option<dove_flow::Flow>, window: &mut Window, cx: &mut App) {
    let ran = super::record(&run, cx).and_then(|record| record.flow()).or(fallback);
    let mode = if replay { OpenMode::Replay } else { OpenMode::Select };
    cx.default_global::<OpenRequest>().0 = Some((flow.clone(), run, mode));
    super::open_flow(flow, ran, window, cx);
}

/// Open a running flow straight into the live FigCraft flow view.
pub fn open_live_run(flow: FlowId, run: String, fallback: Option<dove_flow::Flow>, window: &mut Window, cx: &mut App) {
    let ran = super::record(&run, cx).and_then(|record| record.flow()).or(fallback);
    cx.default_global::<OpenRequest>().0 = Some((flow.clone(), run, OpenMode::Live));
    super::open_flow(flow, ran, window, cx);
}

impl RunsView {
    pub fn new(flow: FlowId, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search what runs were asked"));
        let subscriptions = vec![cx.subscribe_in(&search, window, |this: &mut Self, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::Change) {
                this.shown = PAGE;
                cx.notify();
            }
        })];
        let poll = cx.spawn(async move |this, cx| {
            loop {
                // Hidden since the last look (another tab shows, the flow
                // closed): nothing is read until it is drawn again.
                let Ok(flow) = this.update(cx, |this, _| (this.drawn || !this.loaded).then(|| this.flow.clone())) else { return };
                if let Some(flow) = flow {
                    let runs = cx
                        .background_executor()
                        .spawn(async move {
                            let now = chrono::Utc::now().timestamp_millis();
                            super::store().map(|store| store.list(&flow, now)).unwrap_or_default()
                        })
                        .await;
                    let loaded = this.update(cx, |this, cx| {
                        this.drawn = false;
                        let was_loaded = this.loaded;
                        let before_len = this.runs.len();
                        let before_first = this.runs.first().map(|run| (run.head.id.clone(), run.events.len()));
                        this.loaded_runs(runs, cx);
                        let after_first = this.runs.first().map(|run| (run.head.id.clone(), run.events.len()));
                        let changed = !was_loaded || this.runs.len() != before_len || before_first != after_first;
                        if changed {
                            cx.notify();
                        }
                    });
                    if loaded.is_err() {
                        return;
                    }
                }
                cx.background_executor().timer(POLL).await;
            }
        });
        Self {
            flow,
            runs: Vec::new(),
            loaded: false,
            filter: Filter::All,
            range: Range::Month,
            search,
            selected: None,
            shown: PAGE,
            menu: None,
            compare: None,
            comparing: None,
            again: None,
            replay: None,
            live_view: None,
            focus: cx.focus_handle(),
            drawn: false,
            _subscriptions: subscriptions,
            _poll: poll,
        }
    }

    /// Consume a pending [`OpenRequest`] for this flow on render: opens a live
    /// run immediately, falls back to the finished run if it already ended, or
    /// clears/downgrades stale requests so `OpenRequest` is never orphaned.
    fn consume_open_request(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let request = cx.try_global::<OpenRequest>().and_then(|request| request.0.clone());
        let Some((flow, run_id, _)) = request.as_ref() else { return };
        if flow != &self.flow {
            return;
        }
        let live_session = Self::live(cx).remove(run_id);
        let found = self.runs.iter().find(|r| r.head.id == *run_id).cloned().or_else(|| super::record(run_id, cx));
        match resolve_open_request(request.as_ref(), &self.flow, self.loaded, live_session.is_some(), found.is_some()) {
            OpenAction::Keep => {}
            OpenAction::StartLive(run) => {
                cx.global_mut::<OpenRequest>().0 = None;
                self.selected = Some(run.clone());
                if let Some(session) = live_session {
                    self.start_live(session, run, window, cx);
                }
            }
            OpenAction::StartReplay(run) => {
                cx.global_mut::<OpenRequest>().0 = None;
                self.selected = Some(run);
                if let Some(record) = found {
                    self.start_replay(record, cx);
                }
            }
            OpenAction::Select(run) => {
                cx.global_mut::<OpenRequest>().0 = None;
                self.selected = Some(run);
                self.live_view = None;
                self.replay = None;
                cx.notify();
            }
            OpenAction::DowngradeToReplay => {
                if let Some((_, _, mode)) = cx.global_mut::<OpenRequest>().0.as_mut() {
                    *mode = OpenMode::Replay;
                }
            }
            OpenAction::Clear => {
                cx.global_mut::<OpenRequest>().0 = None;
            }
        }
    }

    fn loaded_runs(&mut self, runs: Vec<RunRecord>, cx: &mut Context<Self>) {
        let changed = !self.loaded
            || runs.len() != self.runs.len()
            || runs.iter().zip(&self.runs).any(|(new, old)| new.events.len() != old.events.len() || new.head.id != old.head.id);
        self.loaded = true;
        if changed {
            self.runs = runs.into_iter().map(Arc::new).collect();
            if self.selected.as_ref().is_none_or(|id| !self.runs.iter().any(|run| run.head.id == *id)) {
                self.selected = self.runs.first().map(|run| run.head.id.clone());
            }
            cx.notify();
        }
        let request = cx.try_global::<OpenRequest>().and_then(|request| request.0.clone());
        if let Some((flow, run_id, _)) = request.as_ref()
            && flow == &self.flow
        {
            let is_live = Self::live(cx).contains_key(run_id);
            let found = self.runs.iter().find(|found| found.head.id == *run_id).cloned();
            match resolve_open_request(request.as_ref(), &self.flow, true, is_live, found.is_some()) {
                OpenAction::StartLive(_) => cx.notify(),
                OpenAction::StartReplay(run) => {
                    cx.global_mut::<OpenRequest>().0 = None;
                    self.selected = Some(run);
                    if let Some(found) = found {
                        self.start_replay(found, cx);
                    }
                    cx.notify();
                }
                OpenAction::Select(run) => {
                    cx.global_mut::<OpenRequest>().0 = None;
                    self.selected = Some(run);
                    self.live_view = None;
                    self.replay = None;
                    cx.notify();
                }
                OpenAction::Clear => {
                    cx.global_mut::<OpenRequest>().0 = None;
                }
                OpenAction::Keep | OpenAction::DowngradeToReplay => {}
            }
        }
    }

    fn start_live(&mut self, session: Entity<crate::agents::AgentSession>, run_id: String, window: &mut Window, cx: &mut Context<Self>) {
        let fallback = self.runs.iter().find(|r| r.head.id == run_id).and_then(|r| r.flow());
        let live = cx.new(|cx| LiveRun::new(session, run_id, fallback, window, cx));
        cx.subscribe(&live, |this: &mut Self, _, event: &LiveRunEvent, cx| match event {
            LiveRunEvent::OpenReplay(record) => {
                this.live_view = None;
                this.start_replay(record.clone(), cx);
            }
        })
        .detach();
        self.replay = None;
        self.live_view = Some(live);
        cx.notify();
    }

    fn start_replay(&mut self, run: Arc<RunRecord>, cx: &mut Context<Self>) {
        let replay = cx.new(|cx| Replay::new(run, cx));
        cx.subscribe(&replay, |this: &mut Self, _, event: &super::replay::ReplayEvent, cx| match event {
            super::replay::ReplayEvent::RunAgain { run, node } => {
                this.again = Some(Again { run: run.clone(), node: node.clone(), model: None, save: false });
                cx.notify();
            }
        })
        .detach();
        self.live_view = None;
        self.replay = Some(replay);
        cx.notify();
    }

    /// The replay or live run's header title ("Reverse a function › Run #21"
    /// over what it was asked): the editor's back button then says Runs and
    /// calls [`Self::leave_replay`].
    pub fn header_title(&self, cx: &App) -> Option<AnyElement> {
        if let Some(live) = &self.live_view {
            return Some(live.read(cx).header_title(cx));
        }
        self.replay.as_ref().map(|replay| replay.read(cx).header_title(cx))
    }

    /// Back from a replay or live view to the runs list.
    pub fn leave_replay(&mut self, cx: &mut Context<Self>) {
        self.replay = None;
        self.live_view = None;
        cx.notify();
    }

    /// The replay or live view's status and right-side header controls.
    pub fn header_right(&self, cx: &App) -> Option<AnyElement> {
        if let Some(live) = &self.live_view {
            return Some(live.read(cx).header_right(cx));
        }
        self.replay.as_ref().map(|replay| replay.read(cx).header_right(cx))
    }

    fn live(cx: &App) -> HashMap<String, Entity<crate::agents::AgentSession>> {
        super::live_runs(cx)
    }

    fn visible(&self, live: &HashMap<String, Entity<crate::agents::AgentSession>>, cx: &App) -> Vec<Arc<RunRecord>> {
        let now = chrono::Utc::now().timestamp_millis();
        let query = self.search.read(cx).value().to_string();
        self.runs
            .iter()
            .filter(|run| self.range.contains(run, now, day_start_ms()))
            .filter(|run| self.filter.matches(run, live.contains_key(&run.head.id)))
            .filter(|run| runs::search_matches(run, &query))
            .cloned()
            .collect()
    }

    fn select(&mut self, run: &Arc<RunRecord>, cx: &mut Context<Self>) {
        if let Some(first) = self.comparing.take()
            && let Some(a) = self.runs.iter().find(|found| found.head.id == first).cloned()
            && a.head.id != run.head.id
        {
            self.compare = Some((a, run.clone()));
        }
        self.selected = Some(run.head.id.clone());
        cx.notify();
    }

    fn open_menu(&mut self, run: Arc<RunRecord>, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        let item = |label: &str, act: Box<dyn Fn(&mut Self, &mut Window, &mut Context<Self>)>| {
            let this = this.clone();
            MenuItem::new(label.to_owned()).on_select(move |window, cx| {
                let _ = this.update(cx, |view, cx| act(view, window, cx));
            })
        };
        let steps: Vec<runs::Step> = run.steps().into_iter().filter(|step| step.kind != StepKind::Report).collect();
        let from: Vec<MenuItem> = steps
            .iter()
            .enumerate()
            .filter(|(ix, _)| *ix > 0)
            .map(|(ix, step)| {
                let (run, node) = (run.clone(), step.node.clone());
                let keeps = match ix {
                    1 => format!("keeps {}", steps[0].name),
                    n => format!("keeps {n} steps"),
                };
                item(
                    &step.name,
                    Box::new(move |view, _, cx| {
                        view.again = Some(Again { run: run.clone(), node: node.clone(), model: None, save: false });
                        cx.notify();
                    }),
                )
                .detail(keeps)
            })
            .collect();
        let session = run.session();
        let live_session = Self::live(cx).remove(&run.head.id);
        let mut items = Vec::new();
        if let Some(live_session) = live_session {
            let run_id = run.head.id.clone();
            items.push(
                item("Watch live", Box::new(move |view, window, cx| view.start_live(live_session.clone(), run_id.clone(), window, cx)))
                    .icon(IconName::Play),
            );
        }
        items.extend([
            {
                let run = run.clone();
                item("Replay", Box::new(move |view, _, cx| view.start_replay(run.clone(), cx))).icon(IconName::Play).kbd("Enter")
            },
            {
                let closed = session.as_deref().is_none_or(|id| super::session_of(id, cx).is_none());
                let session = session.clone();
                item(
                    "Open the task",
                    Box::new(move |_, window, cx| {
                        if let Some(session) = session.as_deref().and_then(|id| super::session_of(id, cx)) {
                            super::open_task(session, window, cx);
                        }
                    }),
                )
                .icon(IconName::ListChecks)
                .disabled(closed)
            },
            MenuItem::separator(),
            {
                let run = run.clone();
                item("Run again with the same request", Box::new(move |_, window, cx| same_request(&run, window, cx)))
                    .icon(IconName::RefreshCw)
            },
            MenuItem::new("Run again from a step").icon(IconName::RotateCcw).submenu(from).submenu_width(200.),
            {
                let id = run.head.id.clone();
                item(
                    "Compare with…",
                    Box::new(move |view, _, cx| {
                        view.comparing = Some(id.clone());
                        cx.notify();
                    }),
                )
                .icon(IconName::Columns2)
            },
            MenuItem::separator(),
            {
                let run = run.clone();
                item(
                    "Copy a summary",
                    Box::new(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(run.summary(&when(run.head.started_at))))),
                )
                .icon(IconName::Copy)
            },
            {
                let run = run.clone();
                item(
                    "Delete this run",
                    Box::new(move |view, window, cx| {
                        // A run still going (one waiting on Ask me) keeps its file: its question is drawn from it.
                        if super::live_runs(cx).contains_key(&run.head.id) {
                            crate::workspace::notify(
                                window,
                                cx,
                                crate::project::NoticeLevel::Info,
                                "This run is still going. Stop it first, then delete it.".to_owned(),
                            );
                            return;
                        }
                        if let Some(store) = super::store() {
                            let _ = store.delete(&run.head.flow, &run.head.id);
                        }
                        view.runs.retain(|found| found.head.id != run.head.id);
                        cx.notify();
                    }),
                )
                .icon(IconName::Trash)
                .danger()
            },
        ]);
        let menu = cx.new(|cx| Menu::new(items, at, Anchor::TopLeft, window, cx).width(240.));
        let subscription = cx.subscribe(&menu, |this: &mut Self, _, event: &MenuEvent, cx| {
            if matches!(event, MenuEvent::Dismissed) {
                this.menu = None;
                cx.notify();
            }
        });
        self.menu = Some((menu, subscription));
        cx.notify();
    }

    fn open_range(&mut self, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        let items = Range::ALL
            .iter()
            .map(|range| {
                let (this, range) = (this.clone(), *range);
                MenuItem::new(range.label()).checked(range == self.range).on_select(move |_, cx| {
                    let _ = this.update(cx, |view, cx| {
                        view.range = range;
                        view.shown = PAGE;
                        cx.notify();
                    });
                })
            })
            .collect();
        let menu = cx.new(|cx| Menu::new(items, at, Anchor::TopRight, window, cx).width(160.));
        let subscription = cx.subscribe(&menu, |this: &mut Self, _, event: &MenuEvent, cx| {
            if matches!(event, MenuEvent::Dismissed) {
                this.menu = None;
                cx.notify();
            }
        });
        self.menu = Some((menu, subscription));
        cx.notify();
    }

    fn render_stats(&self, runs: &[Arc<RunRecord>], live: &HashMap<String, Entity<crate::agents::AgentSession>>, t: &Tokens) -> Div {
        let records: Vec<RunRecord> = runs.iter().map(|run| (**run).clone()).collect();
        let stats = runs::stats(&records, &|run| live.contains_key(&run.head.id));
        let tile = |big: String, small: String, color: Hsla| {
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(3.))
                .py(px(12.))
                .px(px(14.))
                .rounded(px(10.))
                .bg(t.raised_bg)
                .border_1()
                .border_color(t.border_subtle)
                .child(div().text_size(px(17.)).font_weight(FontWeight::SEMIBOLD).text_color(color).child(big))
                .child(div().text_size(px(12.)).text_color(t.text_muted).child(small))
        };
        let days = match self.range {
            Range::Today => "today".to_owned(),
            range => format!("in {}", range.label().to_lowercase().replace("last ", "the last ")),
        };
        let (typical, top) = (stats.typical, stats.top.clone());
        let top_hue = top.as_ref().and_then(|(name, _, _)| {
            runs.iter().find_map(|run| {
                let names = run.names();
                let node = names.iter().find(|(_, found)| *found == name).map(|(node, _)| node.clone())?;
                Some(node_hue(run.flow().as_ref(), &node, t))
            })
        });
        h_flex()
            .w_full()
            .gap(px(12.))
            .child(tile(format!("{} {}", stats.runs, if stats.runs == 1 { "run" } else { "runs" }), days, t.text))
            .child(tile(format!("{} · {} · {}", stats.finished, stats.failed, stats.stopped), "finished · failed · stopped".into(), t.text))
            .child(tile(
                typical.map_or_else(|| "—".to_owned(), |(cost, ms)| format!("{} · {}", runs::money(cost), runs::took(ms, false))),
                "a typical run".into(),
                t.text,
            ))
            .child(match top {
                Some((name, share, model)) => {
                    let model = super::model_name(&model);
                    tile(
                        format!("{name} {}%", (share * 100.).round()),
                        if model.is_empty() { "of the cost".into() } else { format!("of the cost · {model}") },
                        top_hue.unwrap_or(t.text),
                    )
                }
                None => tile("—".into(), "of the cost".into(), t.text),
            })
    }

    fn render_filters(
        &self,
        runs: &[Arc<RunRecord>],
        live: &HashMap<String, Entity<crate::agents::AgentSession>>,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let now = chrono::Utc::now().timestamp_millis();
        let in_range: Vec<&Arc<RunRecord>> = runs.iter().filter(|run| self.range.contains(run, now, day_start_ms())).collect();
        let selected = Filter::ALL.iter().position(|filter| *filter == self.filter);
        let mut seg = Segmented::new("runs-filter").selected(selected);
        for filter in Filter::ALL {
            let n = in_range.iter().filter(|run| filter.matches(run, live.contains_key(&run.head.id))).count();
            seg = seg.item_with(format!("{} {n}", filter.label()), None, None, None);
        }
        let this = cx.weak_entity();
        let seg = seg.on_select(move |ix, _, cx| {
            let _ = this.update(cx, |view, cx| {
                view.filter = Filter::ALL[ix];
                view.shown = PAGE;
                cx.notify();
            });
        });
        h_flex()
            .w_full()
            .gap(px(10.))
            .child(seg)
            .when(self.filter == Filter::Tries, |this| {
                this.child(div().text_size(px(11.5)).text_color(t.text_muted).child("Tries run on a copy of your files"))
            })
            .child(div().flex_1())
            .child(
                h_flex()
                    .w(px(240.))
                    .h(px(32.))
                    .gap(px(7.))
                    .px(px(10.))
                    .rounded(px(7.))
                    .bg(t.input_bg)
                    .border_1()
                    .border_color(t.border_default)
                    .child(Icon::new(IconName::Search).size(px(14.)).text_color(t.text_muted))
                    .child(div().flex_1().min_w_0().child(Input::new(&self.search).appearance(false).px_0().py_0().text_size(px(12.5)))),
            )
            .child(
                h_flex()
                    .id("runs-range")
                    .gap(px(6.))
                    .py(px(4.))
                    .pl(px(10.))
                    .pr(px(8.))
                    .rounded(px(6.))
                    .bg(t.surface_subtle)
                    .border_1()
                    .border_color(t.border_default)
                    .cursor_pointer()
                    .child(div().text_size(px(12.5)).text_color(t.text).child(self.range.label()))
                    .child(Icon::new(IconName::ChevronDown).size(px(14.)).text_color(t.text_muted))
                    .on_click(cx.listener(|this, event: &ClickEvent, window, cx| this.open_range(event.position(), window, cx))),
            )
    }

    fn render_row(&self, run: &Arc<RunRecord>, live: bool, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let status = run.status(live);
        let (ended, tone) = run.ended_text(live);
        let selected = self.selected.as_deref() == Some(run.head.id.as_str());
        let icon = status_icon(status, t);
        let by = &run.head.by;
        let by_icon = match by {
            runs::StartedBy::Task => IconName::ListChecks,
            runs::StartedBy::TryIt => IconName::Play,
            runs::StartedBy::PrComment { .. } | runs::StartedBy::PullRequest { .. } => IconName::GitPullRequest,
            runs::StartedBy::Merge { .. } => IconName::GitMerge,
            runs::StartedBy::Issue { .. } => IconName::CircleDot,
            runs::StartedBy::Schedule => IconName::Clock,
            runs::StartedBy::FileSave => IconName::Save,
        };
        let cell = |width: f32| div().flex_none().w(px(width)).flex().items_center();
        let right = |width: f32| div().flex_none().w(px(width)).flex().items_center().justify_end();
        let (open, menu_run) = (run.clone(), run.clone());
        h_flex()
            .id(SharedString::from(format!("run-row-{}", run.head.id)))
            .w_full()
            .h(px(40.))
            .flex_none()
            .gap(px(12.))
            .px(px(12.))
            .rounded(px(7.))
            .cursor_pointer()
            .when(selected, |this| this.bg(with_alpha(t.blue, 0x24)))
            .when(!selected, |this| this.hover(|this| this.bg(t.surface_hover)))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                // Enter replays the picked run and Escape closes Compare: both need the tab focused.
                this.focus.focus(window, cx);
                if event.click_count() >= 2 {
                    if let Some(session) = Self::live(cx).remove(&open.head.id) {
                        this.start_live(session, open.head.id.clone(), window, cx);
                    } else {
                        this.start_replay(open.clone(), cx);
                    }
                } else {
                    this.select(&open, cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.selected = Some(menu_run.head.id.clone());
                    this.open_menu(menu_run.clone(), event.position, window, cx);
                }),
            )
            .child(cell(22.).child(icon))
            .child(
                cell(40.).child(
                    div()
                        .text_size(px(12.))
                        .font_family(crate::theme::MONO_FONT)
                        .text_color(t.text_muted)
                        .child(format!("#{}", run.head.number)),
                ),
            )
            .child(
                div().flex_1().min_w(px(140.)).flex().items_center().child(
                    h_flex()
                        .min_w_0()
                        .gap(px(6.))
                        .when(run.head.try_run, |this| {
                            this.child(
                                div()
                                    .px(px(5.))
                                    .rounded(px(4.))
                                    .bg(with_alpha(t.blue, 0x29))
                                    .text_size(px(10.5))
                                    .text_color(t.blue)
                                    .child("try"),
                            )
                        })
                        .child(div().min_w_0().truncate().text_size(px(12.5)).text_color(t.text).child(run.head.asked.clone())),
                ),
            )
            .child(cell(112.).child(div().text_size(px(12.)).text_color(t.text_secondary).child(when(run.head.started_at))))
            .child(right(68.).child(div().text_size(px(12.)).text_color(t.text_secondary).child(runs::took(run.took_ms(), live))))
            .child(right(58.).child(div().text_size(px(12.)).text_color(t.text).child(runs::money(run.cost()))))
            .child(
                div()
                    .flex_1()
                    .min_w(px(110.))
                    .max_w(px(240.))
                    .flex()
                    .items_center()
                    .child(div().min_w_0().truncate().text_size(px(12.)).text_color(tone_color(tone, status, t)).child(ended)),
            )
            .child(
                cell(92.).child(
                    h_flex()
                        .min_w_0()
                        .gap(px(5.))
                        .child(Icon::new(by_icon).flex_none().size(px(15.)).text_color(t.text_muted))
                        .child(div().min_w_0().truncate().text_size(px(12.)).text_color(t.text_muted).child(by.label())),
                ),
            )
            .into_any_element()
    }

    fn render_table(
        &self,
        rows: &[Arc<RunRecord>],
        live: &HashMap<String, Entity<crate::agents::AgentSession>>,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let head = |label: &str, width: f32, end: bool| {
            div()
                .flex_none()
                .w(px(width))
                .flex()
                .when(end, |this| this.justify_end())
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.text_muted)
                .child(label.to_owned())
        };
        v_flex()
            .w_full()
            .gap(px(1.))
            .child(
                h_flex()
                    .w_full()
                    .h(px(30.))
                    .flex_none()
                    .gap(px(12.))
                    .px(px(12.))
                    .border_b_1()
                    .border_color(t.border_subtle)
                    .child(head("", 22., false))
                    .child(head("Run", 40., false))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(140.))
                            .flex()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text_muted)
                            .child("What it was asked"),
                    )
                    .child(head("Started", 112., false))
                    .child(head("Took", 68., true))
                    .child(head("Cost", 58., true))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(110.))
                            .max_w(px(240.))
                            .flex()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text_muted)
                            .child("Ended"),
                    )
                    .child(head("Source", 92., false)),
            )
            .children(rows.iter().take(self.shown).map(|run| self.render_row(run, live.contains_key(&run.head.id), t, cx)))
    }

    fn render_detail(&self, run: &Arc<RunRecord>, live: bool, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let status = run.status(live);
        let (ended, tone) = run.ended_text(live);
        let short = ended.split(" · ").next().unwrap_or("").to_owned();
        let short = lower_first(&short);
        let flow = run.flow();
        let steps: Vec<runs::Step> = run.steps().into_iter().filter(|step| step.kind != StepKind::Report).collect();
        let story = run.story();
        let again_node = run
            .at_node()
            .filter(|_| matches!(status, Status::Failed | Status::Stopped | Status::Paused))
            .or_else(|| steps.iter().rev().find(|step| step.kind == StepKind::Agent).map(|step| step.node.clone()));
        let again_name = again_node.as_deref().map(|node| run.name(&run.names(), node));
        let session = run.session().and_then(|id| super::session_of(&id, cx));
        let head = v_flex()
            .w_full()
            .gap(px(6.))
            .py(px(14.))
            .px(px(16.))
            .border_b_1()
            .border_color(t.border_subtle)
            .child(
                h_flex()
                    .gap(px(7.))
                    .child(status_icon(status, t))
                    .child(
                        div()
                            .text_size(px(14.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text)
                            .child(format!("Run #{}", run.head.number)),
                    )
                    .child(div().text_size(px(12.)).text_color(tone_color(tone, status, t)).child(short)),
            )
            .child(div().w_full().text_size(px(12.5)).text_color(t.text_secondary).child(run.head.asked.clone()))
            .child(div().text_size(px(11.5)).text_color(t.text_muted).child(format!(
                "{} · {} · {}",
                when(run.head.started_at),
                runs::took(run.took_ms(), live),
                runs::money(run.cost())
            )));
        let graph = div()
            .w_full()
            .pt(px(14.))
            .px(px(12.))
            .pb(px(12.))
            .border_b_1()
            .border_color(t.border_subtle)
            .child(super::replay::mini_graph(run, t));
        let each = v_flex()
            .w_full()
            .py(px(10.))
            .px(px(16.))
            .border_b_1()
            .border_color(t.border_subtle)
            .child(div().pb(px(4.)).text_size(px(11.5)).font_weight(FontWeight::MEDIUM).text_color(t.text_secondary).child("Each step"))
            .children(steps.iter().map(|step| {
                let bad = matches!(step.mark, Mark::Failed | Mark::Paused);
                h_flex()
                    .w_full()
                    .gap(px(7.))
                    .py(px(5.))
                    .child(if bad {
                        Icon::new(IconName::TriangleAlert).size(px(12.)).text_color(t.red).into_any_element()
                    } else if step.mark == Mark::Done {
                        Icon::new(IconName::Check).size(px(14.)).text_color(t.green).into_any_element()
                    } else {
                        crate::kit::spinner(14., t.blue).into_any_element()
                    })
                    .child(crate::kit::dot(node_hue(flow.as_ref(), &step.node, t)).size(px(7.)))
                    .child(div().flex_none().text_size(px(12.5)).text_color(t.text).child(step.name.clone()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(11.5))
                            .text_color(if bad { t.red } else { t.text_muted })
                            .child(step.note.clone()),
                    )
                    .when(step.cost > 0., |this| {
                        this.child(div().flex_none().text_size(px(11.5)).text_color(t.text_secondary).child(runs::money(step.cost)))
                    })
            }));
        let what = (!story.is_empty()).then(|| {
            v_flex()
                .w_full()
                .gap(px(6.))
                .py(px(12.))
                .px(px(16.))
                .child(div().text_size(px(11.5)).font_weight(FontWeight::MEDIUM).text_color(t.text_secondary).child("What happened"))
                .child(div().w_full().text_size(px(12.)).line_height(px(18.)).text_color(t.text_secondary).child(story))
        });
        let replay_run = run.clone();
        let live_session = live.then(|| Self::live(cx).remove(&run.head.id)).flatten();
        let live_run_id = run.head.id.clone();
        let again = again_node.clone().zip(again_name.clone()).map(|(node, name)| {
            let run = run.clone();
            Btn::new("detail-run-again", format!("Run again from {name}")).on_click(cx.listener(move |this, _, _, cx| {
                this.again = Some(Again { run: run.clone(), node: node.clone(), model: None, save: false });
                cx.notify();
            }))
        });
        let primary_btn = if let Some(live_session) = live_session {
            h_flex()
                .id("detail-watch-live")
                .gap(px(6.))
                .py(px(3.))
                .px(px(9.))
                .rounded(px(6.))
                .bg(t.accent)
                .cursor_pointer()
                .child(crate::kit::spinner(12., t.on_accent))
                .child(div().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).text_color(t.on_accent).child("Watch live"))
                .on_click(cx.listener(move |this, _, window, cx| this.start_live(live_session.clone(), live_run_id.clone(), window, cx)))
        } else {
            h_flex()
                .id("detail-replay")
                .gap(px(5.))
                .py(px(3.))
                .px(px(9.))
                .rounded(px(6.))
                .bg(t.accent)
                .cursor_pointer()
                .child(Icon::new(IconName::Play).size(px(15.)).text_color(t.on_accent))
                .child(div().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).text_color(t.on_accent).child("Replay this run"))
                .on_click(cx.listener(move |this, _, _, cx| this.start_replay(replay_run.clone(), cx)))
        };
        let actions = v_flex()
            .w_full()
            .gap(px(8.))
            .pt(px(12.))
            .px(px(16.))
            .pb(px(14.))
            .border_t_1()
            .border_color(t.border_subtle)
            .child(h_flex().child(primary_btn))
            .child(h_flex().w_full().gap(px(8.)).children(again).child(div().flex_1()).child(
                Btn::new("detail-open-task", "Open task").disabled(session.is_none()).on_click(move |_, window, cx| {
                    if let Some(session) = session.clone() {
                        super::open_task(session, window, cx);
                    }
                }),
            ));
        v_flex()
            .id("run-detail")
            .w(px(320.))
            .h_full()
            .flex_none()
            .bg(t.chrome_bg)
            .border_l_1()
            .border_color(t.border_subtle)
            .child(head)
            .child(graph)
            .child(each)
            .children(what)
            .child(div().flex_1())
            .child(actions)
            .into_any_element()
    }

    fn render_empty(&self, t: &Tokens) -> AnyElement {
        let flow = self.flow.clone();
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap(px(8.))
            .bg(t.panel_bg)
            .child(
                div()
                    .size(px(32.))
                    .rounded(px(16.))
                    .bg(t.surface_subtle)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(Icon::new(IconName::RotateCcwClock).size(px(15.)).text_color(t.text_secondary)),
            )
            .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("No runs yet"))
            .child(
                div()
                    .w(px(320.))
                    .text_center()
                    .text_size(px(12.))
                    .line_height(px(17.))
                    .text_color(t.text_muted)
                    .child("When this flow runs, from a task, a PR comment or Try it, each run shows up here to replay."),
            )
            .child(
                h_flex()
                    .id("runs-try-sample")
                    .mt(px(6.))
                    .gap(px(5.))
                    .py(px(3.))
                    .px(px(9.))
                    .rounded(px(6.))
                    .bg(t.accent)
                    .cursor_pointer()
                    .child(Icon::new(IconName::Play).size(px(13.)).text_color(t.on_accent))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.on_accent)
                            .child("Try it with a sample request"),
                    )
                    .on_click(move |_, window, cx| try_sample(&flow, window, cx)),
            )
            .into_any_element()
    }

    /// Compare two runs (sheet 154744): a 660-wide card, a row per step, the
    /// rows that went differently tinted yellow. A click outside it or Escape
    /// closes it.
    fn render_compare(&self, a: &Arc<RunRecord>, b: &Arc<RunRecord>, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let rows = runs::compare(a, b);
        let note = runs::compare_note(a, b);
        let flow = a.flow();
        let names = a.names();
        let head_cell = |run: &Arc<RunRecord>| {
            let status = run.status(false);
            h_flex().flex_1().min_w_0().gap(px(6.)).child(status_icon(status, t)).child(
                div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(format!(
                    "#{} · {} · {}",
                    run.head.number,
                    runs::money(run.cost()),
                    runs::took(run.took_ms(), false)
                )),
            )
        };
        let line = || h_flex().w_full().h(px(34.)).flex_none().px(px(12.)).gap(px(10.)).border_b_1().border_color(t.border_subtle);
        let card = v_flex()
            .id("runs-compare")
            .w(px(660.))
            .rounded(px(10.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(t.border_subtle)
            .shadow(vec![t.drop_shadow(14., 36., 0xb0)])
            .overflow_hidden()
            .child(
                line()
                    .h(px(38.))
                    .child(div().size(px(7.)).flex_none())
                    .child(div().w(px(110.)).flex_none().text_size(px(11.5)).text_color(t.text_muted).child("Step"))
                    .child(head_cell(a))
                    .child(head_cell(b)),
            )
            .children(rows.into_iter().map(|row| {
                let node = names.iter().find(|(_, name)| **name == row.name).map(|(node, _)| node.clone()).unwrap_or_default();
                let cell = |text: String, tone: Tone| {
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(12.))
                        .text_color(if tone == Tone::Bad { t.red } else { t.text_secondary })
                        .child(text)
                };
                line()
                    .when(row.differs, |this| this.bg(with_alpha(t.yellow, 0x0f)))
                    .child(crate::kit::dot(node_hue(flow.as_ref(), &node, t)).size(px(7.)).flex_none())
                    .child(div().w(px(110.)).flex_none().truncate().text_size(px(12.5)).text_color(t.text).child(row.name.clone()))
                    .child(cell(row.a, row.a_tone))
                    .child(cell(row.b, row.b_tone))
            }))
            .child(
                h_flex()
                    .w_full()
                    .gap(px(7.))
                    .py(px(10.))
                    .px(px(12.))
                    .child(Icon::new(IconName::Lightbulb).size(px(14.)).text_color(t.yellow))
                    .child(div().flex_1().text_size(px(12.)).line_height(px(17.)).text_color(t.text_secondary).child(note)),
            )
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        div()
            .id("runs-compare-backdrop")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.compare = None;
                    cx.notify();
                }),
            )
            .child(card.occlude())
            .into_any_element()
    }

    fn render_again(&self, again: &Again, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let run = &again.run;
        let names = run.names();
        let flow = run.flow();
        let name = run.name(&names, &again.node);
        let kept = runs::kept_before(run, &again.node);
        let current =
            super::find(flow.as_ref(), &again.node).and_then(|node| node.kind.agent()).map(|agent| agent.model.clone()).unwrap_or_default();
        let picked = again.model.as_deref().map(super::model_name);
        let cost = run.steps().into_iter().find(|step| step.node == again.node).map(|step| step.cost).filter(|cost| *cost > 0.);
        let is_agent = super::find(flow.as_ref(), &again.node).is_some_and(|node| node.kind.agent().is_some());
        let model_label = picked.clone().unwrap_or_else(|| super::model_name(&current));
        let in_use: Option<Arc<str>> = again
            .model
            .clone()
            .or_else(|| (!current.is_empty()).then(|| crate::flow_editor::geometry::strip_effort(current.trim()).into()));
        let card = v_flex()
            .w(px(316.))
            .gap(px(10.))
            .p(px(12.))
            .rounded(px(10.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(t.border_subtle)
            .shadow(vec![t.drop_shadow(14., 36., 0xb0)])
            .child(
                h_flex()
                    .w_full()
                    .gap(px(7.))
                    .child(Icon::new(IconName::RotateCcw).size(px(13.)).text_color(t.text))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text)
                            .child(format!("Run #{} again from {name}", run.head.number)),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .id("again-close")
                            .cursor_pointer()
                            .child(Icon::new(IconName::X).size(px(13.)).text_color(t.text_muted))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.again = None;
                                cx.notify();
                            })),
                    ),
            )
            .when(!kept.is_empty(), |this| {
                this.child(
                    v_flex()
                        .w_full()
                        .gap(px(4.))
                        .child(div().text_size(px(11.)).text_color(t.text_muted).child("Reused, not run again"))
                        .children(kept.iter().map(|step| {
                            h_flex()
                                .gap(px(6.))
                                .child(Icon::new(IconName::Check).size(px(12.)).text_color(t.green))
                                .child(crate::kit::dot(node_hue(flow.as_ref(), &step.node, t)).size(px(6.)))
                                .child(div().text_size(px(11.5)).text_color(t.text).child(step.name.clone()))
                                .child(div().text_size(px(11.)).text_color(t.text_muted).child(step.note.clone()))
                        })),
                )
            })
            .when(is_agent, |this| {
                this.child(
                    h_flex()
                        .w_full()
                        .gap(px(8.))
                        .child(div().text_size(px(11.5)).text_color(t.text).child(format!("{name} uses")))
                        .child(
                            h_flex()
                                .id("again-model")
                                .role(accesskit::Role::ComboBox)
                                .aria_label(format!("{name} uses {model_label}: change"))
                                .relative()
                                .gap(px(5.))
                                .py(px(3.))
                                .px(px(7.))
                                .rounded(px(6.))
                                .bg(t.surface_subtle)
                                .border_1()
                                .border_color(if picker::is_open("again-model", cx) { t.blue } else { t.border_default })
                                .cursor_pointer()
                                .child(div().text_size(px(11.5)).text_color(t.text).child(model_label.clone()))
                                .child(Icon::new(IconName::ChevronDown).size(px(12.)).text_color(t.text_muted))
                                .child(picker::anchor("again-model"))
                                .on_click(cx.listener(move |_, _, window, cx| {
                                    let this = cx.weak_entity();
                                    picker::Request::new("again-model", in_use.clone()).tools().open(window, cx, move |model, _, _, cx| {
                                        let _ = this.update(cx, |view, cx| {
                                            if let Some(again) = &mut view.again {
                                                again.model = Some(model);
                                            }
                                            cx.notify();
                                        });
                                    });
                                })),
                        )
                        .when(picked.is_some() && !current.is_empty(), |this| {
                            this.child(
                                div().text_size(px(11.)).text_color(t.text_muted).child(format!("was {}", super::model_name(&current))),
                            )
                        })
                        .child(div().flex_1())
                        .children(
                            cost.map(|cost| {
                                div().text_size(px(11.)).text_color(t.text_muted).child(format!("about {}", runs::money(cost)))
                            }),
                        ),
                )
            })
            .child(
                h_flex().gap(px(6.)).child(Icon::new(IconName::Lock).size(px(12.)).text_color(t.text_muted)).child(
                    div().text_size(px(11.)).text_color(t.text_muted).child("Runs on a copy. Your files change only if you keep it."),
                ),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap(px(6.))
                    .when(is_agent && picked.is_some(), |this| {
                        let save = again.save;
                        this.child(
                            h_flex()
                                .id("again-save")
                                .gap(px(6.))
                                .cursor_pointer()
                                .child(div().size(px(13.)).rounded(px(3.)).border_1().border_color(t.border_strong).when(save, |this| {
                                    this.bg(t.accent).child(Icon::new(IconName::Check).size(px(11.)).text_color(t.on_accent))
                                }))
                                .child(
                                    div().text_size(px(11.)).text_color(t.text_secondary).child(format!("Save {model_label} to the flow")),
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(again) = &mut this.again {
                                        again.save = !again.save;
                                    }
                                    cx.notify();
                                })),
                        )
                    })
                    .child(div().flex_1())
                    .child(Btn::new("again-cancel", "Cancel").small().on_click(cx.listener(|this, _, _, cx| {
                        this.again = None;
                        cx.notify();
                    })))
                    .child(Btn::new("again-run", "Run").icon(IconName::Play).primary().small().on_click(cx.listener(
                        |this, _, window, cx| {
                            if let Some(again) = this.again.take() {
                                run_again(&again.run, &again.node, again.model.clone(), again.save, window, cx);
                            }
                            cx.notify();
                        },
                    ))),
            );
        overlay(card, t)
    }
}

impl Render for RunsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.drawn = true;
        self.consume_open_request(window, cx);
        let t = tokens(cx);
        let menu = self.menu.as_ref().map(|(menu, _)| menu_overlay(menu, cx).into_any_element());
        if let Some(live_view) = &self.live_view {
            return div().size_full().relative().child(live_view.clone()).children(menu).into_any_element();
        }
        if let Some(replay) = &self.replay {
            let again = self.again.clone().map(|again| self.render_again(&again, &t, cx));
            return div().size_full().relative().child(replay.clone()).children(again).children(menu).into_any_element();
        }
        let live = Self::live(cx);
        let flow_live: Vec<(String, Entity<crate::agents::AgentSession>)> = live
            .iter()
            .filter(|(_, session)| session.read(cx).flow().is_some_and(|fv| fv.id.as_ref() == self.flow.as_str()))
            .map(|(id, s)| (id.clone(), s.clone()))
            .collect();
        if self.loaded && self.runs.is_empty() && flow_live.is_empty() {
            return self.render_empty(&t);
        }
        let rows = self.visible(&live, cx);
        let in_range: Vec<Arc<RunRecord>> = {
            let now = chrono::Utc::now().timestamp_millis();
            self.runs.iter().filter(|run| self.range.contains(run, now, day_start_ms())).cloned().collect()
        };
        let selected = self.selected.as_ref().and_then(|id| self.runs.iter().find(|run| run.head.id == *id)).cloned();
        let more = rows.len().saturating_sub(self.shown);
        let picking = self.comparing.as_ref().and_then(|id| self.runs.iter().find(|run| run.head.id == *id)).map(|run| run.head.number);
        let live_banners: Vec<AnyElement> = flow_live
            .into_iter()
            .enumerate()
            .map(|(ix, (run_id, session))| {
                let s_ref = session.read(cx);
                let prompt = s_ref.initial_prompt_preview().map(str::to_owned).unwrap_or_else(|| s_ref.title().to_string());
                let elapsed = s_ref
                    .flow()
                    .and_then(|f| f.run.as_ref())
                    .map(|r| crate::display_fmt::format_spaced_elapsed(r.elapsed(std::time::Instant::now())))
                    .unwrap_or_default();
                let cost = s_ref.flow().and_then(|f| f.run.as_ref()).map(|r| r.spent_usd).unwrap_or(0.);
                let meta = if cost > 0. { format!("{elapsed} · {}", runs::money(cost)) } else { elapsed };
                h_flex()
                    .id(("runs-live-banner", ix))
                    .w_full()
                    .gap(px(10.))
                    .py(px(10.))
                    .px(px(14.))
                    .rounded(px(9.))
                    .bg(with_alpha(t.blue, 0x16))
                    .border_1()
                    .border_color(with_alpha(t.blue, 0x44))
                    .child(crate::kit::spinner(14., t.blue))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(
                                h_flex()
                                    .gap(px(6.))
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(t.text)
                                            .child("Running live"),
                                    )
                                    .child(div().text_size(px(11.5)).text_color(t.text_muted).child(meta)),
                            )
                            .child(div().truncate().text_size(px(12.)).text_color(t.text_secondary).child(prompt)),
                    )
                    .child(Btn::new(("runs-live-watch", ix), "Watch live").icon(IconName::Play).primary().small().on_click(cx.listener(
                        move |this, _, window, cx| {
                            this.start_live(session.clone(), run_id.clone(), window, cx);
                        },
                    )))
                    .into_any_element()
            })
            .collect();
        let list = v_flex()
            .id("runs-list")
            .flex_1()
            .min_w_0()
            .h_full()
            .gap(px(14.))
            .pt(px(18.))
            .px(px(20.))
            .pb(px(16.))
            .bg(t.panel_bg)
            .overflow_y_scroll()
            .children(live_banners)
            .child(self.render_stats(&in_range, &live, &t))
            .child(self.render_filters(&self.runs.clone(), &live, &t, cx))
            .when_some(picking, |this, number| {
                this.child(
                    h_flex()
                        .w_full()
                        .gap(px(8.))
                        .py(px(6.))
                        .px(px(10.))
                        .rounded(px(7.))
                        .bg(with_alpha(t.blue, 0x14))
                        .child(Icon::new(IconName::Columns2).size(px(13.)).text_color(t.blue))
                        .child(div().text_size(px(12.)).text_color(t.text).child(format!("Pick a run to compare with #{number}")))
                        .child(div().flex_1())
                        .child(Btn::new("compare-cancel", "Cancel").small().on_click(cx.listener(|this, _, _, cx| {
                            this.comparing = None;
                            cx.notify();
                        }))),
                )
            })
            .child(self.render_table(&rows, &live, &t, cx))
            .child(div().flex_1())
            .child(
                h_flex()
                    .w_full()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(t.text_muted)
                            .child(format!("Runs are kept for {} days on this computer.", runs::KEEP_DAYS)),
                    )
                    .child(div().flex_1())
                    .when(more > 0, |this| {
                        this.child(
                            div()
                                .id("runs-show-more")
                                .text_size(px(12.))
                                .text_color(t.blue)
                                .cursor_pointer()
                                .child(format!("Show {} more", more.min(PAGE)))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.shown += PAGE;
                                    cx.notify();
                                })),
                        )
                    }),
            );
        let detail = selected.map(|run| {
            let live = live.contains_key(&run.head.id);
            self.render_detail(&run, live, &t, cx)
        });
        let compare = self.compare.clone().map(|(a, b)| self.render_compare(&a, &b, &t, cx));
        let again = self.again.clone().map(|again| self.render_again(&again, &t, cx));
        h_flex()
            .id("flow-runs")
            .key_context("FlowRuns")
            .track_focus(&self.focus)
            .size_full()
            .relative()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| match event.keystroke.key.as_str() {
                "enter" => {
                    if let Some(run) = this.selected.as_ref().and_then(|id| this.runs.iter().find(|run| run.head.id == *id)).cloned() {
                        this.start_replay(run, cx);
                    }
                }
                "escape" => {
                    this.compare = None;
                    this.again = None;
                    this.comparing = None;
                    cx.notify();
                }
                _ => {}
            }))
            .child(list)
            .children(detail)
            .children(compare)
            .children(again)
            .children(menu)
            .into_any_element()
    }
}

/// A card in the middle of the tab, over the list.
fn overlay(card: Div, _t: &Tokens) -> AnyElement {
    div().absolute().top_0().left_0().size_full().flex().items_center().justify_center().child(card.occlude()).into_any_element()
}

fn lower_first(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_lowercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// The list's icon for a run.
pub fn status_icon(status: Status, t: &Tokens) -> AnyElement {
    match status {
        Status::Waiting => Icon::new(IconName::Eye).size(px(15.)).text_color(t.yellow).into_any_element(),
        Status::Stopped => Icon::new(IconName::Square).size(px(13.)).text_color(t.text_muted).into_any_element(),
        Status::Finished => Icon::new(IconName::CircleCheck).size(px(12.)).text_color(t.green).into_any_element(),
        Status::Failed | Status::Paused => Icon::new(IconName::TriangleAlert).size(px(12.)).text_color(t.red).into_any_element(),
        Status::Running => crate::kit::spinner(13., t.blue).into_any_element(),
    }
}

fn tone_color(tone: Tone, status: Status, t: &Tokens) -> Hsla {
    match tone {
        Tone::Bad => t.red,
        Tone::Needs => t.yellow,
        Tone::Good => t.green,
        Tone::Plain if status == Status::Stopped => t.text_muted,
        Tone::Plain => t.text_secondary,
    }
}

/// How a run of `flow` is started: a saved flow by id, else the project's
/// `.dove/flows` file that has it.
fn flow_choice(flow: &FlowId, cx: &App) -> FlowChoice {
    let root = cx.try_global::<crate::panes::PaneDeps>().map(|deps| deps.project.read(cx).root().to_path_buf());
    if let Some(dir) = super::agent_dir()
        && let dove_flow::store::Whereabouts::Project(path) = dove_flow::FlowStore::open(&dir).locate(root.as_deref(), flow)
    {
        return FlowChoice::File(path);
    }
    FlowChoice::Saved(flow.as_str().into())
}

/// "Run again with the same request": a new task on the flow, asked the same.
fn same_request(run: &RunRecord, window: &mut Window, cx: &mut App) {
    let choice = match flow_choice(&run.head.flow, cx) {
        FlowChoice::Saved(id) if run.head.try_run => FlowChoice::TestRun { flow: id, post: false, file: None },
        // A project flow's try is a try too.
        FlowChoice::File(path) if run.head.try_run => {
            FlowChoice::TestRun { flow: run.head.flow.as_str().into(), post: false, file: Some(path) }
        }
        other => other,
    };
    if let Some(session) =
        crate::tasks::start_on_flow(run.head.asked.clone(), Vec::new(), crate::tasks::StartOptions::default(), Some(choice), window, cx)
    {
        super::open_task(session, window, cx);
    }
}

/// What a try asks when you don't say: a small job of the project's own.
pub const SAMPLE_REQUEST: &str = "Try this flow on a small, real example from this project and report what each step did.";

/// Try it with a sample request (No runs yet).
fn try_sample(flow: &FlowId, window: &mut Window, cx: &mut App) {
    let choice = match flow_choice(flow, cx) {
        FlowChoice::Saved(id) => FlowChoice::TestRun { flow: id, post: false, file: None },
        FlowChoice::File(path) => FlowChoice::TestRun { flow: flow.as_str().into(), post: false, file: Some(path) },
        other => other,
    };
    if let Some(session) =
        crate::tasks::start_on_flow(SAMPLE_REQUEST.to_owned(), Vec::new(), crate::tasks::StartOptions::default(), Some(choice), window, cx)
    {
        super::open_task(session, window, cx);
    }
}

/// A branch name for a run again ("flow-run-21-again-coder").
pub fn again_branch(number: u32, step: &str) -> String {
    let slug: String = step.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let slug = slug.split('-').filter(|part| !part.is_empty()).collect::<Vec<_>>().join("-");
    format!("flow-run-{number}-again-{slug}")
}

/// The trigger a run again starts from: On prompt, else the flow's first
/// trigger (a flow a pull request starts).
fn again_trigger(flow: &dove_flow::Flow) -> Option<String> {
    let triggers = || flow.graph.nodes.iter().filter(|node| node.kind.is_trigger());
    let trigger = triggers().find(|node| matches!(node.kind, dove_flow::NodeKind::OnPrompt)).or_else(|| triggers().next())?;
    Some(trigger.id.as_str().to_owned())
}

/// `branch`, or `branch-2`, `branch-3`… when a run again from the same step
/// made it already (blocking).
fn free_branch(root: &std::path::Path, branch: &str) -> String {
    let taken = |name: &str| {
        let mut command = std::process::Command::new("git");
        command.arg("-C").arg(root).args(["rev-parse", "--verify", "--quiet", &format!("refs/heads/{name}")]);
        dove_os::spawn::quiet(&mut command);
        command.output().is_ok_and(|out| out.status.success())
    };
    (1..100)
        .map(|n| if n == 1 { branch.to_owned() } else { format!("{branch}-{n}") })
        .find(|name| !taken(name))
        .unwrap_or_else(|| branch.to_owned())
}

/// "Run again from a step": a task in a worktree of its own (a copy of the
/// files), on the flow, starting at `node` with the earlier steps' work;
/// `model` for that step (saved to the flow when `save`).
fn run_again(run: &Arc<RunRecord>, node: &str, model: Option<Arc<str>>, save: bool, window: &mut Window, cx: &mut App) {
    // Saved to the flow (one of yours or the project's, an agent in a team
    // too). This run takes the model either way: the copy it runs in may
    // not have the save, and a save that failed is said in a notice.
    if let Some(model) = model.as_ref().filter(|_| save) {
        let model = model.to_string();
        super::trouble::save_flow(
            run,
            |flow| {
                for agent in super::paused::agents_at(flow, node) {
                    agent.model.clone_from(&model);
                }
            },
            window,
            cx,
        );
    }
    let Some(root) = cx.try_global::<crate::panes::PaneDeps>().map(|deps| deps.project.read(cx).root().to_path_buf()) else { return };
    let Some(trigger) = run.flow().as_ref().and_then(again_trigger) else {
        crate::workspace::notify(
            window,
            cx,
            crate::project::NoticeLevel::Error,
            "This flow has nothing to start it from: add a trigger.".to_owned(),
        );
        return;
    };
    let name = run.name(&run.names(), node);
    let branch = again_branch(run.head.number, &name);
    let choice = flow_choice(&run.head.flow, cx);
    let payload = TriggerPayload {
        text: run.head.asked.clone(),
        files: Vec::new(),
        data: Some(serde_json::json!({ "againFrom": { "run": run.head.id, "node": node, "model": model.as_deref() } })),
    };
    let made =
        cx.background_executor().spawn({
            let branch = branch.clone();
            async move {
                crate::shell::branches::create_worktree(&root, &free_branch(&root, &branch), &crate::shell::branches::task_trees(&root))
            }
        });
    window
        .spawn(cx, async move |cx| {
            let made = made.await;
            let _ = cx.update(|window, cx| match made {
                Ok(tree) => {
                    let store = crate::agents::AgentStore::global(cx);
                    let Some(info) = store.read(cx).startable().cloned() else { return };
                    crate::tasks::init(cx);
                    if let Some(left_out) = tree.left_out {
                        crate::workspace::notify(window, cx, crate::project::NoticeLevel::Info, left_out.to_string());
                    }
                    let session = store.update(cx, |store, cx| store.start_with_flow(&info, tree.path, choice, cx));
                    session.update(cx, |session, cx| session.fire(trigger.as_str().into(), payload, cx));
                    super::open_task(session, window, cx);
                }
                Err(error) => {
                    crate::workspace::notify(window, cx, crate::project::NoticeLevel::Error, format!("Couldn't start {branch}: {error}"))
                }
            });
        })
        .detach();
}

/// Local midnight that began today, in Unix milliseconds.
fn day_start_ms() -> i64 {
    let today = chrono::Local::now().date_naive().and_hms_opt(0, 0, 0).unwrap_or_default();
    today.and_local_timezone(chrono::Local).earliest().map_or(0, |at| at.timestamp_millis())
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use super::*;

    #[test]
    fn a_run_agains_branch_is_a_name_git_takes() {
        assert_eq!(again_branch(21, "Coder"), "flow-run-21-again-coder");
        assert_eq!(again_branch(3, "Run tests?"), "flow-run-3-again-run-tests");
        assert_eq!(lower_first("Failed at Run tests"), "failed at Run tests");
    }

    #[test]
    fn a_run_again_starts_from_the_flows_own_trigger() {
        // A flow a pull request starts has no On prompt.
        let mut flow = dove_flow::templates::template("blank").unwrap();
        let prompt = flow.graph.nodes.iter().find(|node| matches!(node.kind, dove_flow::NodeKind::OnPrompt)).unwrap().id.to_string();
        assert_eq!(again_trigger(&flow), Some(prompt));
        for node in &mut flow.graph.nodes {
            if matches!(node.kind, dove_flow::NodeKind::OnPrompt) {
                node.kind = dove_flow::NodeKind::OnPullRequest { branch: None };
                node.id = dove_flow::model::NodeId::new("pr");
            }
        }
        assert_eq!(again_trigger(&flow).as_deref(), Some("pr"));
        flow.graph.nodes.retain(|node| !node.kind.is_trigger());
        assert_eq!(again_trigger(&flow), None);
    }

    #[test]
    fn a_second_run_again_from_one_step_gets_a_branch_of_its_own() {
        let dir = std::env::temp_dir().join(format!("dove-run-again-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| {
            assert!(std::process::Command::new("git").arg("-C").arg(&dir).args(args).output().unwrap().status.success(), "git {args:?}")
        };
        git(&["init", "-q"]);
        git(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "start"]);
        assert_eq!(free_branch(&dir, "flow-run-21-again-coder"), "flow-run-21-again-coder");
        git(&["branch", "flow-run-21-again-coder"]);
        assert_eq!(free_branch(&dir, "flow-run-21-again-coder"), "flow-run-21-again-coder-2");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_open_request_handles_ended_live_runs_without_orphaning() {
        let flow = FlowId::new("flow-1");
        let other = FlowId::new("flow-other");
        let req = (flow.clone(), "run-1".to_owned(), OpenMode::Live);

        // Wrong flow: left untouched.
        assert_eq!(resolve_open_request(Some(&req), &other, true, false, false), OpenAction::Keep);
        // Still live: opens LiveRun immediately.
        assert_eq!(resolve_open_request(Some(&req), &flow, false, true, false), OpenAction::StartLive("run-1".into()));
        // Run ended before render, disk record already known: falls back directly to Replay.
        assert_eq!(resolve_open_request(Some(&req), &flow, false, false, true), OpenAction::StartReplay("run-1".into()));
        // Run ended before render and disk not loaded yet: downgrades to Replay so loaded_runs finishes/clears it.
        assert_eq!(resolve_open_request(Some(&req), &flow, false, false, false), OpenAction::DowngradeToReplay);
        // Run ended and disk loaded with no matching record: clears OpenRequest so Edit is never hijacked.
        assert_eq!(resolve_open_request(Some(&req), &flow, true, false, false), OpenAction::Clear);
        // Downgraded Replay request once disk finishes loading either opens Replay or clears.
        let downgraded = (flow.clone(), "run-1".to_owned(), OpenMode::Replay);
        assert_eq!(resolve_open_request(Some(&downgraded), &flow, true, false, true), OpenAction::StartReplay("run-1".into()));
        assert_eq!(resolve_open_request(Some(&downgraded), &flow, true, false, false), OpenAction::Clear);
    }

    #[test]
    fn open_mode_live_on_ended_run_clears_wants_runs_instead_of_hijacking_edit() {
        let flow = FlowId::new("flow-ended");
        let rec = RunRecord {
            head: runs::RunHead {
                id: "run-ended".into(),
                flow: flow.clone(),
                flow_name: "Demo".into(),
                number: 1,
                asked: "do thing".into(),
                by: runs::StartedBy::Task,
                try_run: false,
                session: None,
                started_at: 0,
                flow_file: String::new(),
                again_from: None,
            },
            events: Vec::new(),
        };

        let cx = gpui_test::TestAppContext::single();
        let (handle, runs_view) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(crate::theme::ThemeKey::dark(), cx);
            crate::agents::tests::install_store(cx);
            cx.default_global::<OpenRequest>().0 = Some((flow.clone(), "run-ended".to_owned(), OpenMode::Live));
            assert!(wants_runs(&flow, cx));

            let mut view = None;
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(1200.), px(800.))))),
                ..Default::default()
            };
            let handle = cx
                .open_window(options, |window, cx| {
                    let rv = cx.new(|cx| RunsView::new(flow.clone(), window, cx));
                    view = Some(rv.clone());
                    cx.new(|cx| gpui_kit::component::Root::new(rv, window, cx))
                })
                .expect("test window opens");
            (handle, view.expect("RunsView created"))
        });

        let mut vcx = gpui_test::VisualTestContext::from_window(handle.into(), &cx);
        vcx.update(|window, cx| {
            // Render before disk load finishes: live session is already gone,
            // so `OpenMode::Live` must downgrade instead of staying stuck live.
            let _ = window.draw(cx);
            assert_eq!(
                cx.try_global::<OpenRequest>().and_then(|r| r.0.as_ref()).map(|(_, _, mode)| *mode),
                Some(OpenMode::Replay),
                "ended live request downgrades to Replay until disk load finishes"
            );

            // Once disk runs load, it opens Replay and clears `wants_runs`.
            runs_view.update(cx, |view, cx| view.loaded_runs(vec![rec], cx));
            assert!(!wants_runs(&flow, cx), "wants_runs must clear so future Edit clicks stay on Edit");
            assert!(runs_view.read(cx).replay.is_some(), "ended live run falls back cleanly to Replay");
            assert_eq!(runs_view.read(cx).selected.as_deref(), Some("run-ended"));

            // If another `OpenMode::Live` arrives for a run that is neither live nor on disk
            // once `loaded == true`, rendering clears `OpenRequest` immediately.
            cx.default_global::<OpenRequest>().0 = Some((flow.clone(), "run-missing".to_owned(), OpenMode::Live));
            assert!(wants_runs(&flow, cx));
            let _ = window.draw(cx);
            assert!(!wants_runs(&flow, cx), "unresolvable ended live request must be cleared immediately");

            // `clear_request` clears pending requests for the target flow only.
            let other = FlowId::new("flow-other");
            cx.default_global::<OpenRequest>().0 = Some((flow.clone(), "run-gone".to_owned(), OpenMode::Live));
            clear_request(&other, cx);
            assert!(wants_runs(&flow, cx));
            clear_request(&flow, cx);
            assert!(!wants_runs(&flow, cx));
        });
    }
}
