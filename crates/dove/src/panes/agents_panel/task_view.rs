//! One task open: its chat, Plan card, requests and chat box. The agents
//! panel shows it under its header; the Agents tab's "task open" column
//! embeds it ([`Host::AgentsTab`]: no "ready to review" line, and the plan
//! links to its changes rather than to the Agents tab).
//!
//! A [`TaskView`] shows the task's own chat, or one agent's ("Click an
//! agent in the plan", [`TaskView::open_agent`]): that agent's transcript,
//! with what the plan gave it first; messages go to that agent only.
//!
//! Rewinding ("Chat · message interactions" rows 4–6) asks first, then
//! hides the message and everything after it and puts the message back in
//! the box. The files the dropped work changed go back too unless you keep
//! them. Until you send again the rewind can be undone; your next message
//! makes it final (the agent's context is cut there, then it gets the
//! message). The session holds it, so leaving the task keeps it; closing
//! the task or quitting dove undoes it. What the box holds unsent stays
//! with its task while another shows.

use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

use dove_agents::{Attachment, Item, NoticeLevel, Status};
use gpui_kit::assets::IconName;
use gpui_kit::base::TextSelection;
use gpui_kit::component::{
    Icon, h_flex,
    input::{InputEvent, TextareaState},
    text::{TextViewMotion, TextViewState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    CodeRef,
    chat::{self, From, Inputs, Reply, Row, Segment},
    model_menu::{ContextCard, chat_picker},
    steps::{CachedLog, ViewRow, expand_log_rows},
    symbol_picker::{SymbolPicker, SymbolPickerEvent},
};
use crate::{
    agents::{AgentSession, AgentSessionEvent, PendingRewind, put_back},
    changes::edits::{FileChanges, UndoPlan, apply_undo, count_from_now, turn_changes, undo_plan},
    chrome::confirm::Confirm,
    kit::{
        Btn, Control as _, Menu, MenuEvent, MenuItem, SelectionToolbarAction, markdown_fenced_code, menu_overlay, ring, selection_summary,
        selection_toolbar, selection_toolbar_origin,
    },
    panes::{
        PaneDeps,
        agent::{
            code_context::{Excerpt, Quote, Source},
            composer::{Composer, ComposerDeps, ComposerEvent, ContextView, Draft, TaskLook, has_attachable_file, quote_block},
        },
        explorer::DraggedEntries,
    },
    project::NoticeLevel as Level,
    tasks,
    theme::{Tokens, tokens, with_alpha},
    workspace::notify,
};

/// Where a task view is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Host {
    /// The Code view's agents panel.
    CodePanel,
    /// The Agents tab's open task.
    AgentsTab,
}

/// What the view tells its host.
#[derive(Clone, Debug)]
pub enum TaskViewEvent {
    /// Its header changes (an agent's chat opened or closed).
    Changed,
    /// The box's prompt is `/resume [text]` (`Some(text)`), or stopped
    /// being it: the host shows the chat history filtered by `text`.
    Resume(Option<String>),
    /// Enter on `/resume`: the host opens the chat its history highlights.
    ResumePick,
    /// `/btw [text]` submitted: fork this task into a side thread.
    Btw { text: String, attachments: Vec<Attachment> },
    /// "Promote to task" pressed in a `/btw` side thread.
    PromoteSideThread,
}

/// The message being edited in place.
pub(super) struct Editing {
    pub row: usize,
    pub item: usize,
    pub user: usize,
    pub input: Entity<TextareaState>,
    _subscription: Subscription,
}

/// The rewind being asked about.
pub(super) struct RewindDraft {
    pub row: usize,
    pub item: usize,
    pub user: usize,
    /// Undo the files the dropped work changed.
    pub undo_files: bool,
    pub files: Vec<FileChanges>,
}

/// Active highlight in the chat, driving the floating selection toolbar.
pub(super) struct ChatSelectionPopup {
    pub text: String,
    /// Fence language when the selection came wholly from a single code block.
    pub language: Option<String>,
    pub start: Point<Pixels>,
    pub end: Point<Pixels>,
    /// List vertical scroll offset at capture time so the toolbar moves with
    /// scroll and hides once scrolled off-screen.
    pub scroll_y: Pixels,
}

/// Maximum number of parsed markdown [`Reply`] entities kept resident per
/// [`TaskView`]. Older off-screen replies are evicted LRU and rebuilt lazily
/// if scrolled back into the viewport.
const MAX_CACHED_REPLIES: usize = 32;

/// How far past the bottom of the chat viewport content must extend before
/// the "Latest" jump button appears (absorbs sub-pixel rounding at the end).
const SCROLLED_UP_THRESHOLD: Pixels = px(2.);

/// Whether a bottom-aligned chat [`ListState`] is scrolled up from its end.
///
/// Unlike [`ListState::is_scrolled_to_end`], this works on virtualized lists
/// whose off-screen items have not been measured yet: only items from the
/// current scroll top to the end matter, and a `ListAlignment::Bottom` list
/// resting at its end has `logical_scroll_top().item_ix >= count`.
fn list_scrolled_up(list: &ListState, view_row_count: usize) -> bool {
    let count = list.item_count().min(view_row_count);
    if count == 0 {
        return false;
    }
    let viewport = list.viewport_bounds();
    if viewport.size.height <= px(0.) {
        return false;
    }
    let top = list.logical_scroll_top();
    if top.item_ix >= count {
        return false;
    }
    let last = count - 1;
    if let Some(bounds) = list.bounds_for_item(last) {
        return bounds.bottom() - viewport.bottom() > SCROLLED_UP_THRESHOLD;
    }
    // `last` is currently unmeasured (far past trailing overdraw, newly
    // appended while scrolled up, or remeasuring mid-stream). Adding
    // `max_offset` and `scroll_px_offset` cancels out all item heights above
    // `top` and leaves the known height remaining below the viewport bottom.
    let remaining = list.max_offset_for_scrollbar().y + list.scroll_px_offset_for_scrollbar().y;
    remaining > SCROLLED_UP_THRESHOLD || list.is_scrollbar_dragging()
}

/// Pure LRU helper for bounding cached reply items while keeping `keep`
/// resident.
fn evict_lru_keys<V>(map: &mut HashMap<usize, V>, use_ticks: &mut HashMap<usize, u64>, keep: usize, max_entries: usize) {
    while map.len() > max_entries {
        let victim = map.keys().copied().filter(|&k| k != keep).min_by_key(|k| use_ticks.get(k).copied().unwrap_or(0));
        let Some(victim) = victim else {
            break;
        };
        map.remove(&victim);
        use_ticks.remove(&victim);
    }
}

pub struct TaskView {
    pub(super) host: Host,
    pub(super) session: Entity<AgentSession>,
    pub(super) agent: Option<Arc<str>>,
    /// The agent's transcript while its chat shows.
    agent_session: Option<Entity<AgentSession>>,
    pub(super) composer: Entity<Composer>,
    pub(super) list: ListState,
    /// How wide the chat was last laid out. Rows read it here: they render
    /// while [`Self::list`] lays out, when asking it panics.
    pub(super) chat_width: Pixels,
    pub(super) rows: Vec<Row>,
    /// Virtualized rows fed to [`Self::list`]: each folded or non-log row is
    /// one [`ViewRow::Chat`], while an open [`Row::Log`] expands into its
    /// header, individual rail steps/groups, and footer.
    pub(super) view_rows: Vec<ViewRow>,
    /// Cached computed models for each [`Row::Log`], keyed by `(from, start)`,
    /// so scrolling never recomputes steps, edit line hashes, or folded chips.
    pub(super) log_cache: HashMap<(From, usize), CachedLog>,
    pub(super) replies: HashMap<usize, Reply>,
    /// Last-render tick per cached reply item, for LRU eviction.
    reply_use: HashMap<usize, u64>,
    reply_tick: u64,
    /// The work logs opened or folded by hand, by transcript and first
    /// item: else a log at work is open and a finished one folded.
    pub(super) logs_toggled: HashMap<(From, usize), bool>,
    /// The steps opened, by transcript and item.
    pub(super) open_steps: HashSet<(From, usize)>,
    /// Expanded guard steps in work logs, keyed by transcript and guard firing
    /// id (separate from `open_steps` because a guard shares `step.item` with
    /// the tool call it acted on).
    pub(super) open_guards: HashSet<(From, Arc<str>)>,
    /// Guard pause cards currently showing their expandable trigger details,
    /// keyed by approval id.
    pub(super) open_guard_pauses: HashSet<Arc<str>>,
    /// The kinds opened in long logs: transcript, the log's first item, kind.
    pub(super) open_groups: HashSet<(From, usize, SharedString)>,
    /// The long logs showing every step rather than their kinds.
    pub(super) all_steps: HashSet<(From, usize)>,
    /// The work logs currently filtered to show only failed steps.
    pub(super) failed_only: HashSet<(From, usize)>,
    /// The inline preview text and Markdown state of opened thoughts,
    /// selectable.
    pub(super) thought_texts: HashMap<(From, usize), (String, Entity<TextViewState>)>,
    /// Whether inherited parent rows above the `/btw` fork divider are expanded.
    pub(super) show_inherited: bool,
    /// Compaction dividers whose handoff notes are expanded (index into `compactions()`).
    pub(super) open_compactions: HashSet<usize>,
    /// Consecutive compaction groups currently expanded (first compaction index in the run).
    pub(super) open_compaction_groups: HashSet<usize>,
    /// What the box says while empty, as last set ([`Self::placeholder`]).
    placeholder: SharedString,
    /// Mermaid blocks showing their source instead of the diagram, by reply
    /// item and segment.
    pub(super) diagram_source: HashSet<(usize, usize)>,
    /// Whether long user messages start collapsed (mirrors
    /// `appearance.collapse_long_messages`).
    pub(super) collapse_user_messages: bool,
    /// Per-message expand/collapse overrides for `Row::User` (by item index):
    /// `true` = expanded, `false` = collapsed.
    pub(super) user_expanded: HashMap<usize, bool>,
    /// Per-message expand/collapse overrides for `Row::Said` (by source item
    /// index and ordinal within that item): `true` = expanded, `false` = collapsed.
    pub(super) said_expanded: HashMap<(usize, usize), bool>,
    pub(super) hovered: Option<usize>,
    pub(super) editing: Option<Editing>,
    pub(super) rewind: Option<RewindDraft>,
    /// A message that never left (its item).
    pub(super) unsent: Option<usize>,
    pub(super) feedback: HashMap<usize, bool>,
    pub(super) more_bounds: Rc<Cell<Bounds<Pixels>>>,
    pub(super) reply_menu: Option<usize>,
    /// The reply the box quotes ("Replying to …"): framed in the chat.
    pub(super) quoting: Option<String>,
    pub(super) step_hovered: Option<usize>,
    pub(super) step_menu: Option<usize>,
    pub(super) step_more_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// Where the plan card was painted this frame (`None`: it wasn't).
    pub(super) plan_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// Window bounds of the chat viewport, for positioning the selection toolbar.
    chat_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// Where a left-press began inside the chat, waiting for release to check selection.
    selection_press: Option<Point<Pixels>>,
    /// Floating toolbar shown over highlighted chat prose or code.
    selection_popup: Option<ChatSelectionPopup>,
    /// Window bounds of the painted floating selection toolbar.
    selection_toolbar_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// Window bounds of the painted "Latest" jump-to-bottom button.
    latest_button_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// Whether the plan card was out of the chat's view when last painted:
    /// the pinned plan shows.
    plan_away: Rc<Cell<bool>>,
    /// A row to scroll just far enough to show in full once it is laid
    /// out (the rewind's card under its message).
    reveal_row: Rc<Cell<Option<usize>>>,
    /// The height of the bar under your hovered message, when last painted.
    pub(super) bar_height: Rc<Cell<Pixels>>,
    menu: Option<(Entity<Menu>, Subscription)>,
    symbol_picker: Option<(Entity<SymbolPicker>, Subscription)>,
    context_card: bool,
    /// The unfinished changes the stopped agents saved, read once for the
    /// card under the log of each stop (by session and first item).
    pub(super) saved: HashMap<(EntityId, usize), Vec<dove_agent::isolation::SavedChange>>,
    /// Text to send once the rewind it waits for has landed.
    queued: Option<(String, Vec<Attachment>)>,
    /// What you wrote to each agent, by task and agent: its chat shows it
    /// where the agent read it (the runtime hands it over as the lead's).
    said: HashMap<(EntityId, Arc<str>), Vec<String>>,
    /// When the next redraw for a clock is due.
    redraw_due: Cell<Option<Instant>>,
    focus_handle: FocusHandle,
    session_subscriptions: Vec<Subscription>,
    /// Subscriptions for the currently inspected subagent worker chat, replaced
    /// on every `open_agent` switch so prior workers don't leak observers (#498).
    worker_subscriptions: Vec<Subscription>,
    /// The editor in front, watched for its selection.
    observed_file: Option<(EntityId, Subscription)>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<TaskViewEvent> for TaskView {}

impl Focusable for TaskView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.composer.focus_handle(cx)
    }
}

impl TaskView {
    pub fn new(session: Entity<AgentSession>, host: Host, window: &mut Window, cx: &mut Context<Self>) -> Self {
        tasks::init(cx);
        let cwd = session.read(cx).cwd().to_path_buf();
        let composer = cx.new(|cx| {
            let mut composer = Composer::for_task(ComposerDeps { cwd, agent_name: "AI".into() }, "Ask AI, or describe a task", window, cx);
            composer.set_own_drop_target(false, cx);
            composer
        });
        let mut subscriptions = vec![cx.subscribe_in(&composer, window, Self::on_composer_event)];
        // A quote put in or taken out of the box frames its reply, or not.
        subscriptions.push(cx.observe(&composer, |this: &mut Self, composer, cx| {
            let composer = composer.read(cx);
            let quote = composer.task_look().and_then(|look| look.reply.as_ref()).map(|(_, text)| text.as_str());
            if quote != this.quoting.as_deref() {
                this.quoting = quote.map(str::to_string);
                this.list.remeasure();
                cx.notify();
            }
        }));
        // The file and lines in front are offered as a chip.
        if let Some(workspace) = cx.try_global::<PaneDeps>().and_then(|deps| deps.workspace.upgrade()) {
            subscriptions.push(cx.observe(&workspace, |this, _, cx| this.sync_selection(cx)));
        }
        // Keep a `/btw` side thread's live parent-needs-you alert strip in sync.
        let store = crate::agents::AgentStore::global(cx);
        subscriptions.push(cx.observe(&store, |this, _, cx| {
            if this.session.read(cx).side_thread_root().is_some() {
                cx.notify();
            }
        }));
        let mut this = Self {
            host,
            session: session.clone(),
            agent: None,
            agent_session: None,
            composer,
            list: ListState::new(0, ListAlignment::Bottom, px(400.)),
            chat_width: px(0.),
            rows: Vec::new(),
            view_rows: Vec::new(),
            log_cache: HashMap::new(),
            replies: HashMap::new(),
            reply_use: HashMap::new(),
            reply_tick: 0,
            logs_toggled: HashMap::new(),
            open_steps: HashSet::new(),
            open_guards: HashSet::new(),
            open_guard_pauses: HashSet::new(),
            open_groups: HashSet::new(),
            all_steps: HashSet::new(),
            failed_only: HashSet::new(),
            thought_texts: HashMap::new(),
            show_inherited: false,
            open_compactions: HashSet::new(),
            open_compaction_groups: HashSet::new(),
            placeholder: "Ask AI, or describe a task".into(),
            diagram_source: HashSet::new(),
            collapse_user_messages: chat::collapse_long_messages_setting(),
            user_expanded: HashMap::new(),
            said_expanded: HashMap::new(),
            hovered: None,
            editing: None,
            rewind: None,
            unsent: None,
            feedback: HashMap::new(),
            more_bounds: Rc::default(),
            reply_menu: None,
            quoting: None,
            step_hovered: None,
            step_menu: None,
            step_more_bounds: Rc::default(),
            plan_bounds: Rc::default(),
            chat_bounds: Rc::default(),
            selection_press: None,
            selection_popup: None,
            selection_toolbar_bounds: Rc::default(),
            latest_button_bounds: Rc::default(),
            plan_away: Rc::default(),
            reveal_row: Rc::default(),
            bar_height: Rc::default(),
            menu: None,
            symbol_picker: None,
            context_card: false,
            saved: HashMap::new(),
            queued: None,
            said: HashMap::new(),
            redraw_due: Cell::new(None),
            focus_handle: cx.focus_handle(),
            session_subscriptions: Vec::new(),
            worker_subscriptions: Vec::new(),
            observed_file: None,
            _subscriptions: subscriptions,
        };
        // What is typed and not sent stays with the task when the view goes.
        this._subscriptions.push(cx.on_release(|this, cx| this.keep_draft(cx)));
        this.attach(session, window, cx);
        this
    }

    /// The task shown.
    pub fn session(&self) -> &Entity<AgentSession> {
        &self.session
    }

    /// Show another task.
    pub fn set_session(&mut self, session: Entity<AgentSession>, window: &mut Window, cx: &mut Context<Self>) {
        if self.session != session {
            self.keep_draft(cx);
            self.agent = None;
            self.agent_session = None;
            self.rewind = None;
            self.editing = None;
            self.open_compactions.clear();
            self.open_compaction_groups.clear();
            self.open_guard_pauses.clear();
            self.attach(session, window, cx);
        }
    }

    /// Keep what the box holds unsent with the task shown, for when it
    /// shows again.
    fn keep_draft(&self, cx: &mut App) {
        let draft = self.composer.read(cx).draft(cx);
        let drafts = &mut cx.default_global::<Drafts>().0;
        if draft.is_empty() {
            drafts.remove(&self.session.entity_id());
        } else {
            drafts.insert(self.session.entity_id(), draft);
        }
    }

    /// The agent whose own chat shows, if one does.
    pub fn agent(&self) -> Option<&Arc<str>> {
        self.agent.as_ref()
    }

    /// The session whose items show: the task's, or the agent's.
    pub(super) fn shown(&self) -> &Entity<AgentSession> {
        self.agent_session.as_ref().unwrap_or(&self.session)
    }

    pub fn focus_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.composer.update(cx, |composer, cx| composer.focus(window, cx));
    }

    /// Focus handle for the chat area itself (outside the composer input), so
    /// selecting code or output moves focus off the composer and `Ctrl+C`
    /// copies the window text selection instead of the empty composer.
    pub(super) fn chat_focus_handle(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    fn attach(&mut self, session: Entity<AgentSession>, window: &mut Window, cx: &mut Context<Self>) {
        self.session = session.clone();
        self.worker_subscriptions.clear();
        self.session_subscriptions = vec![
            cx.subscribe_in(&session, window, Self::on_session_event),
            cx.observe(&session, |this, session, cx| {
                // A rewind done or undone in another view of the task, or a
                // compaction starting/finishing.
                let rewind_changed =
                    this.agent.is_none() && session.read(cx).pending_rewind().is_some() != this.rows.contains(&Row::Rewound);
                let compacting_changed = this.shown().read(cx).compacting().is_some() != this.rows.contains(&Row::Compacting);
                if rewind_changed || compacting_changed {
                    this.rebuild(cx);
                }
                this.sync_composer(cx);
                cx.notify();
            }),
        ];
        // Keep and undo anywhere show in the plan and the file chips.
        let set = tasks::change_set(&session, cx);
        self.session_subscriptions.push(cx.observe(&set, |this, _, cx| {
            this.invalidate_folded_logs(cx);
            cx.notify();
        }));
        // "Warn me when context reaches" decides whether the chat ends on
        // the compact card, and "Collapse long messages you send" decides
        // whether long user bubbles start collapsed: follow both as they change.
        self.session_subscriptions.push(cx.observe_global::<crate::settings::store::Changed>(|this, cx| {
            let collapse = chat::collapse_long_messages_setting();
            let collapse_changed = collapse != this.collapse_user_messages;
            if collapse_changed {
                this.collapse_user_messages = collapse;
                this.user_expanded.clear();
                this.said_expanded.clear();
            }
            this.rebuild(cx);
            if collapse_changed {
                for row_ix in 0..this.rows.len() {
                    if matches!(this.rows[row_ix], Row::User { .. } | Row::Said { .. }) {
                        this.remeasure_chat_row(row_ix);
                    }
                }
            }
            cx.notify();
        }));
        self.replies.clear();
        self.reply_use.clear();
        self.forget_logs();
        self.rows.clear();
        self.view_rows.clear();
        self.list.reset(0);
        self.diagram_source.clear();
        self.user_expanded.clear();
        self.said_expanded.clear();
        self.feedback.clear();
        self.show_inherited = false;
        self.selection_press = None;
        self.selection_popup = None;
        self.rebuild(cx);
        self.list.scroll_to_end();
        // The box holds what this task's held when it last showed.
        let draft = cx.default_global::<Drafts>().0.remove(&session.entity_id()).unwrap_or_default();
        self.composer.update(cx, |composer, cx| composer.set_draft(draft, window, cx));
        self.sync_composer(cx);
        // Refresh held isolated worker changes off the UI thread on session attach.
        session.update(cx, |session, cx| session.refresh_held_merges(cx));
        // The workspace may be opening this chat right now (New agent) and
        // can't be read until it is done: look at its editor after that.
        let this = cx.entity().downgrade();
        cx.defer(move |cx| {
            this.update(cx, |this, cx| this.sync_selection(cx)).ok();
        });
        cx.emit(TaskViewEvent::Changed);
        cx.notify();
    }

    /// Show `agent`'s own chat, or (`None`) the task's again.
    pub fn open_agent(&mut self, agent: Option<Arc<str>>, window: &mut Window, cx: &mut Context<Self>) {
        self.agent_session = agent.as_ref().map(|agent| {
            let name: Arc<str> = tasks::find_agent(self.session.read(cx).subagents(), agent)
                .map_or_else(|| agent.clone(), |found| Arc::from(found.name.as_str()));
            self.session.update(cx, |session, cx| session.watch_worker(&name, cx))
        });
        self.agent = agent;
        // Replace (never accumulate) the watched worker's subscriptions, and
        // handle streamed tokens incrementally via `sync_reply` rather than
        // rebuilding the entire chat on every chunk (#498).
        self.worker_subscriptions.clear();
        if let Some(worker) = self.agent_session.clone() {
            self.worker_subscriptions.push(cx.subscribe_in(&worker, window, Self::on_worker_event));
            self.worker_subscriptions.push(cx.observe(&worker, |_, worker, cx| {
                if worker.read(cx).compacting().is_some() {
                    cx.notify();
                }
            }));
        }
        self.replies.clear();
        self.reply_use.clear();
        self.forget_logs();
        self.rows.clear();
        self.view_rows.clear();
        self.list.reset(0);
        self.diagram_source.clear();
        self.user_expanded.clear();
        self.said_expanded.clear();
        self.open_compactions.clear();
        self.open_compaction_groups.clear();
        self.feedback.clear();
        self.hovered = None;
        self.selection_press = None;
        self.selection_popup = None;
        self.rebuild(cx);
        self.sync_composer(cx);
        let placeholder = self.placeholder(cx);
        self.placeholder = placeholder.clone();
        self.composer.update(cx, |composer, cx| {
            composer.set_placeholder(placeholder, window, cx);
            composer.focus(window, cx);
        });
        cx.emit(TaskViewEvent::Changed);
        cx.notify();
    }

    /// What the box says while empty: "Ask AI, or describe a task"; in an
    /// agent's chat "Message Parser", or "Steer Parser…" while it works.
    fn placeholder(&self, cx: &App) -> SharedString {
        match &self.agent {
            Some(_) if self.agent_session.as_ref().is_some_and(|worker| worker.read(cx).is_working()) => {
                format!("Steer {}…", self.agent_label(cx)).into()
            }
            Some(_) => format!("Message {}", self.agent_label(cx)).into(),
            None if self.session.read(cx).is_unpromoted_side_thread() => "Ask a follow-up in this side thread…".into(),
            None => "Ask AI, or describe a task".into(),
        }
    }

    /// The name of the agent whose chat shows ("Parser").
    fn agent_label(&self, cx: &App) -> String {
        self.agent
            .as_deref()
            .and_then(|agent| tasks::find_agent(self.session.read(cx).subagents(), agent))
            .map_or_else(|| "agent".to_owned(), |agent| agent.name.clone())
    }

    fn mark_item_log_dirty(&mut self, from: From, item: usize) {
        for ((at, _), cached) in &mut self.log_cache {
            if *at == from && cached.range.contains(&item) {
                cached.dirty = true;
            }
        }
    }

    fn mark_all_logs_dirty(&mut self) {
        for cached in self.log_cache.values_mut() {
            cached.dirty = true;
        }
    }

    fn on_worker_event(&mut self, _: &Entity<AgentSession>, event: &AgentSessionEvent, _window: &mut Window, cx: &mut Context<Self>) {
        match event {
            AgentSessionEvent::TextAppended(ix) => {
                if self.agent.is_some() && self.sync_reply(*ix, cx) {
                    if let Some(row) = self.rows.iter().position(|row| *row == Row::Reply { item: *ix }) {
                        self.remeasure_chat_row(row);
                    }
                    cx.notify();
                    return;
                }
                self.mark_item_log_dirty(From::Shown, *ix);
                self.rebuild_for(Some(*ix), false, cx);
            }
            AgentSessionEvent::ItemChanged(ix) => {
                self.mark_item_log_dirty(From::Shown, *ix);
                self.rebuild_for(Some(*ix), false, cx);
            }
            AgentSessionEvent::ItemsRemoved(range) => {
                self.forget_from(range.start);
                let compactions = self.shown().read(cx).compactions().len();
                self.open_compactions.retain(|&ix| ix < compactions);
                self.open_compaction_groups.retain(|&ix| ix < compactions);
                self.rebuild(cx);
            }
            AgentSessionEvent::GuardsChanged
            | AgentSessionEvent::NeedsYouChanged
            | AgentSessionEvent::FlockChanged
            | AgentSessionEvent::StatusChanged
            | AgentSessionEvent::FlowChanged => {
                self.mark_all_logs_dirty();
                self.rebuild_for(None, true, cx);
            }
            _ => self.rebuild(cx),
        }
        self.sync_composer(cx);
        cx.notify();
    }

    fn on_session_event(&mut self, _: &Entity<AgentSession>, event: &AgentSessionEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            AgentSessionEvent::TextAppended(ix) => {
                if self.agent.is_none() && self.sync_reply(*ix, cx) {
                    if let Some(row) = self.rows.iter().position(|row| *row == Row::Reply { item: *ix }) {
                        self.remeasure_chat_row(row);
                    }
                    cx.notify();
                    return;
                }
                if self.agent.is_none() {
                    self.mark_item_log_dirty(From::Shown, *ix);
                    self.rebuild_for(Some(*ix), false, cx);
                } else {
                    self.rebuild(cx);
                }
            }
            AgentSessionEvent::ItemChanged(ix) => {
                if self.agent.is_none() {
                    self.mark_item_log_dirty(From::Shown, *ix);
                    self.rebuild_for(Some(*ix), false, cx);
                } else {
                    self.rebuild(cx);
                }
            }
            AgentSessionEvent::ItemsRemoved(range) => {
                self.forget_from(range.start);
                let compactions = self.shown().read(cx).compactions().len();
                self.open_compactions.retain(|&ix| ix < compactions);
                self.open_compaction_groups.retain(|&ix| ix < compactions);
                self.rebuild(cx);
                // A rewind landed: what waited for it goes (as Tasks at
                // once allows).
                if let Some((text, attachments)) = self.queued.take() {
                    let _ = self.session.update(cx, |session, _| session.take_composer_text());
                    crate::ai::queue::send_or_wait(&self.session, text, attachments, cx);
                }
            }
            AgentSessionEvent::GuardsChanged
            | AgentSessionEvent::NeedsYouChanged
            | AgentSessionEvent::FlockChanged
            | AgentSessionEvent::StatusChanged
            | AgentSessionEvent::FlowChanged => {
                self.mark_all_logs_dirty();
                self.rebuild_for(None, true, cx);
            }
            _ => self.rebuild(cx),
        }
        let _ = window;
        cx.notify();
    }

    /// Rebuild the rows from the sessions; splice the list from the first
    /// that differs.
    pub(super) fn rebuild(&mut self, cx: &mut Context<Self>) {
        self.rebuild_for(None, false, cx);
    }

    fn rebuild_for(&mut self, changed_item: Option<usize>, plan_dirty: bool, cx: &mut Context<Self>) {
        // A reopened task's finished agents: their saved work, for the
        // task's chat to show (once each; one at work arrives live).
        if self.agent.is_none() {
            let unseen: Vec<Arc<str>> = {
                let session = self.session.read(cx);
                session
                    .subagents()
                    .iter()
                    .filter(|agent| {
                        !matches!(agent.status, Status::Working | Status::NeedsYou) && session.worker_session(&agent.name).is_none()
                    })
                    .map(|agent| Arc::from(agent.name.as_str()))
                    .collect()
            };
            for name in unseen {
                self.session.update(cx, |session, cx| {
                    session.watch_worker(&name, cx);
                });
            }
        }
        let fade = TextViewMotion::default().with_stream_fade(crate::motion::duration(Duration::from_millis(180), cx));
        let shown = self.shown().clone();
        // Only re-sync replies already hydrated in the LRU cache; off-screen
        // replies build lazily on demand when scrolled into the viewport.
        let texts: Vec<(usize, String)> = shown
            .read(cx)
            .items()
            .iter()
            .enumerate()
            .filter_map(|(ix, item)| match item {
                Item::Assistant { text, .. } if !text.trim().is_empty() => {
                    let cached = self.replies.get(&ix)?;
                    (!cached.shows(text)).then(|| (ix, text.clone()))
                }
                _ => None,
            })
            .collect();
        let mut synced_replies: HashSet<usize> = HashSet::new();
        for (ix, text) in texts {
            synced_replies.insert(ix);
            self.replies.entry(ix).or_default().sync(&text, &fade, cx);
        }
        let rows = {
            let session = self.session.read(cx);
            let shown_session = shown.read(cx);
            let task = self.agent.is_none();
            let agents: Vec<(&[Item], &[SystemTime], bool)> = if task {
                session
                    .subagents()
                    .iter()
                    .map(|agent| match session.worker_session(&agent.name) {
                        Some(worker) => {
                            let worker = worker.read(cx);
                            (worker.items(), worker.times(), matches!(agent.status, Status::Working | Status::NeedsYou))
                        }
                        None => (&[][..], &[][..], false),
                    })
                    .collect()
            } else {
                Vec::new()
            };
            let agent = self.agent.as_deref().and_then(|agent| tasks::find_agent(session.subagents(), agent));
            let brief = agent
                .map(|agent| SharedString::from(format!("From the plan: {}", chat::lowercase_first(&chat::preview(&agent.task, 160)))));
            let said = agent
                .and_then(|agent| self.said.get(&(self.session.entity_id(), Arc::from(agent.name.as_str()))))
                .map_or(&[][..], Vec::as_slice);
            let forked = task.then(|| session.side_thread().map(|side| (side.forked_items, side.forked_messages))).flatten();
            let compactions: Vec<(usize, bool)> = shown_session
                .compactions()
                .iter()
                .enumerate()
                .map(|(ix, compaction)| (compaction.at, self.open_compactions.contains(&ix)))
                .collect();
            let compacting = shown_session.compacting().is_some();
            chat::build_chat(
                &Inputs {
                    items: shown_session.items(),
                    times: shown_session.times(),
                    // Waiting on you (a request, a guard's pause), it isn't
                    // writing anything: its card shows, not the skeleton.
                    working: turn_runs(shown_session) && !shown_session.needs_you(),
                    task,
                    agents,
                    context: session.usage().context_used.unwrap_or(0.),
                    rewound_from: session.pending_rewind().filter(|_| task).map(|rewind| rewind.item),
                    brief,
                    said,
                    now: SystemTime::now(),
                },
                &compactions,
                &self.open_compaction_groups,
                compacting,
                forked,
                self.show_inherited,
            )
        };
        let was_unsent = self.unsent;
        self.unsent = unsent(shown.read(cx));
        // A message that never left says why under it ("Not sent · no
        // connection"): the error that ended its turn doesn't show again.
        let unsent_at = self.unsent;
        let items = shown.read(cx).items();
        let mut rows = rows;
        rows.retain(|row| {
            !matches!(row, Row::Notice(ix) if unsent_at.is_some_and(|user| *ix > user)
                && matches!(items.get(*ix), Some(Item::Notice { level: NoticeLevel::Error, .. })))
        });
        let old_rows = std::mem::replace(&mut self.rows, rows);
        let mut changed_rows = diff_logical_rows(&old_rows, &self.rows);
        for (row_ix, row) in self.rows.iter().enumerate() {
            if let Row::Reply { item } = row
                && synced_replies.contains(item)
            {
                changed_rows.insert(row_ix);
            }
            if changed_item.is_some_and(|ix| row_references_item(row, ix)) {
                changed_rows.insert(row_ix);
            }
            if was_unsent != self.unsent && matches!(row, Row::User { item, .. } if Some(*item) == was_unsent || Some(*item) == self.unsent)
            {
                changed_rows.insert(row_ix);
            }
            if plan_dirty && *row == Row::Plan {
                changed_rows.insert(row_ix);
            }
        }
        let log_remeasures = self.refresh_log_cache(changed_item, cx);
        for (row_ix, row) in self.rows.iter().enumerate() {
            if let Row::Log { from, range, .. } = row
                && log_remeasures.get(&(*from, range.start)).is_some_and(|diff| diff.all_rows)
            {
                changed_rows.insert(row_ix);
            }
        }
        self.sync_view_rows_with(|view_row| {
            if changed_rows.contains(&view_row.chat_row()) {
                return true;
            }
            match view_row {
                ViewRow::Chat(_) => false,
                ViewRow::LogHeader { from, start, .. } => log_remeasures.get(&(*from, *start)).is_some_and(|diff| diff.header),
                ViewRow::LogFooter { from, start, .. } => log_remeasures.get(&(*from, *start)).is_some_and(|diff| diff.footer),
                ViewRow::LogStep { from, start, step_ix, .. } => {
                    log_remeasures.get(&(*from, *start)).is_some_and(|diff| diff.steps.contains(step_ix))
                }
                ViewRow::LogGroup { from, start, group_ix, .. } => {
                    log_remeasures.get(&(*from, *start)).is_some_and(|diff| diff.groups.contains(group_ix))
                }
            }
        });
    }

    /// Refresh [`Self::log_cache`] for every [`Row::Log`] in [`Self::rows`]:
    /// finished logs whose range, status, and toggle state did not change are
    /// reused directly without recomputing steps or edit line hashes.
    ///
    /// Returns per-log remeasure hints for every entry that was rebuilt so
    /// [`Self::sync_view_rows_with`] remeasures changed/running steps without
    /// touching unchanged finished steps.
    fn refresh_log_cache(&mut self, changed_item: Option<usize>, cx: &App) -> HashMap<(From, usize), LogRemeasure> {
        let mut active: HashSet<(From, usize)> = HashSet::new();
        let mut remeasures: HashMap<(From, usize), LogRemeasure> = HashMap::new();
        let logs: Vec<(From, std::ops::Range<usize>, bool)> = self
            .rows
            .iter()
            .filter_map(|row| match row {
                Row::Log { from, range, live } => Some((*from, range.clone(), *live)),
                _ => None,
            })
            .collect();
        for (from, range, live) in logs {
            let key = (from, range.start);
            active.insert(key);
            let all = self.all_steps.contains(&key);
            let failed_only = self.failed_only.contains(&key);
            let toggled = self.logs_toggled.get(&key).copied();
            let reuse = !live
                && self.log_cache.get(&key).is_some_and(|cached| {
                    self.source(from, cx).is_some_and(|source| {
                        let session = source.read(cx);
                        let is_last_of_turn = super::steps::last_of_turn(session.items(), range.end);
                        let was_stopped = from == From::Shown && self.agent.is_none() && crate::tasks::was_stopped(session);
                        can_reuse_cached_log(cached, &range, live, all, failed_only, toggled, is_last_of_turn, was_stopped)
                    })
                });
            if !reuse {
                let model = self.build_cached_log(from, range, live, cx);
                let prev = self.log_cache.get(&key);
                match model {
                    Some(model) => {
                        let diff = diff_cached_log(prev, &model, from, changed_item, &self.open_steps);
                        self.log_cache.insert(key, model);
                        remeasures.insert(key, diff);
                    }
                    None => {
                        self.log_cache.remove(&key);
                        remeasures.insert(key, LogRemeasure { all_rows: true, ..Default::default() });
                    }
                }
            }
        }
        self.log_cache.retain(|key, _| active.contains(key));
        remeasures
    }

    /// Recompute folded logs' file chips when the task's change set updates
    /// (e.g. a file was kept or undone).
    fn invalidate_folded_logs(&mut self, cx: &App) {
        let logs: Vec<(usize, From, std::ops::Range<usize>, bool)> = self
            .rows
            .iter()
            .enumerate()
            .filter_map(|(row_ix, row)| match row {
                Row::Log { from, range, live } if !live => Some((row_ix, *from, range.clone(), *live)),
                _ => None,
            })
            .collect();
        for (row_ix, from, range, live) in logs {
            let key = (from, range.start);
            if self.log_cache.get(&key).is_some_and(|cached| !cached.open)
                && let Some(model) = self.build_cached_log(from, range, live, cx)
            {
                let changed = self
                    .log_cache
                    .get(&key)
                    .is_none_or(|prev| prev.chips != model.chips || prev.title != model.title || prev.rest != model.rest);
                self.log_cache.insert(key, model);
                if changed {
                    self.remeasure_chat_row(row_ix);
                }
            }
        }
    }

    /// Rebuild [`Self::view_rows`] from [`Self::rows`] + [`Self::log_cache`]
    /// and splice [`Self::list`] across the minimal changed span.
    pub(super) fn sync_view_rows(&mut self) {
        self.sync_view_rows_with(|_| false);
    }

    /// Rebuild [`Self::view_rows`], splice structural changes into
    /// [`Self::list`], and remeasure any surviving [`ViewRow`] for which
    /// `needs_remeasure` returns `true`.
    pub(super) fn sync_view_rows_with(&mut self, needs_remeasure: impl FnMut(&ViewRow) -> bool) {
        let mut next = Vec::with_capacity(self.rows.len());
        for (row_ix, row) in self.rows.iter().enumerate() {
            match row {
                Row::Log { from, range, .. } => {
                    if let Some(cached) = self.log_cache.get(&(*from, range.start)) {
                        expand_log_rows(row_ix, *from, range.start, cached, &self.open_groups, &mut next);
                    } else {
                        next.push(ViewRow::Chat(row_ix));
                    }
                }
                _ => next.push(ViewRow::Chat(row_ix)),
            }
        }
        let plan = plan_view_row_sync(&self.view_rows, &next, needs_remeasure);
        self.view_rows = next;
        if let Some((old_range, new_count)) = plan.splice {
            self.list.splice(old_range, new_count);
        }
        for range in plan.remeasure {
            self.list.remeasure_items(range);
        }
    }

    /// First index in [`Self::list`] corresponding to logical chat row `row_ix`.
    pub(super) fn list_index_of(&self, row_ix: usize) -> Option<usize> {
        self.view_rows.iter().position(|row| row.chat_row() == row_ix)
    }

    /// Remeasure every [`Self::list`] item belonging to logical chat row `row_ix`.
    pub(super) fn remeasure_chat_row(&mut self, row_ix: usize) {
        if let Some(first) = self.view_rows.iter().position(|row| row.chat_row() == row_ix)
            && let Some(last) = self.view_rows.iter().rposition(|row| row.chat_row() == row_ix)
        {
            self.list.remeasure_items(first..last + 1);
        }
    }

    /// Ensure reply `item`'s markdown segments are built and up to date,
    /// evicting the least-recently-rendered off-screen replies past
    /// [`MAX_CACHED_REPLIES`].
    pub(super) fn ensure_reply(&mut self, item: usize, cx: &mut Context<Self>) -> bool {
        let Some(Item::Assistant { text, .. }) = self.shown().read(cx).items().get(item).cloned() else {
            return false;
        };
        if text.trim().is_empty() {
            return false;
        }
        self.reply_tick = self.reply_tick.wrapping_add(1);
        self.reply_use.insert(item, self.reply_tick);
        if self.replies.get(&item).is_none_or(|reply| !reply.shows(&text)) {
            let fade = TextViewMotion::default().with_stream_fade(crate::motion::duration(Duration::from_millis(180), cx));
            self.replies.entry(item).or_default().sync(&text, &fade, cx);
            evict_lru_keys(&mut self.replies, &mut self.reply_use, item, MAX_CACHED_REPLIES);
        }
        true
    }

    /// Bring reply `item`'s segments up to its text; false when it is not a
    /// reply the rows already show.
    fn sync_reply(&mut self, item: usize, cx: &mut Context<Self>) -> bool {
        let Some(Item::Assistant { text, .. }) = self.shown().read(cx).items().get(item).cloned() else { return false };
        if !self.replies.contains_key(&item) {
            return false;
        }
        let fade = TextViewMotion::default().with_stream_fade(crate::motion::duration(Duration::from_millis(180), cx));
        self.replies.entry(item).or_default().sync(&text, &fade, cx);
        self.reply_tick = self.reply_tick.wrapping_add(1);
        self.reply_use.insert(item, self.reply_tick);
        true
    }

    /// Tell the chat box what the task stands at.
    fn sync_composer(&mut self, cx: &mut Context<Self>) {
        let session = self.session.read(cx);
        // An agent's own chat: Stop while that agent works (it stops the
        // agent, not the task), and a message there goes to it. A turn
        // waiting to retry a provider is still at work: Stop ends it.
        let busy = match &self.agent_session {
            Some(worker) => worker.read(cx).is_working(),
            None => turn_runs(session) || (!session.is_held() && session.has_live_flow_run()),
        };
        let usage = session.usage();
        // Rewound, not yet final: the share the rewind keeps (15832 state 5).
        let rewound = session.pending_rewind().filter(|_| self.agent.is_none()).map(|rewind| rewind.item);
        let context = usage.context_used.or_else(|| Some(usage.context_tokens? as f32 / usage.context_window?.max(1) as f32)).map(|used| {
            let shown = rewound.map_or(used, |from| context_after(session.items(), from, used));
            ContextView {
                used: shown.clamp(0., 1.),
                tokens: usage.context_tokens.map(|tokens| if used > 0. { (tokens as f32 * shown / used).round() as u64 } else { tokens }),
                window: usage.context_window,
                breakdown: usage.context_breakdown,
                compact_at: usage.compact_at,
            }
        });
        // An agent's own chat shows the model it runs on, not the lead's;
        // nothing picks an agent's model, so there the pill only says it.
        let model_fixed = self.agent.is_some();
        let agent = self.agent.as_deref().and_then(|agent| tasks::find_agent(session.subagents(), agent));
        let agent_model = agent.and_then(|agent| {
            agent.model.clone().or_else(|| session.worker_session(&agent.name).and_then(|worker| worker.read(cx).models().0.clone()))
        });
        let default_model = tasks::default_model(cx);
        let active_model = agent_model.as_deref().or(session.models().0.as_deref()).or(default_model.as_deref());
        let external_cli = active_model.and_then(dove_agents::acp::parse_model_selector).is_some();
        let model = model_label(active_model, cx);
        let permission = tasks::permission(&self.session, cx);
        let compacting = self.shown().read(cx).compacting().is_some();
        let allow_btw = self.agent.is_none() && !external_cli;
        let side_thread = self.agent.is_none() && session.is_unpromoted_side_thread();
        let can_switch_flow = self.can_switch_flow(cx);
        let flow_off_pill = if can_switch_flow {
            let flow_off =
                session.flow().map_or_else(|| matches!(session.flow_choice(), Some(dove_agents::FlowChoice::Off)), |flow| flow.is_off());
            let pending_off = session.pending_flow().and_then(super::flow_pick::id_of).as_deref() == Some(dove_flow::OFF_ID);
            if flow_off {
                Some(SharedString::from(super::flow_pick::NO_FLOW))
            } else if pending_off {
                Some(SharedString::from("→ No flow"))
            } else {
                None
            }
        } else {
            None
        };
        self.composer.update(cx, |composer, cx| {
            let reply = composer.task_look().and_then(|look| look.reply.clone());
            composer.set_task_look(
                TaskLook {
                    permission,
                    model,
                    model_fixed,
                    reply,
                    flow: None,
                    flow_off: false,
                    flow_off_pill,
                    external_cli,
                    allow_btw,
                    side_thread,
                },
                cx,
            );
            composer.set_busy(busy, cx);
            composer.set_compacting(compacting, cx);
            composer.set_context(context, cx);
        });
    }

    /// Whether this view's task can switch flows: hidden for individual worker
    /// chats, external ACP CLI sessions, and unpromoted `/btw` side threads.
    fn can_switch_flow(&self, cx: &App) -> bool {
        if self.agent.is_some() {
            return false;
        }
        let session = self.session.read(cx);
        if session.is_unpromoted_side_thread() {
            return false;
        }
        session.models().0.as_deref().and_then(dove_agents::acp::parse_model_selector).is_none()
    }

    /// Offer the file and lines selected in the editor as a chip, and watch
    /// the editor in front so a new selection shows as it is made.
    fn sync_selection(&mut self, cx: &mut Context<Self>) {
        let Some(workspace) = cx.try_global::<PaneDeps>().and_then(|deps| deps.workspace.upgrade()) else { return };
        let file = workspace.read(cx).active_file();
        if self.observed_file.as_ref().map(|(id, _)| *id) != file.as_ref().map(|file| file.entity_id()) {
            self.observed_file = file.as_ref().map(|file| (file.entity_id(), cx.observe(file, |this, _, cx| this.sync_selection(cx))));
        }
        let pinned: Vec<crate::panes::agent::composer::PinnedChip> = file
            .and_then(|file| file.read(cx).selection_ref(cx))
            .map(|code| crate::panes::agent::composer::PinnedChip { path: code.path, lines: code.lines })
            .into_iter()
            .collect();
        self.composer.update(cx, |composer, cx| composer.set_pinned(pinned, cx));
    }

    fn on_composer_event(&mut self, _: &Entity<Composer>, event: &ComposerEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            ComposerEvent::Submit { text, attachments, steer } => {
                let (text, attachments) = (text.clone(), attachments.clone());
                if let Some(agent) = self.agent.clone() {
                    self.message_agent_with(agent, text, attachments, cx);
                } else if *steer {
                    self.session.update(cx, |session, cx| session.steer(text, attachments, cx));
                } else {
                    self.send(text, attachments, window, cx);
                }
            }
            ComposerEvent::Stop { ask } => match self.agent.clone() {
                Some(agent) => {
                    let name =
                        tasks::find_agent(self.session.read(cx).subagents(), &agent).map_or(agent, |found| Arc::from(found.name.as_str()));
                    let question = ask.then(|| (format!("Stop {name}?"), "It stops where it is. What it changed is kept."));
                    let session = self.session.clone();
                    confirm_stop(question, window, cx, move |cx| {
                        session.update(cx, |session, cx| {
                            session.command(
                                dove_agents::Command::StopWorker { name, reason: "The user pressed Stop in this agent's chat.".into() },
                                cx,
                            );
                        });
                    });
                }
                None => self.stop_task(*ask, window, cx),
            },
            // The runtime lets a call waiting on the task run once Always
            // allow allows it; a guard's pause or a question still waits.
            ComposerEvent::PermissionPicked(permission) => tasks::set_permission(&self.session, *permission, cx),
            ComposerEvent::AddContext => self.open_context_menu(window, cx),
            ComposerEvent::ContextDetails => {
                self.context_card = !self.context_card;
                cx.notify();
            }
            ComposerEvent::ModelPicker => self.open_model_menu(window, cx),
            ComposerEvent::FlowPicker => self.open_flow_menu(window, cx),
            ComposerEvent::ChangeDefaultPermission => window.dispatch_action(Box::new(crate::actions::OpenProvidersSettings), cx),
            ComposerEvent::Compact => self.compact(cx),
            ComposerEvent::Resume(query) => cx.emit(TaskViewEvent::Resume(query.clone())),
            ComposerEvent::ResumePick => cx.emit(TaskViewEvent::ResumePick),
            ComposerEvent::Btw { text, attachments } => {
                cx.emit(TaskViewEvent::Btw { text: text.clone(), attachments: attachments.clone() });
            }
            ComposerEvent::PromoteSideThread => cx.emit(TaskViewEvent::PromoteSideThread),
            _ => {}
        }
    }

    /// Stop the task: its turn and every agent under it. It asks first when
    /// agents are at work or Esc asked for it (`ask`), so a key meant for
    /// something else never ends work; Stop clicked on a task working alone
    /// stops at once.
    fn stop_task(&mut self, ask: bool, window: &mut Window, cx: &mut Context<Self>) {
        let working = self.session.read(cx).subagents().iter().filter(|agent| crate::agents::is_running(&agent.status)).count();
        let session = self.session.clone();
        confirm_stop(stop_question(working, ask), window, cx, move |cx| session.update(cx, |session, cx| session.cancel(cx)));
    }

    /// Send `text` to the task, making a pending rewind final first.
    pub fn send(&mut self, text: String, attachments: Vec<Attachment>, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(rewind) = self.session.update(cx, |session, cx| session.set_pending_rewind(None, cx)) {
            if pending_rewind_valid(self.session.read(cx).items(), &rewind) {
                self.queued = Some((text, attachments));
                self.session.update(cx, |session, cx| session.rewind(rewind.user, rewind.files_undone, cx));
                self.rebuild(cx);
                cx.notify();
                return;
            }
            self.rebuild(cx);
        }
        crate::ai::queue::send_or_wait(&self.session, text, attachments, cx);
        self.list.scroll_to_end();
    }

    /// Write to agent `agent` of the task, as the lead: it reads it at its
    /// next step.
    pub fn message_agent(&mut self, agent: Arc<str>, text: String, _: &mut Window, cx: &mut Context<Self>) {
        self.message_agent_with(agent, text, Vec::new(), cx);
    }

    fn message_agent_with(&mut self, agent: Arc<str>, text: String, attachments: Vec<Attachment>, cx: &mut Context<Self>) {
        let name = tasks::find_agent(self.session.read(cx).subagents(), &agent).map_or(agent, |found| Arc::from(found.name.as_str()));
        self.said.entry((self.session.entity_id(), name.clone())).or_default().push(text.clone());
        self.session.update(cx, |session, cx| {
            session.command(dove_agents::Command::Message { to: name, text, attachments }, cx);
        });
    }

    /// "Continue", "Try again": the chat shown goes on where it stopped. In
    /// an agent's own chat that agent does: the lead writes to it.
    pub(super) fn go_on(&mut self, cx: &mut Context<Self>) {
        let text = tasks::GO_ON.to_string();
        match self.agent.clone() {
            Some(agent) => self.message_agent_with(agent, text, Vec::new(), cx),
            None => crate::ai::queue::send_or_wait(&self.session, text, Vec::new(), cx),
        }
    }

    /// Put `code` in the chat box.
    pub fn add_context(&mut self, code: Vec<CodeRef>, window: &mut Window, cx: &mut Context<Self>) {
        add_code(&self.composer, code, window, cx);
    }

    // The chat's actions.

    pub(super) fn hover_row(&mut self, ix: usize, hovered: bool, cx: &mut Context<Self>) {
        let now = if hovered {
            Some(ix)
        } else if self.hovered == Some(ix) {
            None
        } else {
            self.hovered
        };
        if now == self.hovered || self.reply_menu.is_some() {
            return;
        }
        self.hovered = now;
        cx.notify();
    }

    /// What was opened and folded in the logs shown: another chat shows.
    fn forget_logs(&mut self) {
        self.logs_toggled.clear();
        self.open_steps.clear();
        self.open_guards.clear();
        self.open_groups.clear();
        self.all_steps.clear();
        self.failed_only.clear();
        self.thought_texts.clear();
        self.log_cache.clear();
    }

    /// The items from `start` on went (a rewind, a retry): what was opened
    /// or marked on them goes too, or it would land on what takes their
    /// place. In an agent's chat they aren't the items shown.
    fn forget_from(&mut self, start: usize) {
        self.replies.retain(|item, _| *item < start);
        self.reply_use.retain(|item, _| *item < start);
        if self.agent.is_some() {
            return;
        }
        let kept = |from: &From, item: usize| *from != From::Shown || item < start;
        self.logs_toggled.retain(|(from, item), _| kept(from, *item));
        self.open_steps.retain(|(from, item)| kept(from, *item));
        self.open_groups.retain(|(from, item, _)| kept(from, *item));
        self.all_steps.retain(|(from, item)| kept(from, *item));
        self.failed_only.retain(|(from, item)| kept(from, *item));
        self.thought_texts.retain(|(from, item), _| kept(from, *item));
        self.log_cache.retain(|(from, item), _| kept(from, *item));
        self.diagram_source.retain(|(item, _)| *item < start);
        self.user_expanded.retain(|item, _| *item < start);
        self.said_expanded.retain(|(item, _), _| *item < start);
        self.feedback.retain(|item, _| *item < start);
    }

    /// Whether a collapsible user message (`item`) is currently collapsed.
    pub(super) fn user_message_collapsed(&self, item: usize) -> bool {
        chat::user_message_is_collapsed(self.collapse_user_messages, self.user_expanded.get(&item).copied())
    }

    /// Expand or collapse a long user message in place and remeasure its row.
    pub(super) fn toggle_user_message(&mut self, row: usize, item: usize, cx: &mut Context<Self>) {
        let collapsed = self.user_message_collapsed(item);
        self.user_expanded.insert(item, collapsed);
        let row = self.rows.iter().position(|r| matches!(r, Row::User { item: at, .. } if *at == item)).unwrap_or(row);
        self.remeasure_chat_row(row);
        cx.notify();
    }

    /// Whether a collapsible `Row::Said` bubble (`(item, ordinal)`) is currently collapsed.
    pub(super) fn said_message_collapsed(&self, key: (usize, usize)) -> bool {
        said_is_collapsed(self.collapse_user_messages, &self.said_expanded, key)
    }

    /// Expand or collapse a long `Row::Said` bubble in place and remeasure its row.
    pub(super) fn toggle_said_message(&mut self, row: usize, key: (usize, usize), cx: &mut Context<Self>) {
        toggle_said_override(self.collapse_user_messages, &mut self.said_expanded, key);
        let row = self.rows.iter().position(|r| matches!(r, Row::Said { item, ordinal, .. } if (*item, *ordinal) == key)).unwrap_or(row);
        self.remeasure_chat_row(row);
        cx.notify();
    }

    /// Show a mermaid block's source, or its diagram again.
    pub(super) fn toggle_diagram_source(&mut self, row: usize, key: (usize, usize), cx: &mut Context<Self>) {
        if !self.diagram_source.remove(&key) {
            self.diagram_source.insert(key);
        }
        self.remeasure_chat_row(row);
        cx.notify();
    }

    /// Why a message never left: the error that ended its turn.
    pub(super) fn unsent_reason(&self, cx: &App) -> String {
        let items = self.shown().read(cx).items();
        let error = items.iter().rev().find_map(|item| match item {
            Item::Notice { level: NoticeLevel::Error, text, .. } => Some(text.to_lowercase()),
            _ => None,
        });
        match error {
            Some(text) if text.contains("connect") || text.contains("network") || text.contains("dns") || text.contains("timed out") => {
                "no connection".into()
            }
            Some(text) => chat::preview(&text, 40),
            None => "it didn't reach the agent".into(),
        }
    }

    /// Edit message `item` in place.
    pub(super) fn start_editing(&mut self, item: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.selection_popup = None;
        let Some(text) = self.shown().read(cx).items().get(item).and_then(draft_of).map(|message| message.text) else {
            return;
        };
        let Some(row) = self.rows.iter().position(|row| matches!(row, Row::User { item: at, .. } if *at == item)) else { return };
        let Some(Row::User { user, .. }) = self.rows.get(row).cloned() else { return };
        let input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 8));
        input.update(cx, |input, cx| {
            input.set_value(text, window, cx);
            input.focus(window, cx);
        });
        let subscription = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { secondary: true, .. } = event {
                this.save_edit(window, cx);
            }
        });
        self.editing = Some(Editing { row, item, user, input, _subscription: subscription });
        self.list.remeasure();
        cx.notify();
    }

    pub(super) fn stop_editing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editing = None;
        self.list.remeasure();
        self.focus_composer(window, cx);
        cx.notify();
    }

    /// Save and resend: a rewind to the message, then the edited text.
    pub(super) fn save_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editing) = self.editing.take() else { return };
        let text = editing.input.read(cx).value().trim().to_string();
        self.list.remeasure();
        if text.is_empty() {
            cx.notify();
            return;
        }
        // It goes as it went: after the passage it replied to, with what
        // was attached to it.
        let sent = self.session.read(cx).items().get(editing.item).and_then(draft_of).unwrap_or_default();
        let text = replying(sent.reply.as_ref().map(|(_, passage)| passage.as_str()), text);
        self.session.update(cx, |session, cx| session.set_pending_rewind(None, cx));
        self.cancel_if_working(cx);
        self.queued = Some((text, sent.attachments));
        self.session.update(cx, |session, cx| session.rewind(editing.user, false, cx));
        self.focus_composer(window, cx);
        cx.notify();
    }

    fn cancel_if_working(&mut self, cx: &mut Context<Self>) {
        let session = self.session.read(cx);
        if session.is_working() || session.has_live_flow_run() {
            self.session.update(cx, |session, cx| session.cancel(cx));
        }
    }

    /// Ask before rewinding to before message `item`.
    pub(super) fn ask_rewind(&mut self, item: usize, user: usize, _window: &mut Window, cx: &mut Context<Self>) {
        self.selection_popup = None;
        let Some(row) = self.rows.iter().position(|row| matches!(row, Row::User { item: at, .. } if *at == item)) else { return };
        let session = self.session.read(cx);
        let mut files = turn_changes(session.items(), item..session.items().len(), session.worker_edits(), session.cwd());
        // What "Undo them too" changes: each file from what is in it now
        // (a file put back since, or written over by you, counts that).
        count_from_now(&mut files, |path| std::fs::read_to_string(path).ok());
        self.rewind = Some(RewindDraft { row, item, user, undo_files: !files.is_empty(), files });
        self.hovered = None;
        // The message stays where it rests and its card opens under it
        // (15832 state 4): the chat is held at the offset it shows (at its
        // end, a bottom-aligned list would push the message up by the
        // card's height), less the hover bar the card replaces (at the end
        // that bar pushed the message up by its height and the 12px gap),
        // and once the card is laid out it scrolls only as far as needed
        // to show it in full (the list's own reveal puts a row it starts
        // in at the top).
        let mut shown = (-self.list.scroll_px_offset_for_scrollbar().y).min(self.list.max_offset_for_scrollbar().y);
        if !self.scrolled_up() {
            shown = (shown - self.bar_height.get() - px(6.)).max(px(0.));
        }
        self.list.scroll_to(ListOffset { item_ix: 0, offset_in_item: px(0.) });
        self.list.scroll_by(shown);
        if let Some(list_ix) = self.list_index_of(row) {
            self.list.remeasure_items(list_ix..list_ix + 1);
            self.reveal_row.set(Some(list_ix));
        }
        cx.notify();
    }

    /// The rewind's card: what goes, the context after, and the files.
    pub(super) fn render_rewind_confirm(&self, t: &Tokens, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(draft) = &self.rewind else { return div().into_any_element() };
        let session = self.session.read(cx);
        let items = session.items();
        let replies = items[draft.item..].iter().filter(|item| matches!(item, Item::Assistant { .. })).count();
        let agents: Vec<&str> = session.subagents().iter().map(|agent| agent.name.as_str()).fold(Vec::new(), |mut seen, label| {
            if !seen.contains(&label) {
                seen.push(label);
            }
            seen
        });
        let has_plan = items[draft.item..].iter().any(|item| matches!(item, Item::Plan { .. }));
        let mut gone = vec![match replies {
            0 => "no replies".to_string(),
            1 => "1 reply".to_string(),
            n => format!("{n} replies"),
        }];
        if has_plan {
            gone.push("the plan".into());
        }
        if !agents.is_empty() {
            gone.push(format!("the work of {}", join_and(&agents)));
        }
        let detail = format!(
            "This message and everything after it is removed: {}. Your message goes back in the box so you can change it.",
            join_and(&gone.iter().map(String::as_str).collect::<Vec<_>>())
        );
        let used = session.usage().context_used.unwrap_or(0.);
        let after = context_after(items, draft.item, used);
        let (added, removed) = draft.files.iter().fold((0, 0), |(a, r), file| (a + file.added, r + file.removed));
        let files_label = format!("{} {} · +{added} −{removed}", draft.files.len(), if draft.files.len() == 1 { "file" } else { "files" });
        let option = |id: &'static str, label: &'static str, selected: bool, detail: Option<String>, undo: bool| {
            h_flex()
                .id(id)
                .control(
                    accesskit::Role::RadioButton,
                    match &detail {
                        Some(detail) => format!("{label}, {detail}"),
                        None => label.to_owned(),
                    },
                    t,
                )
                .aria_toggled(if selected { accesskit::Toggled::True } else { accesskit::Toggled::False })
                .w_full()
                .gap(px(8.))
                .py(px(6.))
                .px(px(8.))
                .rounded(px(7.))
                .when(selected, |this| this.bg(t.surface_subtle))
                .cursor_pointer()
                .child(
                    div()
                        .flex_none()
                        .size(px(14.))
                        .rounded_full()
                        .border(px(1.5))
                        .border_color(if selected { t.blue } else { t.text_muted })
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(selected, |this| this.child(div().size(px(7.)).rounded_full().bg(t.blue))),
                )
                .child(div().text_size(px(12.5)).text_color(t.text).child(label))
                .child(div().flex_1())
                .children(detail.map(|detail| div().text_size(px(11.5)).text_color(t.text_muted).child(SharedString::from(detail))))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    if let Some(draft) = &mut this.rewind {
                        draft.undo_files = undo;
                    }
                    cx.notify();
                }))
        };
        let card = v_flex()
            .w_full()
            .gap(px(8.))
            .py(px(11.))
            .px(px(12.))
            .rounded(px(10.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(with_alpha(t.yellow, 0x73))
            .shadow(vec![t.drop_shadow(8., 24., 0x80)])
            .child(h_flex().gap(px(7.)).child(Icon::new(IconName::Undo2).size(px(11.)).text_color(t.yellow)).child(
                div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Go back to before this message?"),
            ))
            .child(div().text_size(px(12.)).line_height(px(17.)).text_color(t.text_secondary).child(SharedString::from(detail)))
            .child(
                h_flex()
                    .w_full()
                    .gap(px(6.))
                    .py(px(6.))
                    .px(px(8.))
                    .rounded(px(7.))
                    .bg(t.shade(0x33))
                    .child(ring(14., 1.75, used, t.text, t))
                    .child(div().text_size(px(12.)).text_color(t.text_secondary).child("Context"))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(t.text_muted)
                            .child(SharedString::from(format!("{}%", (used * 100.).round() as u32))),
                    )
                    .child(Icon::new(IconName::ArrowRight).size(px(13.)).text_color(t.text_muted))
                    .child(ring(14., 1.75, after, t.text, t))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text)
                            .child(SharedString::from(format!("{}%", (after * 100.).round() as u32))),
                    ),
            )
            .when(!draft.files.is_empty(), |this| {
                this.child(
                    v_flex()
                        .w_full()
                        .gap(px(2.))
                        .child(
                            div().text_size(px(11.5)).font_weight(FontWeight::MEDIUM).text_color(t.text_muted).child("Files they changed"),
                        )
                        .child(option("rewind-undo-files", "Undo them too", draft.undo_files, Some(files_label), true))
                        .child(option("rewind-keep-files", "Keep them as they are", !draft.undo_files, None, false)),
                )
            })
            .child(
                h_flex()
                    .w_full()
                    .gap(px(8.))
                    .child(div().flex_1())
                    .child(Btn::new("rewind-cancel", "Cancel").on_click(cx.listener(|this, _, _, cx| {
                        this.rewind = None;
                        this.list.remeasure();
                        cx.notify();
                    })))
                    .child(rewind_button(t).on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.do_rewind(window, cx)))),
            );
        crate::motion::pop_in(ElementId::NamedInteger("chat-rewind-card".into(), draft.item as u64), card, 6., cx)
    }

    /// Rewind as asked: the files back (unless kept), the message back in
    /// the box, the rest hidden until the next send makes it final.
    fn do_rewind(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.rewind.as_ref() else { return };
        if !draft.undo_files {
            let files_undone = draft.files.is_empty();
            self.rewound(Vec::new(), files_undone, window, cx);
            return;
        }
        let view = cx.entity().downgrade();
        undo_files(&draft.files, window, cx, move |restored, files_undone, window, cx| {
            let _ = view.update(cx, |this, cx| this.rewound(restored, files_undone, window, cx));
        });
    }

    /// [`Self::do_rewind`] once the files are as asked.
    fn rewound(&mut self, restored: Vec<(PathBuf, Option<String>)>, files_undone: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.rewind.take() else { return };
        self.cancel_if_working(cx);
        let message = self.session.read(cx).items().get(draft.item).and_then(draft_of).unwrap_or_default();
        let rewind = PendingRewind { item: draft.item, user: draft.user, restored, files_undone };
        self.session.update(cx, |session, cx| session.set_pending_rewind(Some(rewind), cx));
        self.composer.update(cx, |composer, cx| {
            composer.set_draft(message, window, cx);
            composer.focus(window, cx);
        });
        self.rebuild(cx);
        self.sync_composer(cx);
        self.list.remeasure();
        cx.notify();
    }

    /// Undo a rewind not yet made final: the files as the agents left them,
    /// the chat whole again.
    pub(super) fn undo_rewind(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rewind) = self.session.update(cx, |session, cx| session.set_pending_rewind(None, cx)) else { return };
        for error in put_back(&rewind.restored) {
            notify(window, cx, Level::Error, error);
        }
        self.composer.update(cx, |composer, cx| {
            composer.set_draft(Draft::default(), window, cx);
            composer.focus(window, cx);
        });
        self.rebuild(cx);
        self.sync_composer(cx);
        self.list.remeasure();
        cx.notify();
    }

    /// Retry a message that never left: rewind to it, send it again as it
    /// went, with its attachments and the passage it replied to.
    pub(super) fn resend(&mut self, item: usize, _: &mut Window, cx: &mut Context<Self>) {
        let Some(user) = self.user_index(item) else { return };
        let Some(Item::User { text, attachments, .. }) = self.session.read(cx).items().get(item).cloned() else { return };
        self.queued = Some((text, attachments));
        self.session.update(cx, |session, cx| session.rewind(user, false, cx));
    }

    /// Edit a message that never left: rewind to it, it back in the box.
    pub(super) fn take_back(&mut self, item: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(user) = self.user_index(item) else { return };
        let Some(message) = self.session.read(cx).items().get(item).and_then(draft_of) else { return };
        self.session.update(cx, |session, cx| session.rewind(user, false, cx));
        self.composer.update(cx, |composer, cx| {
            composer.set_draft(message, window, cx);
            composer.focus(window, cx);
        });
    }

    fn user_index(&self, item: usize) -> Option<usize> {
        self.rows.iter().find_map(|row| match row {
            Row::User { item: at, user } if *at == item => Some(*user),
            _ => None,
        })
    }

    /// Quote reply text above the box: the next message answers it.
    pub(super) fn reply_to(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        // "“I split it into 4 steps and…”" (15832).
        let preview = SharedString::from(chat::preview(text, 27));
        let text = text.to_string();
        self.composer.update(cx, |composer, cx| composer.set_reply(Some((preview, text)), window, cx));
    }

    /// "Rewind to here": drop what came after reply `item`.
    pub(super) fn rewind_after(&mut self, item: usize, window: &mut Window, cx: &mut Context<Self>) {
        let next = self.rows.iter().find_map(|row| match row {
            Row::User { item: at, user } if *at > item => Some((*at, *user)),
            _ => None,
        });
        match next {
            Some((at, user)) => self.ask_rewind(at, user, window, cx),
            None => notify(window, cx, Level::Info, "Nothing came after this reply"),
        }
    }

    /// Retry reply `item`: rewind to the message it answered, the files its
    /// attempt changed put back as Rewind's "Undo them too" does, and send
    /// that message again: the new attempt starts from the same files.
    pub(super) fn retry(&mut self, item: usize, window: &mut Window, cx: &mut Context<Self>) {
        let before = self.rows.iter().rev().find_map(|row| match row {
            Row::User { item: at, user } if *at < item => Some((*at, *user)),
            _ => None,
        });
        let Some((at, user)) = before else { return };
        let Some(Item::User { text, attachments, .. }) = self.session.read(cx).items().get(at).cloned() else { return };
        let files = {
            let session = self.session.read(cx);
            turn_changes(session.items(), at..session.items().len(), session.worker_edits(), session.cwd())
        };
        let view = cx.entity().downgrade();
        undo_files(&files, window, cx, move |_, files_undone, _, cx| {
            let _ = view.update(cx, |this, cx| {
                this.cancel_if_working(cx);
                this.session.update(cx, |session, cx| session.set_pending_rewind(None, cx));
                this.queued = Some((text, attachments));
                this.session.update(cx, |session, cx| session.rewind(user, files_undone, cx));
            });
        });
    }

    /// The reply's ⋯: Copy as Markdown, Quote in reply, Branch into a new
    /// task, Good answer, Report a problem.
    pub(super) fn open_reply_menu(&mut self, item: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.selection_popup = None;
        let text = self.shown().read(cx).items().get(item).and_then(chat::item_text).unwrap_or_default().to_string();
        let weak = cx.weak_entity();
        let (copy, quote, branch) = (text.clone(), text.clone(), weak.clone());
        let (good, bad) = (weak.clone(), weak.clone());
        let quote_view = weak.clone();
        let items = vec![
            MenuItem::new("Copy as Markdown")
                .icon(IconName::Copy)
                .on_select(move |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))),
            MenuItem::new("Quote in reply").icon(IconName::Reply).on_select(move |window, cx| {
                quote_view.update(cx, |this, cx| this.reply_to(&quote, window, cx)).ok();
            }),
            MenuItem::new("Branch into a new task").icon(IconName::GitFork).detail("keeps this chat").on_select(move |window, cx| {
                branch.update(cx, |this, cx| this.branch(item, window, cx)).ok();
            }),
            MenuItem::separator(),
            MenuItem::new("Good answer").icon(IconName::Check).on_select(move |window, cx| {
                good.update(cx, |this, cx| this.give_feedback(item, true, window, cx)).ok();
            }),
            MenuItem::new("Report a problem").icon(IconName::TriangleAlert).on_select(move |window, cx| {
                bad.update(cx, |this, cx| this.give_feedback(item, false, window, cx)).ok();
            }),
        ];
        // Its top-right corner 10px under the ⋯ (15832).
        let anchor = self.more_bounds.get();
        let menu =
            cx.new(|cx| Menu::new(items, point(anchor.right(), anchor.bottom() + px(10.)), Anchor::TopRight, window, cx).width(270.));
        self.open_menu(menu, window, cx);
        self.reply_menu = Some(item);
    }

    /// Whether `/btw` side-thread actions apply to this chat.
    fn can_btw(&self, cx: &App) -> bool {
        if self.agent.is_some() {
            return false;
        }
        let session = self.session.read(cx);
        if session.session_id().is_none() {
            return false;
        }
        let default_model = tasks::default_model(cx);
        let active_model = session.models().0.as_deref().or(default_model.as_deref());
        active_model.and_then(dove_agents::acp::parse_model_selector).is_none()
    }

    /// If the current window text selection lies wholly inside a single fenced
    /// code block of a reply, return that block's language (for context menu
    /// detail and "Copy as Markdown").
    fn selected_code_language(&self, selected: &str, cx: &App) -> Option<String> {
        let mut found: Option<(&str, Option<String>)> = None;
        for reply in self.replies.values() {
            for segment in &reply.segments {
                match segment {
                    Segment::Text { state, .. } => {
                        if !state.read(cx).selected_text().trim().is_empty() {
                            return None;
                        }
                    }
                    Segment::Code(block) => {
                        if block.selection.snapshot(cx).is_some() {
                            if found.is_some() {
                                return None;
                            }
                            found = Some((block.flat_code.as_ref(), block.language.as_ref().map(|lang| lang.to_string())));
                        }
                    }
                }
            }
        }
        // Reject selections that also spilled into non-reply chat elements
        // (command output, notices, diff previews, thoughts) outside `self.replies`.
        found.filter(|(code, _)| code.contains(selected)).and_then(|(_, lang)| lang)
    }

    /// Quote highlighted text above the composer so the user can type a
    /// follow-up question about it.
    fn ask_about_selection(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.selection_popup = None;
        TextSelection::clear(window, cx);
        self.reply_to(&text, window, cx);
        cx.notify();
    }

    /// Ask the AI immediately to explain the highlighted passage in context.
    fn explain_selection(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.selection_popup = None;
        TextSelection::clear(window, cx);
        let prompt = replying(Some(&text), "Explain this.".to_string());
        if let Some(agent) = self.agent.clone() {
            self.message_agent(agent, prompt, window, cx);
        } else {
            self.send(prompt, Vec::new(), window, cx);
        }
        cx.notify();
    }

    /// Quote highlighted text in the composer prefixed with `/btw ` so the
    /// user can ask a side question without derailing the current task.
    fn ask_selection_aside(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.selection_popup = None;
        TextSelection::clear(window, cx);
        self.reply_to(&text, window, cx);
        self.composer.update(cx, |composer, cx| {
            let existing = composer.text(cx);
            if !existing.trim_start().starts_with("/btw") {
                let prefixed = if existing.trim().is_empty() { "/btw ".to_string() } else { format!("/btw {existing}") };
                composer.set_text(prefixed, window, cx);
            }
            composer.focus(window, cx);
        });
        cx.notify();
    }

    /// Immediately fork a `/btw` side thread asking the AI to explain the
    /// highlighted passage without cluttering the main task.
    fn explain_selection_aside(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.selection_popup = None;
        TextSelection::clear(window, cx);
        let prompt = replying(Some(&text), "Explain this.".to_string());
        cx.emit(TaskViewEvent::Btw { text: prompt, attachments: Vec::new() });
        cx.notify();
    }

    /// Copy highlighted text and dismiss the selection toolbar.
    fn copy_selection(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.selection_popup = None;
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        TextSelection::clear(window, cx);
        cx.notify();
    }

    /// Right-click context menu on a chat selection.
    fn open_selection_menu(
        &mut self,
        text: String,
        language: Option<String>,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let weak = cx.weak_entity();
        let summary = selection_summary(&text, language.as_deref());
        let allow_btw = self.can_btw(cx);
        let copy_kbd = crate::palette::keys_in(&gpui_kit::component::input::Copy, &["TextView", "Root"], cx).unwrap_or_default();
        let (ask_text, explain_text, copy_text) = (text.clone(), text.clone(), text.clone());
        let (ask_view, explain_view, copy_view) = (weak.clone(), weak.clone(), weak.clone());
        let mut items = vec![
            MenuItem::header("Selection", Some(SharedString::from(summary))),
            MenuItem::new("Ask about this").ai().on_select(move |window, cx| {
                ask_view.update(cx, |this, cx| this.ask_about_selection(ask_text.clone(), window, cx)).ok();
            }),
            MenuItem::new("Explain").ai().on_select(move |window, cx| {
                explain_view.update(cx, |this, cx| this.explain_selection(explain_text.clone(), window, cx)).ok();
            }),
        ];
        if allow_btw {
            let (aside_text, aside_explain_text) = (text.clone(), text.clone());
            let (aside_view, aside_explain_view) = (weak.clone(), weak.clone());
            items.push(MenuItem::new("Ask in side thread").ai().detail("/btw").on_select(move |window, cx| {
                aside_view.update(cx, |this, cx| this.ask_selection_aside(aside_text.clone(), window, cx)).ok();
            }));
            items.push(MenuItem::new("Explain in side thread").ai().detail("/btw").on_select(move |window, cx| {
                aside_explain_view.update(cx, |this, cx| this.explain_selection_aside(aside_explain_text.clone(), window, cx)).ok();
            }));
        }
        items.push(MenuItem::separator());
        items.push(MenuItem::new("Copy").icon(IconName::Copy).kbd(copy_kbd).on_select(move |window, cx| {
            copy_view.update(cx, |this, cx| this.copy_selection(copy_text.clone(), window, cx)).ok();
        }));
        if let Some(lang) = language {
            let md = markdown_fenced_code(&text, Some(&lang));
            let md_view = weak.clone();
            items.push(MenuItem::new("Copy as Markdown").icon(IconName::Code).on_select(move |window, cx| {
                md_view.update(cx, |this, cx| this.copy_selection(md.clone(), window, cx)).ok();
            }));
        }
        let menu = cx.new(|cx| Menu::new(items, position + point(px(2.), px(2.)), Anchor::TopLeft, window, cx).width(248.));
        self.open_menu(menu, window, cx);
    }

    /// After a left-button drag or multi-click settles inside the chat, read
    /// the window selection and show the floating selection toolbar if non-empty.
    fn finish_selection_gesture(&mut self, end: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(start) = self.selection_press.take() else { return };
        let view = cx.weak_entity();
        window.defer(cx, move |window, cx| {
            let selected = TextSelection::selected_text(window, cx).trim().to_string();
            let _ = view.update(cx, |this, cx| {
                if selected.is_empty() || this.menu.is_some() || this.editing.is_some() {
                    if this.selection_popup.take().is_some() {
                        cx.notify();
                    }
                    return;
                }
                let language = this.selected_code_language(&selected, cx);
                let scroll_y = this.list.scroll_px_offset_for_scrollbar().y;
                this.selection_popup = Some(ChatSelectionPopup { text: selected, language, start, end, scroll_y });
                cx.notify();
            });
        });
    }

    /// Floating selection toolbar positioned over the highlighted text/code in
    /// the chat viewport.
    fn render_selection_toolbar(&self, t: &Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        let popup = self.selection_popup.as_ref()?;
        if self.menu.is_some() || self.editing.is_some() || self.rewind.is_some() {
            return None;
        }
        let chat = self.chat_bounds.get();
        let scroll_delta = self.list.scroll_px_offset_for_scrollbar().y - popup.scroll_y;
        let sel_top = f32::from(popup.start.y.min(popup.end.y) - chat.top() + scroll_delta) - 14.;
        let sel_bottom = f32::from(popup.start.y.max(popup.end.y) - chat.top() + scroll_delta) + 12.;
        let center_x = f32::from((popup.start.x + popup.end.x) * 0.5 - chat.left());
        let allow_btw = self.can_btw(cx);
        let toolbar_width = if allow_btw { 236. } else { 166. };
        let (left, top) = selection_toolbar_origin(
            center_x,
            sel_top,
            sel_bottom,
            toolbar_width,
            f32::from(chat.size.width),
            f32::from(chat.size.height),
        )?;
        let weak = cx.weak_entity();
        let (ask_text, explain_text, copy_text) = (popup.text.clone(), popup.text.clone(), popup.text.clone());
        let (ask_view, explain_view, copy_view) = (weak.clone(), weak.clone(), weak.clone());
        let mut actions = vec![
            SelectionToolbarAction {
                id: "chat-selection-ask".into(),
                label: "Ask".into(),
                aria_label: "Ask about selection".into(),
                icon: Some(IconName::Sparkles),
                tooltip: Some("Quote and ask a question about this".into()),
                primary: true,
                on_click: Box::new(move |window, cx| {
                    ask_view.update(cx, |this, cx| this.ask_about_selection(ask_text.clone(), window, cx)).ok();
                }),
            },
            SelectionToolbarAction {
                id: "chat-selection-explain".into(),
                label: "Explain".into(),
                aria_label: "Explain selection".into(),
                icon: None,
                tooltip: Some("Ask AI to explain this".into()),
                primary: false,
                on_click: Box::new(move |window, cx| {
                    explain_view.update(cx, |this, cx| this.explain_selection(explain_text.clone(), window, cx)).ok();
                }),
            },
        ];
        if allow_btw {
            let aside_text = popup.text.clone();
            let aside_view = weak.clone();
            actions.push(SelectionToolbarAction {
                id: "chat-selection-aside".into(),
                label: "Aside".into(),
                aria_label: "Ask in side thread".into(),
                icon: Some(IconName::GitFork),
                tooltip: Some("Ask in a /btw side thread without changing this task".into()),
                primary: false,
                on_click: Box::new(move |window, cx| {
                    aside_view.update(cx, |this, cx| this.ask_selection_aside(aside_text.clone(), window, cx)).ok();
                }),
            });
        }
        actions.push(SelectionToolbarAction {
            id: "chat-selection-copy".into(),
            label: SharedString::default(),
            aria_label: "Copy selection".into(),
            icon: Some(IconName::Copy),
            tooltip: Some("Copy".into()),
            primary: false,
            on_click: Box::new(move |window, cx| {
                copy_view.update(cx, |this, cx| this.copy_selection(copy_text.clone(), window, cx)).ok();
            }),
        });
        Some(selection_toolbar("chat-selection-toolbar", left, top, actions, self.selection_toolbar_bounds.clone(), t, cx))
    }

    /// A new task that goes on from here: it gets the chat shown up to
    /// reply `item`; this one stays as it is.
    fn branch(&mut self, item: usize, window: &mut Window, cx: &mut Context<Self>) {
        let session = self.session.read(cx);
        let items = self.shown().read(cx).items();
        let transcript: Vec<String> = items[..=item.min(items.len().saturating_sub(1))]
            .iter()
            .filter_map(|entry| match entry {
                Item::User { text, .. } if !crate::panes::agent::turns::is_injected(text) => Some(format!("**You:** {text}")),
                Item::Assistant { text, .. } if !text.trim().is_empty() => Some(format!("**AI:** {text}")),
                _ => None,
            })
            .collect();
        let prompt = format!(
            "This task branches off \"{}\". Here is that conversation so far; carry on from its end and wait for my next message.\n\n{}",
            session.title(),
            transcript.join("\n\n")
        );
        let options = tasks::StartOptions { permission: tasks::permission(&self.session, cx), model: session.models().0.clone() };
        if let Some(branch) = tasks::start(prompt, Vec::new(), options, window, cx) {
            super::open_task(branch, window, cx);
        }
    }

    /// Mark reply `item` good or report it; kept with the agent's other
    /// files (`feedback.jsonl`), so the answers can be looked at later.
    fn give_feedback(&mut self, item: usize, good: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.feedback.insert(item, good);
        // The reply is the chat shown's (an agent's own); the chat is the task.
        let (session, shown) = (self.session.read(cx), self.shown().read(cx));
        let entry = serde_json::json!({
            "chat": session.session_id().map(|id| id.to_string()),
            "item": shown.items().get(item).map(|item| item.id().to_string()),
            "verdict": if good { "good" } else { "problem" },
            "text": shown.items().get(item).and_then(chat::item_text),
            "model": shown.models().0.as_deref().or(session.models().0.as_deref()),
        });
        let saved = dove_agents::native::agent_dir().map(|dir| {
            use std::io::Write as _;
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(dir.join("feedback.jsonl"))
                .and_then(|mut file| writeln!(file, "{entry}"))
        });
        let text = match saved {
            Some(Ok(())) if good => "Marked as a good answer",
            Some(Ok(())) => "Reported; saved with the agent's feedback",
            _ => "Couldn't save the feedback",
        };
        notify(window, cx, Level::Info, text);
        cx.notify();
    }

    pub(super) fn open_menu(&mut self, menu: Entity<Menu>, window: &mut Window, cx: &mut Context<Self>) {
        let subscription = cx.subscribe_in(&menu, window, |this, _, event: &MenuEvent, _, cx| {
            if let MenuEvent::Dismissed = event {
                this.menu = None;
                this.reply_menu = None;
                this.step_menu = None;
                cx.notify();
            }
        });
        self.menu = Some((menu, subscription));
        cx.notify();
    }

    /// "+ Context": everything that can be attached.
    fn open_context_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        let symbols: Rc<dyn Fn(&mut Window, &mut App)> = Rc::new(move |window, cx| {
            let _ = this.update(cx, |this, cx| this.open_symbol_picker(window, cx));
        });
        let mut items = context_items(&self.composer, symbols, cx);
        if self.can_switch_flow(cx) {
            let session = self.session.clone();
            let pick: super::flow_pick::OnPick = Rc::new(move |flow, _, cx| {
                if let Some(flow) = flow {
                    session.update(cx, |session, cx| session.set_flow(flow, cx));
                }
            });
            let (current, pending) = {
                let session = self.session.read(cx);
                (session.flow().map(|flow| flow.id.clone()), session.pending_flow().and_then(super::flow_pick::id_of))
            };
            items.push(MenuItem::separator());
            items.push(super::flow_pick::flow_row(current.as_deref(), pending.as_deref(), None, pick, None, cx));
        }
        let anchor = self.composer.read(cx).add_anchor();
        let menu = cx.new(|cx| Menu::new(items, point(anchor.left() - px(87.), anchor.top() - px(8.)), Anchor::BottomLeft, window, cx));
        self.open_menu(menu, window, cx);
    }

    /// Flow picker opened from the composer's "No flow" pill.
    fn open_flow_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_switch_flow(cx) {
            return;
        }
        let session = self.session.clone();
        let pick: super::flow_pick::OnPick = Rc::new(move |flow, _, cx| {
            if let Some(flow) = flow {
                session.update(cx, |session, cx| session.set_flow(flow, cx));
            }
        });
        let (current, pending) = {
            let session = self.session.read(cx);
            (session.flow().map(|flow| flow.id.clone()), session.pending_flow().and_then(super::flow_pick::id_of))
        };
        let root = cx.try_global::<PaneDeps>().and_then(|deps| {
            let project = deps.project.read(cx);
            (!project.is_none()).then(|| project.root().to_path_buf())
        });
        let mut items = super::flow_pick::flow_items(current.as_deref(), pending.as_deref(), None, pick, cx);
        items.extend(super::flow_pick::default_team_items(current.as_deref(), root, None, cx));
        let anchor = self.composer.read(cx).flow_anchor();
        let menu = cx.new(|cx| {
            Menu::new(items, point(anchor.left(), anchor.top() - px(4.)), Anchor::BottomLeft, window, cx)
                .width(crate::pages::flows::default_team::MENU_W)
        });
        self.open_menu(menu, window, cx);
    }

    /// "+ Context › Symbols…": the picker over the box.
    fn open_symbol_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let anchor = self.composer.read(cx).add_anchor();
        let picker = cx.new(|cx| SymbolPicker::new(anchor, window, cx));
        let subscription = cx.subscribe_in(&picker, window, |this, _, event: &SymbolPickerEvent, window, cx| {
            if let SymbolPickerEvent::Picked(quote) = event {
                this.add_quote(quote.clone(), window, cx);
            }
            this.symbol_picker = None;
            this.composer.update(cx, |composer, cx| composer.focus(window, cx));
            cx.notify();
        });
        self.symbol_picker = Some((picker, subscription));
        cx.notify();
    }

    /// Put `quote` (a terminal's output, the problems, a symbol) in the box.
    pub(super) fn add_quote(&mut self, quote: Quote, window: &mut Window, cx: &mut Context<Self>) {
        self.composer.update(cx, |composer, cx| {
            composer.attach_lines(quote, window, cx);
            composer.focus(window, cx);
        });
    }

    pub(super) fn open_model_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.session.read(cx).models().0.clone().or_else(|| tasks::default_model(cx));
        let effort = self.session.read(cx).effort().and_then(|effort| effort.level.clone());
        let anchor = self.composer.read(cx).model_anchor();
        let session = self.session.clone();
        let set_effort = move |level, _: &mut Window, cx: &mut App| {
            session.update(cx, |session, cx| session.command(dove_agents::Command::SetThinking { level: Some(level) }, cx));
        };
        let this = cx.weak_entity();
        chat_picker(format!("task-model-{}", cx.entity_id()), current, effort, anchor, set_effort).open(
            window,
            cx,
            move |model, _, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.session.update(cx, |session, cx| session.set_model(model, cx));
                    this.sync_composer(cx);
                    this.focus_composer(window, cx);
                    cx.notify();
                });
            },
        );
    }

    pub(super) fn redraw_in(&self, after: Duration, cx: &mut Context<Self>) {
        let at = Instant::now() + after;
        if self.redraw_due.get().is_some_and(|due| due <= at && due > Instant::now()) {
            return;
        }
        self.redraw_due.set(Some(at));
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(after).await;
            this.update(cx, |this, cx| {
                this.redraw_due.set(None);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn compact(&mut self, cx: &mut Context<Self>) {
        self.session.update(cx, |session, cx| session.compact(cx));
    }

    /// A new task that takes this one's plan and changed files, so this
    /// one's context can end here.
    pub(super) fn continue_in_new_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let session = self.session.read(cx);
        let rows = tasks::plan_rows(session.items(), session.subagents());
        let plan: Vec<String> = rows
            .iter()
            .map(|row| format!("- [{}] {}", if row.status == dove_agents::PlanStatus::Done { "x" } else { " " }, row.text))
            .collect();
        let files: Vec<String> = session.work().files().iter().map(|file| format!("- `{}`", file.path.display())).collect();
        let prompt = format!(
            "Continue the task \"{}\" in a fresh context.\n\nThe plan so far:\n{}\n\nFiles it changed:\n{}\n\nPick up the next open step.",
            session.title(),
            plan.join("\n"),
            files.join("\n")
        );
        let options = tasks::StartOptions { permission: tasks::permission(&self.session, cx), model: session.models().0.clone() };
        if let Some(next) = tasks::start(prompt, Vec::new(), options, window, cx) {
            super::open_task(next, window, cx);
        }
    }

    pub(super) fn pause_all(&mut self, cx: &mut Context<Self>) {
        tasks::pause(&self.session, None, cx);
        cx.notify();
    }

    /// "Resume all": what you paused goes on, and what dove's closing cut
    /// off is taken up again.
    pub(super) fn resume_all(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.session.read(cx).status(), Status::Interrupted) {
            self.session.update(cx, |session, cx| session.command(dove_agents::Command::Resume, cx));
        }
        tasks::resume(&self.session, None, cx);
        cx.notify();
    }

    /// "Edit plan": the plan's steps in the box, to change and send back.
    pub(super) fn edit_plan(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let session = self.session.read(cx);
        let rows = tasks::plan_rows(session.items(), session.subagents());
        let steps: Vec<String> = rows.iter().enumerate().map(|(ix, row)| format!("{}. {}", ix + 1, row.text)).collect();
        let text = format!("Change the plan to:\n{}", steps.join("\n"));
        self.composer.update(cx, |composer, cx| composer.set_text(text, window, cx));
    }

    /// "Open in Agents ↗" (the Code view) or "See changes ↗" (the Agents tab).
    pub(super) fn plan_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let session = self.session.clone();
        match self.host {
            Host::CodePanel => crate::pages::agents::open_task(session, window, cx),
            Host::AgentsTab => crate::pages::changes::review_task(session, None, window, cx),
        }
    }

    /// "Show" on the pinned plan: scroll the plan card into view.
    pub(super) fn show_plan(&mut self, cx: &mut Context<Self>) {
        if let Some(row) = self.rows.iter().position(|row| *row == Row::Plan).and_then(|row| self.list_index_of(row)) {
            self.list.scroll_to_reveal_item(row);
        }
        cx.notify();
    }

    /// Bring request `approval` into view: a plan step's request sits in
    /// the plan card; the others always show above the box.
    pub fn show_request(&mut self, approval: &str, cx: &mut Context<Self>) {
        let session = self.session.read(cx);
        let held = session
            .subagents()
            .iter()
            .any(|agent| super::plan::approval_of(session.approvals(), agent).is_some_and(|request| &*request.id == approval));
        if held {
            self.show_plan(cx);
        }
    }

    /// Whether the chat is scrolled up from its end.
    fn scrolled_up(&self) -> bool {
        list_scrolled_up(&self.list, self.view_rows.len())
    }

    #[cfg(automation)]
    pub(crate) fn automation_state(&self) -> serde_json::Value {
        let top = self.list.logical_scroll_top();
        let viewport = self.list.viewport_bounds();
        let rect = |bounds: Bounds<Pixels>| {
            serde_json::json!({
                "x": f32::from(bounds.origin.x),
                "y": f32::from(bounds.origin.y),
                "width": f32::from(bounds.size.width),
                "height": f32::from(bounds.size.height),
            })
        };
        serde_json::json!({
            "scrolled_up": self.scrolled_up(),
            "view_rows": self.view_rows.len(),
            "scroll_top_item": top.item_ix,
            "scroll_top_offset": f32::from(top.offset_in_item),
            "viewport": rect(viewport),
            "latest_button": self.latest_button_bounds.get().map(rect),
        })
    }

    /// "● flaky watcher test is ready to review  Review": another task
    /// finished.
    fn render_ready(&self, t: &Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.host != Host::CodePanel {
            return None;
        }
        let ready =
            tasks::tasks(cx).into_iter().find(|task| task.column == tasks::Column::ReadyToReview && task.session != self.session)?;
        let session = ready.session.clone();
        Some(
            h_flex()
                .w_full()
                .flex_none()
                .gap(px(8.))
                .py(px(7.))
                .px(px(12.))
                .bg(with_alpha(t.green, 0x0f))
                .border_b_1()
                .border_color(t.border_subtle)
                .child(div().flex_none().size(px(6.)).rounded_full().bg(t.green))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(12.))
                        .text_color(t.text_secondary)
                        .child(SharedString::from(format!("{} is ready to review", ready.title))),
                )
                .child(
                    div()
                        .id("task-ready-review")
                        .control(accesskit::Role::Button, "Review", t)
                        .flex_none()
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.green)
                        .cursor_pointer()
                        .hover(|this| this.underline())
                        .child("Review")
                        .on_click(move |_, window, cx| crate::pages::changes::review_task(session.clone(), None, window, cx)),
                )
                .into_any_element(),
        )
    }

    /// "task/tiny · 12 files not in main yet  Review  Merge into main
    /// Discard": the task's work, all on a branch of its own, as the board's
    /// card offers it. While the task is still working (or has no unmerged
    /// files yet), shows the branch it is running on so it doesn't look like
    /// it runs on `main`.
    fn render_branch(&self, t: &Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.agent.is_some() {
            return None;
        }
        let working = {
            let session = self.session.read(cx);
            session.is_working() || session.has_live_flow_run()
        };
        if !working && let Some(branch) = tasks::branch::unmerged(&self.session, cx) {
            let action = |id: &'static str, label: SharedString, color: Hsla, run: Box<dyn Fn(&mut Window, &mut App)>| {
                div()
                    .id(id)
                    .control(accesskit::Role::Button, label.clone(), t)
                    .flex_none()
                    .text_size(px(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(color)
                    .cursor_pointer()
                    .hover(|this| this.underline())
                    .child(label)
                    .on_click(move |_, window, cx| run(window, cx))
            };
            let (review, merge, discard) = (self.session.clone(), self.session.clone(), self.session.clone());
            let files = if branch.files == 1 { "1 file".to_owned() } else { format!("{} files", branch.files) };
            return Some(
                h_flex()
                    .w_full()
                    .flex_none()
                    .gap(px(10.))
                    .py(px(7.))
                    .px(px(12.))
                    .bg(with_alpha(t.green, 0x0f))
                    .border_b_1()
                    .border_color(t.border_subtle)
                    .child(Icon::new(IconName::GitBranch).size(px(12.)).text_color(t.green))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.))
                            .text_color(t.text_secondary)
                            .child(SharedString::from(format!("{} · {files} not in {} yet", branch.branch, branch.base))),
                    )
                    .child(action(
                        "task-branch-review",
                        "Review".into(),
                        t.text_secondary,
                        Box::new(move |window, cx| crate::pages::changes::review_task(review.clone(), None, window, cx)),
                    ))
                    .child(action(
                        "task-branch-merge",
                        format!("Merge into {}", branch.base).into(),
                        t.green,
                        Box::new(move |window, cx| tasks::branch::merge(&merge, window, cx)),
                    ))
                    .child(action(
                        "task-branch-discard",
                        "Discard".into(),
                        t.red,
                        Box::new(move |window, cx| tasks::branch::discard(&discard, window, cx)),
                    ))
                    .into_any_element(),
            );
        }
        if tasks::branch::merged(&self.session, cx) {
            return None;
        }
        let branch = tasks::branch::of(&self.session, cx)?;
        Some(
            h_flex()
                .w_full()
                .flex_none()
                .gap(px(8.))
                .py(px(6.))
                .px(px(12.))
                .bg(t.surface_subtle)
                .border_b_1()
                .border_color(t.border_subtle)
                .child(Icon::new(IconName::GitBranch).size(px(12.)).text_color(t.blue))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(t.mono_font.clone())
                        .text_size(px(11.5))
                        .text_color(t.text_secondary)
                        .child(SharedString::from(format!("{} · off {}", branch.branch, branch.base))),
                )
                .into_any_element(),
        )
    }

    /// Requests no plan step holds: the lead's own, a question.
    fn render_loose_requests(&self, keyboard: bool, t: &Tokens, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let session = self.session.read(cx);
        let held: Vec<Arc<str>> = session
            .subagents()
            .iter()
            .filter_map(|agent| super::plan::approval_of(session.approvals(), agent).map(|approval| approval.id.clone()))
            .collect();
        let loose: Vec<dove_agents::Approval> = session.approvals().filter(|approval| !held.contains(&approval.id)).cloned().collect();
        loose
            .iter()
            .map(|approval| {
                div().w_full().px(px(14.)).pb(px(10.)).child(self.render_request(approval, true, keyboard, t, cx)).into_any_element()
            })
            .collect()
    }

    /// In an agent's own chat, its request (Allow, a question): no plan
    /// card holds it there.
    fn render_agent_requests(&self, agent: &str, keyboard: bool, t: &Tokens, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let session = self.session.read(cx);
        let request =
            tasks::find_agent(session.subagents(), agent).and_then(|agent| super::plan::approval_of(session.approvals(), agent)).cloned();
        request
            .iter()
            .map(|approval| {
                div().w_full().px(px(14.)).pb(px(10.)).child(self.render_request(approval, true, keyboard, t, cx)).into_any_element()
            })
            .collect()
    }
}

/// Whether the plan card, `painted` where it is (`None`: the list drew only
/// rows above or below it), is out of the chat's `viewport`: above it
/// (5300, 7100) or below.
fn plan_scrolled_away(painted: Option<Bounds<Pixels>>, viewport: Bounds<Pixels>) -> bool {
    viewport.size.height > px(0.) && painted.is_none_or(|card| card.bottom() <= viewport.top() || card.top() >= viewport.bottom())
}

/// Put `files` back as they were before the agents changed them, and close
/// the tabs of the ones that go (a file they made), asking first when one
/// changed since (your own edits would go too). Then `then` gets what each
/// file held before (for Undo), and whether every one is back; Cancel on
/// the question leaves everything as it is, `then` too. With nothing to ask,
/// `then` still runs after the current update: callers call this from the
/// view `then` updates.
pub(super) fn undo_files(
    files: &[FileChanges],
    window: &mut Window,
    cx: &mut App,
    then: impl FnOnce(Vec<(PathBuf, Option<String>)>, bool, &mut Window, &mut App) + 'static,
) {
    let plan = undo_plan(files, |path| std::fs::read_to_string(path).ok());
    let warning = edited_since(&plan);
    let finish = move |window: &mut Window, cx: &mut App| {
        let restored = plan.steps.iter().map(|(path, _)| (path.clone(), std::fs::read_to_string(path).ok())).collect();
        let errors = apply_undo(&plan);
        if !errors.is_empty() {
            notify(window, cx, Level::Error, format!("Couldn't restore {}", errors.join("; ")));
        }
        crate::workspace::close_removed(plan.removed(), window, cx);
        then(restored, errors.is_empty() && plan.unrestorable.is_empty(), window, cx);
    };
    let Some(warning) = warning else { return window.defer(cx, finish) };
    let answer = Confirm::new("Put back the files the agent changed?").detail(warning).danger("Put back").cancel("Cancel").ask(window, cx);
    window
        .spawn(cx, async move |cx| {
            if let Some(0) = answer.await {
                let _ = cx.update(finish);
            }
        })
        .detach();
}

/// What putting the files back would drop: the files changed since the
/// agents' edits, by name.
fn edited_since(plan: &UndoPlan) -> Option<String> {
    if plan.edited_since.is_empty() {
        return None;
    }
    let names: Vec<String> = plan
        .edited_since
        .iter()
        .map(|path| path.file_name().map_or_else(|| path.display().to_string(), |name| name.to_string_lossy().into_owned()))
        .collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    Some(format!("{} changed since; putting the files back drops those changes too.", join_and(&names)))
}

/// Each task's unsent box while another shows (or none), by session.
#[derive(Default)]
struct Drafts(HashMap<EntityId, Draft>);

impl Global for Drafts {}

/// Message `item` back in the box: what you wrote, what was attached, and
/// the passage it replied to (its leading "> " lines) quoted above the box
/// again. `None`: it isn't a message.
pub(super) fn draft_of(item: &Item) -> Option<Draft> {
    let Item::User { text, attachments, .. } = item else { return None };
    let (passage, said) = chat::split_passage(text);
    let reply = passage.map(|passage| (SharedString::from(chat::preview(&passage, 27)), passage));
    Some(Draft { text: said.to_string(), attachments: attachments.clone(), quotes: Vec::new(), reply })
}

/// `said` as the box sends it: after the passage it replies to, if any.
fn replying(passage: Option<&str>, said: String) -> String {
    match passage {
        Some(passage) => format!("{}\n\n{said}", quote_block(passage)),
        None => said,
    }
}

/// The "Rewind" button: yellow, dark text, named for screen readers.
fn rewind_button(t: &Tokens) -> Stateful<Div> {
    div()
        .id("rewind-confirm")
        .control(accesskit::Role::Button, "Rewind", t)
        .flex_none()
        .py(px(4.))
        .px(px(11.))
        .rounded(px(6.))
        .bg(t.yellow)
        .text_size(px(12.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(t.chrome_bg)
        .cursor_pointer()
        .hover(|this| this.opacity(0.9))
        .child("Rewind")
}

/// "a, b and c".
fn join_and(parts: &[&str]) -> String {
    match parts {
        [] => String::new(),
        [one] => (*one).to_string(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// How full the context would be once the items from `from` on are gone:
/// the share of the conversation's text before it.
pub(super) fn context_after(items: &[Item], from: usize, used: f32) -> f32 {
    let size = |item: &Item| match item {
        Item::User { text, .. } | Item::Assistant { text, .. } | Item::Thinking { text, .. } => text.len(),
        Item::Tool(call) => call.output.len() + call.title.len(),
        _ => 0,
    };
    let total: usize = items.iter().map(size).sum();
    if total == 0 {
        return used;
    }
    let kept: usize = items[..from.min(items.len())].iter().map(size).sum();
    used * kept as f32 / total as f32
}

/// The agent's own turn runs. An agent it handed work to asking for you
/// puts the session in "needs you" without starting a turn, and a lead
/// whose turn ended while its agents work holds for them: either way its
/// chat box keeps Send, and nothing in its chat is being written.
pub(super) fn turn_runs(session: &AgentSession) -> bool {
    session.is_working() && !session.is_held() && session.turn_started().is_some()
}

/// A message that never left: the last of yours, followed only by an
/// error, with the turn over.
fn unsent(session: &AgentSession) -> Option<usize> {
    // The lead's turn, not the task: a lead whose turn failed holds for the
    // agents still at work, and the task reads Working (or Needs you).
    if turn_runs(session) {
        return None;
    }
    let items = session.items();
    let last_user =
        items.iter().rposition(|item| matches!(item, Item::User { text, .. } if !crate::panes::agent::turns::is_injected(text)))?;
    let after = &items[last_user + 1..];
    let errored = after.iter().any(|item| matches!(item, Item::Notice { level: NoticeLevel::Error, .. }));
    let answered =
        after.iter().any(|item| matches!(item, Item::Assistant { text, .. } if !text.trim().is_empty()) || matches!(item, Item::Tool(_)));
    (errored && !answered).then_some(last_user)
}

/// The model's name and its provider's logo for the box ("Opus 5.5").
fn model_label(model: Option<&str>, cx: &App) -> Option<(SharedString, Option<&'static str>)> {
    let model = model?;
    let name = tasks::model_choices(cx)
        .into_iter()
        .find(|choice| &*choice.id == model)
        .map(|choice| SharedString::from(super::model_menu::short_name(&choice.name).to_string()))
        .unwrap_or_else(|| SharedString::from(pretty_model(model)));
    Some((name, crate::chrome::provider_logo::logo(model, model.split_once('/').map(|(provider, _)| provider))))
}

/// "anthropic/claude-opus-5-5" as "Opus 5.5".
pub(crate) fn pretty_model(model: &str) -> String {
    let id = model.rsplit('/').next().unwrap_or(model);
    let id = id.strip_prefix("claude-").unwrap_or(id);
    let mut words: Vec<String> = Vec::new();
    for part in id.split('-') {
        match (words.last_mut(), part.parse::<u32>()) {
            (Some(last), Ok(number)) if last.chars().last().is_some_and(|c| c.is_ascii_digit()) => {
                last.push('.');
                last.push_str(&number.to_string());
            }
            _ => {
                let mut chars = part.chars();
                words.push(chars.next().map_or_else(String::new, |first| first.to_uppercase().chain(chars).collect()));
            }
        }
    }
    words.join(" ")
}

/// Put `code` in `composer`: lines as quoted lines, a file or folder as an
/// attachment.
pub(super) fn add_code(composer: &Entity<Composer>, code: Vec<CodeRef>, window: &mut Window, cx: &mut App) {
    let root = cx.try_global::<PaneDeps>().map(|deps| deps.project.read(cx).root().to_path_buf());
    composer.update(cx, |composer, cx| {
        let mut paths = Vec::new();
        for code in code {
            match (code.lines, code.text) {
                (Some((first, last)), Some(text)) => {
                    let place = root
                        .as_deref()
                        .and_then(|root| code.path.strip_prefix(root).ok())
                        .map_or_else(|| code.path.to_string_lossy().into_owned(), |path| path.to_string_lossy().replace('\\', "/"));
                    let quote = Quote {
                        excerpt: Excerpt {
                            path: place,
                            first: first as usize,
                            last: last as usize,
                            language: crate::panes::language_for(&code.path).to_owned(),
                            code: text.trim_end_matches('\n').to_owned(),
                            marked: None,
                            labelled: true,
                        },
                        before: false,
                        source: Source::File,
                    };
                    composer.attach_lines(quote, window, cx);
                }
                _ => paths.push(code.path),
            }
        }
        if !paths.is_empty() {
            composer.attach_paths(paths, window, cx);
        }
        composer.focus(window, cx);
    });
}

/// The "+ Context" menu's rows ("Agents panel · interactions" › + Context).
/// `symbols` opens the host's symbol picker.
pub(super) fn context_items(composer: &Entity<Composer>, symbols: Rc<dyn Fn(&mut Window, &mut App)>, cx: &App) -> Vec<MenuItem> {
    let workspace = cx.try_global::<PaneDeps>().and_then(|deps| deps.workspace.upgrade());
    let open: Vec<PathBuf> = workspace.as_ref().map(|workspace| workspace.read(cx).open_file_paths(cx)).unwrap_or_default();
    let output = workspace.as_ref().and_then(|workspace| workspace.read(cx).terminal_output(cx));
    let (errors, warnings) = crate::panes::problems::counts(cx);
    let changed: Vec<PathBuf> = cx
        .try_global::<PaneDeps>()
        .and_then(|deps| {
            let project = deps.project.read(cx);
            let root = project.git_root()?.to_path_buf();
            Some(project.git()?.files.iter().map(|file| root.join(&file.path)).collect())
        })
        .unwrap_or_default();
    let (files, tabs, git, web, image) = (composer.clone(), composer.clone(), composer.clone(), composer.clone(), composer.clone());
    let (problems, terminal) = (composer.clone(), composer.clone());
    let ran = output.as_ref().map(|(source, _)| source.clone()).unwrap_or_default();
    vec![
        MenuItem::new("Files and folders…")
            .icon(IconName::FileText)
            .kbd("@")
            .on_select(move |window, cx| files.update(cx, |composer, cx| composer.choose_files(true, window, cx))),
        MenuItem::new("Symbols…").icon(IconName::Braces).kbd("#").on_select(move |window, cx| symbols(window, cx)),
        MenuItem::separator(),
        MenuItem::new("Open tabs").icon(IconName::Columns2).detail(open.len().to_string()).disabled(open.is_empty()).on_select(
            move |window, cx| {
                let paths = open.clone();
                tabs.update(cx, |composer, cx| composer.attach_paths(paths, window, cx));
            },
        ),
        MenuItem::new("Terminal output").icon(IconName::Terminal).detail(ran).disabled(output.is_none()).on_select(move |window, cx| {
            if let Some((source, text)) = output.clone() {
                let quote = Quote::text(&source, &text, Source::Output);
                terminal.update(cx, |composer, cx| composer.attach_lines(quote, window, cx));
            }
        }),
        MenuItem::new("Problems")
            .icon(IconName::TriangleAlert)
            .detail((errors + warnings).to_string())
            .disabled(errors + warnings == 0)
            .on_select(move |window, cx| {
                let report = problems_report(cx);
                if !report.is_empty() {
                    let quote = Quote::text("Problems", &report, Source::Problems);
                    problems.update(cx, |composer, cx| composer.attach_lines(quote, window, cx));
                }
            }),
        MenuItem::new("Git changes")
            .icon(IconName::GitBranch)
            .detail(format!("{} files", changed.len()))
            .disabled(changed.is_empty())
            .on_select(move |window, cx| {
                let paths = changed.clone();
                git.update(cx, |composer, cx| composer.attach_paths(paths, window, cx));
            }),
        MenuItem::separator(),
        MenuItem::new("A web page…").icon(IconName::Globe).on_select(move |window, cx| {
            web.update(cx, |composer, cx| {
                let text = composer.text(cx);
                composer.set_text(format!("{text}{}Read this page: https://", if text.is_empty() { "" } else { "\n" }), window, cx);
            })
        }),
        MenuItem::new("An image or screenshot…")
            .icon(IconName::Paperclip)
            .kbd(crate::palette::keys_in(&gpui_kit::component::input::Paste, &["Input"], cx).unwrap_or_default())
            .on_select(move |window, cx| image.update(cx, |composer, cx| composer.choose_files(false, window, cx))),
    ]
}

/// The problems the editor reports, one a line as a compiler prints them
/// ("crates/x/src/a.rs:12:5: error: …"), errors first.
fn problems_report(cx: &mut App) -> String {
    let root = cx.try_global::<PaneDeps>().map(|deps| deps.project.read(cx).root().to_path_buf());
    let store = crate::panes::problems::store(cx);
    let store = store.read(cx);
    let mut lines: Vec<(bool, String)> = Vec::new();
    for file in store.files() {
        let path = file.path.as_deref().map(|path| {
            let shown = root.as_deref().and_then(|root| path.strip_prefix(root).ok()).unwrap_or(path);
            shown.to_string_lossy().replace('\\', "/")
        });
        for problem in &file.problems {
            let diagnostic = &problem.diagnostic;
            let severity = match diagnostic.severity {
                dove_build::Severity::Error => "error",
                dove_build::Severity::Warning => "warning",
                dove_build::Severity::Note => "note",
                dove_build::Severity::Help => "help",
            };
            let place = match (&path, diagnostic.line, diagnostic.col) {
                (None, ..) => String::new(),
                (Some(path), 0, _) => format!("{path}: "),
                (Some(path), line, 0) => format!("{path}:{line}: "),
                (Some(path), line, col) => format!("{path}:{line}:{col}: "),
            };
            lines.push((severity == "error", format!("{place}{severity}: {}", problem.message.replace('\n', " "))));
        }
    }
    lines.sort_by_key(|(error, _)| !error);
    lines.into_iter().map(|(_, line)| line).collect::<Vec<_>>().join("\n")
}

impl Render for TaskView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let this = cx.entity();
        let chat_width = self.list.viewport_bounds().size.width;
        self.chat_width = chat_width.min(super::COLUMN_WIDTH);
        let chat = list(self.list.clone(), move |ix, window, cx| {
            let row = this.update(cx, |this, cx| this.render_row(ix, window, cx));
            div().w_full().child(super::column().child(row)).into_any_element()
        })
        .size_full()
        .into_any_element();
        // The plan card reports where it is painted; after the list, `watch`
        // checks that against the chat's view and draws again when the
        // card went out of view or came back (a card scrolled far away is
        // not painted at all, so nothing else would).
        let has_plan = self.agent.is_none() && self.rows.contains(&Row::Plan);
        let pinned = (has_plan && self.plan_away.get())
            .then(|| crate::motion::pop_in("chat-pinned-plan-in", self.render_pinned_plan(&t, cx), -8., cx));
        let scrolled_up = self.scrolled_up();
        let view_row_count = self.view_rows.len();
        self.plan_bounds.set(None);
        let watch = {
            let (slot, away, reveal, list, view) =
                (self.plan_bounds.clone(), self.plan_away.clone(), self.reveal_row.clone(), self.list.clone(), cx.weak_entity());
            canvas(
                move |_, window, _| {
                    let now = has_plan && plan_scrolled_away(slot.get(), list.viewport_bounds());
                    // Rows that go by the chat's width need its new one, and
                    // layout changes (resizing, folding a log, measuring new
                    // rows) can flip whether the chat is scrolled up from its end.
                    let mut redraw = now != away.replace(now)
                        || list.viewport_bounds().size.width != chat_width
                        || list_scrolled_up(&list, view_row_count) != scrolled_up;
                    if let Some(row) = reveal.take()
                        && let Some(bounds) = list.bounds_for_item(row)
                    {
                        let below = bounds.bottom() - list.viewport_bounds().bottom();
                        if below > px(0.) {
                            list.scroll_by(below);
                            redraw = true;
                        }
                    }
                    if redraw {
                        window.on_next_frame(move |_, cx| {
                            view.update(cx, |_, cx| cx.notify()).ok();
                        });
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full()
        };
        let ready = self.render_ready(&t, cx);
        // Held by Settings › Agents › Tasks at once: nothing has read its
        // prompt yet, so the chat shows it and why it waits: a new task's
        // in place of the chat, a follow-up's under what was said before.
        let held = if self.agent.is_none() {
            crate::ai::queue::held(&self.session, cx).map(|held| held_card(held, &self.session, &t))
        } else {
            None
        };
        let follow_up = held.is_some() && self.session.read(cx).items().iter().any(|item| matches!(item, Item::User { .. }));
        let (held, held_follow_up) = if follow_up { (None, held) } else { (held, None) };
        let branch = self.render_branch(&t, cx);
        let interrupted = interrupted_line(&self.session, &t, cx);
        let keyboard = window.last_input_was_keyboard();
        let loose = match self.agent.clone() {
            None => self.render_loose_requests(keyboard, &t, cx),
            Some(agent) => self.render_agent_requests(&agent, keyboard, &t, cx),
        };
        let held_merges = super::held::render_held_merges(&self.session, self.agent.as_deref(), &t, cx);
        self.latest_button_bounds.set(None);
        // Not while a rewind waits on you: its card is what to look at.
        let latest = (scrolled_up && self.rewind.is_none()).then(|| {
            let list = self.list.clone();
            let latest_bounds = self.latest_button_bounds.clone();
            let hover_bg = t.raised_bg.blend(t.hover_bg);
            let pill = h_flex()
                .id("chat-latest")
                .relative()
                .control(accesskit::Role::Button, "Jump to the latest", &t)
                .gap(px(5.))
                .py(px(4.))
                .px(px(10.))
                .rounded(px(13.))
                .bg(t.raised_bg)
                .border_1()
                .border_color(t.border_strong)
                .shadow(vec![Tokens::drop_shadow(&t, 4., 12., 0x60)])
                .cursor_pointer()
                .block_mouse_except_scroll()
                .hover(move |this| this.bg(hover_bg))
                .child(canvas(move |bounds, _, _| latest_bounds.set(Some(bounds)), |_, _, _, _| {}).absolute().top_0().left_0().size_full())
                .child(Icon::new(IconName::ArrowDown).size(px(13.)).text_color(t.text))
                .child(div().text_size(px(12.)).text_color(t.text).child("Latest"))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.selection_press = None;
                    list.scroll_to_end();
                    cx.notify();
                }));
            div().absolute().bottom(px(8.)).left_0().right_0().flex().justify_center().child(crate::motion::pop_in(
                "chat-latest-in",
                pill,
                8.,
                cx,
            ))
        });
        let card = self.context_card.then(|| {
            let session = self.session.read(cx);
            let anchor = self.composer.read(cx).ring_anchor();
            ContextCard::new(session.usage().clone(), session.items(), anchor).render(
                &t,
                cx,
                cx.listener(|this, _: &MouseDownEvent, _, cx| {
                    this.context_card = false;
                    cx.notify();
                }),
            )
        });
        let parent_alert = self.render_parent_alert(&t, cx);
        // A flow task: its flow, its steps and what the flow asks you (flow_runs).
        let flow = if self.agent.is_none() { crate::flow_runs::task::section(&self.session, window, cx) } else { None };
        // A task on no flow of its own that paused (sheet 151912's cards).
        let paused = if self.agent.is_none() && flow.is_none() { crate::flow_runs::task::loose(&self.session, window, cx) } else { None };
        // Its steps say what each agent does: no plan card under them.
        let pinned = pinned.filter(|_| flow.is_none());
        // Its turn or post-entry flow runs: Enter queues, Ctrl+Enter steers (the hint under the box).
        let busy = self.agent.is_none() && {
            let session = self.session.read(cx);
            turn_runs(session) || (!session.is_held() && session.has_live_flow_run())
        };
        // An agent's chat says "Steer Worker…" while it works.
        let placeholder = self.placeholder(cx);
        if placeholder != self.placeholder {
            self.placeholder = placeholder.clone();
            self.composer.update(cx, |composer, cx| composer.set_placeholder(placeholder, window, cx));
        }
        self.selection_toolbar_bounds.set(None);
        let selection_bar = self.render_selection_toolbar(&t, cx);
        let chat_bounds = self.chat_bounds.clone();
        v_flex()
            .id("task-view")
            .relative()
            .track_focus(&self.focus_handle)
            // Dismiss the floating selection toolbar when clicking outside the chat pane.
            .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                if this.selection_popup.take().is_some() {
                    cx.notify();
                }
            }))
            .capture_any_mouse_down(cx.listener(|this, event: &MouseDownEvent, _, cx| {
                if this.selection_toolbar_bounds.get().is_some_and(|bounds| bounds.contains(&event.position)) {
                    return;
                }
                if event.button == MouseButton::Left
                    && !this.chat_bounds.get().contains(&event.position)
                    && this.selection_popup.take().is_some()
                {
                    cx.notify();
                }
            }))
            // Esc closes the selection toolbar or context card over the box
            // before the box takes it as Stop.
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" && !event.keystroke.modifiers.modified() {
                    if this.selection_popup.take().is_some() {
                        TextSelection::clear(window, cx);
                        cx.stop_propagation();
                        cx.notify();
                    } else if this.context_card {
                        this.context_card = false;
                        cx.stop_propagation();
                        cx.notify();
                    }
                }
            }))
            .size_full()
            // Files dropped anywhere on the chat attach to its box. Its
            // popovers occlude, so a drop on them is refused on purpose.
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                this.composer.update(cx, |composer, cx| composer.attach_paths(paths.paths().to_vec(), window, cx));
            }))
            .on_drop(cx.listener(|this, drag: &DraggedEntries, window, cx| {
                drag.clear_tree(cx);
                this.composer.update(cx, |composer, cx| composer.attach_paths(drag.paths().to_vec(), window, cx));
            }))
            .children(parent_alert)
            .children(flow)
            .children(paused)
            .children(pinned)
            .children(ready)
            .children(held)
            .children(branch)
            .child(
                div()
                    .id("task-chat-viewport")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .capture_any_mouse_down(cx.listener(|this, event: &MouseDownEvent, window, cx| {
                        if this.selection_toolbar_bounds.get().is_some_and(|bounds| bounds.contains(&event.position))
                            || this.latest_button_bounds.get().is_some_and(|bounds| bounds.contains(&event.position))
                        {
                            return;
                        }
                        match event.button {
                            MouseButton::Left => {
                                if !event.modifiers.shift
                                    || this.selection_popup.is_some()
                                    || this.focus_handle.contains_focused(window, cx)
                                {
                                    this.selection_press = Some(event.position);
                                }
                                if this.selection_popup.take().is_some() {
                                    cx.notify();
                                }
                            }
                            MouseButton::Right => {
                                let has_chat_selection = this.selection_popup.is_some() || this.focus_handle.contains_focused(window, cx);
                                let selected = if has_chat_selection {
                                    let live = TextSelection::selected_text(window, cx).trim().to_string();
                                    if live.is_empty() {
                                        this.selection_popup.as_ref().map(|popup| popup.text.clone()).unwrap_or_default()
                                    } else {
                                        live
                                    }
                                } else {
                                    String::new()
                                };
                                if !selected.is_empty() {
                                    let language = this
                                        .selected_code_language(&selected, cx)
                                        .or_else(|| this.selection_popup.as_ref().and_then(|popup| popup.language.clone()));
                                    this.selection_popup = None;
                                    this.selection_press = None;
                                    cx.stop_propagation();
                                    this.open_selection_menu(selected, language, event.position, window, cx);
                                }
                            }
                            _ => {}
                        }
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseUpEvent, window, cx| {
                            this.finish_selection_gesture(event.position, window, cx);
                        }),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseUpEvent, window, cx| {
                            this.finish_selection_gesture(event.position, window, cx);
                        }),
                    )
                    .child(chat)
                    .child(watch)
                    .child(canvas(move |bounds, _, _| chat_bounds.set(bounds), |_, _, _, _| {}).absolute().top_0().left_0().size_full())
                    .child(crate::kit::scrollbar("chat-scrollbar", &self.list, &t))
                    .children(latest)
                    .children(selection_bar),
            )
            .children(held_follow_up.map(|held| super::column().flex_none().child(held)))
            .children(loose.into_iter().map(|request| super::column().flex_none().child(request)))
            .children(held_merges.map(|banner| super::column().flex_none().child(banner)))
            .children(interrupted.map(|line| super::column().flex_none().child(line)))
            .children(
                self.agent
                    .is_none()
                    .then(|| super::queued::queued_rows(&self.session, &self.composer, &t, cx))
                    .flatten()
                    .map(|rows| super::column().flex_none().child(rows)),
            )
            .child(super::column().flex_none().px(px(10.)).pb(px(10.)).child(self.composer.clone()))
            .children(busy.then(|| super::queued::hint(&t)))
            .children(self.menu.as_ref().map(|(menu, _)| menu_overlay(menu, cx)))
            .children(self.symbol_picker.as_ref().map(|(picker, _)| deferred(picker.clone()).with_priority(2)))
            .child(drop_target(&t))
            .children(card)
    }
}

impl TaskView {
    /// Slim amber alert strip shown at the top of a `/btw` side thread whenever
    /// its parent main task hits `Needs you` (an approval or question).
    fn render_parent_alert(&self, t: &Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        let root_id = self.session.read(cx).side_thread_root()?.clone();
        let parent = crate::agents::AgentStore::read_global(cx).session_of_chat(&root_id, cx)?;
        let summary = tasks::summarize(&parent, cx);
        if summary.column != tasks::Column::NeedsYou {
            return None;
        }
        let reason = summary
            .request
            .as_ref()
            .map(|req| req.detail.as_deref().unwrap_or(req.title.as_ref()).to_string())
            .unwrap_or_else(|| "waiting for you".to_owned());
        let label = SharedString::from(format!("Main task needs approval: {reason}"));
        let jump_id = root_id.clone();
        Some(
            h_flex()
                .id("btw-parent-alert")
                .flex_none()
                .w_full()
                .gap(px(8.))
                .py(px(6.))
                .pl(px(12.))
                .pr(px(10.))
                .bg(with_alpha(t.yellow, 0x24))
                .border_b_1()
                .border_color(with_alpha(t.yellow, 0x55))
                .items_center()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.yellow)
                        .child(label),
                )
                .child(
                    Btn::new("btw-parent-jump", "Jump back")
                        .small()
                        .on_click(move |_, window, cx| super::jump_to_parent(jump_id.clone(), window, cx)),
                )
                .into_any_element(),
        )
    }
}

/// The line over the box of a chat that dove's closing cut off: what it
/// cut off and Resume, which takes the task and every agent it had at work
/// up again (as Tasks at once allows). In a worker's chat too, where it
/// resumes the lead.
fn interrupted_line(session: &Entity<AgentSession>, t: &Tokens, cx: &App) -> Option<AnyElement> {
    let cut = session.read(cx).interruption()?;
    let session = session.clone();
    Some(
        h_flex()
            .id("task-interrupted")
            .flex_none()
            .w_full()
            .px(px(14.))
            .pb(px(8.))
            .gap(px(7.))
            .items_center()
            .child(Icon::new(IconName::CirclePause).flex_none().size(px(13.)).text_color(t.warning))
            .child(div().flex_1().min_w_0().truncate().text_size(px(12.)).text_color(t.text_secondary).child(cut.line()))
            .child(
                Btn::new("task-interrupted-resume", "Resume")
                    .small()
                    .primary()
                    .tooltip(cut.hint())
                    .on_click(move |_, _, cx| crate::ai::queue::resume_or_wait(&session, cx)),
            )
            .into_any_element(),
    )
}

/// A task Tasks at once holds: the prompt it starts with, as your bubble,
/// and why it waits ("5 tasks at once; 5 are working"), with Start now
/// (past Tasks at once) and Stop. Kept from before dove closed, it waits
/// for you: Start sends its prompt as soon as a slot is free.
pub(crate) fn held_card(held: crate::ai::queue::Held, session: &Entity<AgentSession>, t: &Tokens) -> AnyElement {
    let (head, foot) = if held.parked {
        ("Waiting for you to start it", "Start sends its prompt once a slot is free.")
    } else {
        ("Waiting for a free slot", "It starts when one of them finishes, or now with Start now.")
    };
    let note = v_flex()
        .min_w_0()
        .gap(px(2.))
        .child(div().text_size(px(12.5)).text_color(t.text).child(head))
        .child(div().text_size(px(12.)).text_color(t.text_muted).child(format!("{}. {foot}", held.reason)));
    let (start, stop) = (session.clone(), session.clone());
    let start = if held.parked {
        Btn::new("held-task-start", "Start").small().primary().on_click(move |_, _, cx| crate::ai::queue::unpark(&start, cx))
    } else {
        Btn::new("held-task-start", "Start now").small().on_click(move |_, _, cx| crate::ai::queue::start_now(&start, cx))
    };
    let stop = Btn::new("held-task-stop", "Stop").small().on_click(move |_, _, cx| crate::ai::queue::stop(&stop, cx));
    v_flex()
        .id("held-task")
        .flex_none()
        .w_full()
        .px(px(14.))
        .pt(px(12.))
        .gap(px(10.))
        .child(super::chat::said_bubble(held.prompt.into(), session, t))
        .child(
            h_flex()
                .w_full()
                .items_start()
                .gap(px(7.))
                .child(Icon::new(IconName::Clock).flex_none().mt(px(2.)).size(px(13.)).text_color(t.text_muted))
                .child(note)
                .child(h_flex().flex_none().ml_auto().gap(px(6.)).child(start).child(stop)),
        )
        .into_any_element()
}

/// What Stop asks before it stops a task with `working` agents at work, or
/// one Esc asked to stop (`ask`): the question and the line under it.
/// `None`: nothing to ask, it stops (Stop clicked on a task working alone).
fn stop_question(working: usize, ask: bool) -> Option<(String, &'static str)> {
    const TEAM: &str = "They stop where they are. What they changed is kept, and Resume goes on from there.";
    match working {
        0 if ask => Some(("Stop this task?".into(), "It stops where it is. What it changed is kept, and Resume goes on from there.")),
        0 => None,
        1 => Some(("Stop this task and its agent?".into(), TEAM)),
        count => Some((format!("Stop this task and its {count} agents?"), TEAM)),
    }
}

/// Ask `question` (Stop / Keep working; Enter stops, Esc keeps it working),
/// then `stop`; without a question, `stop` at once.
fn confirm_stop(question: Option<(String, &'static str)>, window: &mut Window, cx: &mut App, stop: impl FnOnce(&mut App) + 'static) {
    let Some((title, detail)) = question else { return stop(cx) };
    let answer = Confirm::new(title).detail(detail).danger("Stop").cancel("Keep working").default_choice(0).ask(window, cx);
    window
        .spawn(cx, async move |cx| {
            if let Some(0) = answer.await {
                let _ = cx.update(|_, cx| stop(cx));
            }
        })
        .detach();
}

/// The chat's one drop highlight: hidden until attachable files are dragged
/// over the chat, then a blue outline over all of it saying a drop attaches
/// them. Uses `drag_over` (not `group_drag_over`, whose hitbox isn't created
/// without another interactive prop) with `HitboxBehavior::Normal` so it never
/// blocks pointer events from reaching the chat underneath.
pub(super) fn drop_target(t: &Tokens) -> Div {
    let (border, tint) = (t.blue, with_alpha(t.blue, 0x14));
    div().absolute().inset_0().p(px(6.)).child(
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(10.))
            .border_2()
            .text_size(px(13.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(t.blue)
            .invisible()
            .drag_over::<ExternalPaths>(move |style, paths, _, _| {
                if has_attachable_file(paths.paths()) { style.visible().bg(tint).border_color(border) } else { style }
            })
            .drag_over::<DraggedEntries>(move |style, drag, _, _| {
                if has_attachable_file(drag.paths()) { style.visible().bg(tint).border_color(border) } else { style }
            })
            .child("Drop to attach"),
    )
}

/// What changed inside a rebuilt [`CachedLog`] so [`TaskView::sync_view_rows_with`]
/// remeasures only the affected header, steps, groups, or footer instead of
/// invalidating every step of a long log.
#[derive(Default)]
struct LogRemeasure {
    header: bool,
    footer: bool,
    all_rows: bool,
    steps: HashSet<usize>,
    groups: HashSet<usize>,
}

/// Logical row indices in `new_rows` whose identity or non-log content differs
/// from `old_rows` at the same index. Two [`Row::Log`]s at the same index with
/// the same `(from, range.start)` are diffed per-step via [`diff_cached_log`]
/// instead of blindly invalidating every step row.
fn diff_logical_rows(old_rows: &[Row], new_rows: &[Row]) -> HashSet<usize> {
    let mut changed = HashSet::new();
    for (row_ix, new_row) in new_rows.iter().enumerate() {
        match old_rows.get(row_ix) {
            Some(old_row) if old_row == new_row => {}
            Some(Row::Log { from: f1, range: r1, .. }) => match new_row {
                Row::Log { from: f2, range: r2, .. } if f1 == f2 && r1.start == r2.start => {}
                _ => {
                    changed.insert(row_ix);
                }
            },
            _ => {
                changed.insert(row_ix);
            }
        }
    }
    changed
}

/// Whether non-log `row` renders content directly from item `item_ix` of the
/// shown transcript.
fn row_references_item(row: &Row, item_ix: usize) -> bool {
    match row {
        Row::User { item, .. }
        | Row::Said { item, .. }
        | Row::Reply { item }
        | Row::Notice(item)
        | Row::Retrying(item)
        | Row::Image(item)
        | Row::Result { item }
        | Row::Outcome { from: From::Shown, item }
        | Row::Card { from: From::Shown, item } => *item == item_ix,
        _ => false,
    }
}

/// Whether `cached` can be reused directly without rebuilding steps, edit line
/// hashes, or folded chips.
#[allow(clippy::too_many_arguments)] // Cache key fields mirror CachedLog's reuse invariants.
fn can_reuse_cached_log(
    cached: &CachedLog,
    range: &std::ops::Range<usize>,
    live: bool,
    all: bool,
    failed_only: bool,
    toggled: Option<bool>,
    is_last_of_turn: bool,
    was_stopped: bool,
) -> bool {
    !live
        && !cached.dirty
        && !cached.live
        && !cached.waiting
        && !cached.stopped
        && !cached.has_running
        && cached.range == *range
        && cached.all == all
        && cached.failed_only == (cached.open && failed_only && cached.failed_count > 0)
        && toggled.is_none_or(|want| want == cached.open)
        && cached.last_of_turn == is_last_of_turn
        && (!is_last_of_turn || !was_stopped)
}

/// Compute which parts of a rebuilt [`CachedLog`] need remeasurement relative
/// to its previous cached state (`prev`).
fn diff_cached_log(
    prev: Option<&CachedLog>,
    next: &CachedLog,
    from: From,
    changed_item: Option<usize>,
    open_steps: &HashSet<(From, usize)>,
) -> LogRemeasure {
    let mut out = LogRemeasure::default();
    let Some(prev) = prev else {
        out.all_rows = true;
        return out;
    };
    if !next.open {
        if prev.open
            || prev.live != next.live
            || prev.stopped != next.stopped
            || prev.run_stopped != next.run_stopped
            || prev.waiting != next.waiting
            || prev.failed_count != next.failed_count
            || prev.failed_only != next.failed_only
            || prev.title != next.title
            || prev.rest != next.rest
            || prev.chips != next.chips
        {
            out.all_rows = true;
        }
        return out;
    }
    if !prev.open {
        out.all_rows = true;
        return out;
    }
    if next.live
        || prev.live != next.live
        || prev.waiting != next.waiting
        || prev.stopped != next.stopped
        || prev.failed_count != next.failed_count
        || prev.failed_only != next.failed_only
        || prev.title != next.title
        || prev.rest != next.rest
    {
        out.header = true;
    }
    if next.live
        || prev.live != next.live
        || prev.stopped != next.stopped
        || prev.run_stopped != next.run_stopped
        || prev.all != next.all
        || prev.failed_count != next.failed_count
        || prev.failed_only != next.failed_only
        || (prev.steps.len() >= super::steps::LONG) != (next.steps.len() >= super::steps::LONG)
    {
        out.footer = true;
    }
    let single_thought_changed = prev.is_single_thought() != next.is_single_thought();
    let chevrons_changed = prev.has_chevrons() != next.has_chevrons();
    for (step_ix, step) in next.steps.iter().enumerate() {
        let running = step.end == super::steps::End::Running;
        let step_changed = prev.steps.get(step_ix) != Some(step);
        let item_updated = changed_item.is_some_and(|ix| from == From::Shown && step.item == ix);
        let dirty_body = prev.dirty && (step.shows_body || next.is_single_thought() || open_steps.contains(&(from, step.item)));
        if running || step_changed || item_updated || dirty_body || single_thought_changed || chevrons_changed {
            out.steps.insert(step_ix);
        }
    }
    if let Some(next_groups) = &next.groups {
        let prev_groups = prev.groups.as_deref();
        for (group_ix, group) in next_groups.iter().enumerate() {
            if prev_groups.and_then(|groups| groups.get(group_ix)) != Some(group) {
                out.groups.insert(group_ix);
            }
        }
    }
    out
}

#[derive(Debug, PartialEq, Eq)]
struct ViewRowSyncPlan {
    splice: Option<(std::ops::Range<usize>, usize)>,
    remeasure: Vec<std::ops::Range<usize>>,
}

/// Compute the minimal `ListState::splice` and out-of-splice `remeasure_items`
/// ranges to transition from `old` to `next`, remeasuring any surviving
/// [`ViewRow`] for which `needs_remeasure` returns `true`.
fn plan_view_row_sync(old: &[ViewRow], next: &[ViewRow], mut needs_remeasure: impl FnMut(&ViewRow) -> bool) -> ViewRowSyncPlan {
    let old_len = old.len();
    let new_len = next.len();
    let prefix = old.iter().zip(next).take_while(|(a, b)| a == b).count();
    let max_suffix = (old_len - prefix).min(new_len - prefix);
    let suffix =
        old[old_len - max_suffix..].iter().rev().zip(next[new_len - max_suffix..].iter().rev()).take_while(|(a, b)| a == b).count();
    let old_end = old_len - suffix;
    let new_end = new_len - suffix;
    let splice = (prefix < old_end || prefix < new_end).then_some((prefix..old_end, new_end - prefix));
    let mut remeasure: Vec<std::ops::Range<usize>> = Vec::new();
    for (ix, row) in next.iter().enumerate() {
        // Items inside `prefix..new_end` are already freshly unmeasured by `splice`.
        if ix >= prefix && ix < new_end {
            continue;
        }
        if needs_remeasure(row) {
            if let Some(last) = remeasure.last_mut()
                && last.end == ix
            {
                last.end = ix + 1;
            } else {
                remeasure.push(ix..ix + 1);
            }
        }
    }
    ViewRowSyncPlan { splice, remeasure }
}

/// Whether a pending rewind still points at an existing user message in
/// `items`, so sending a replacement message won't fail with a missing index.
fn pending_rewind_valid(items: &[Item], rewind: &PendingRewind) -> bool {
    items.get(rewind.item).is_some_and(|item| matches!(item, Item::User { .. }))
        && items.iter().filter(|item| matches!(item, Item::User { .. })).count() > rewind.user
}

/// Whether a collapsible `Row::Said` bubble keyed by `(source_item, ordinal)`
/// is collapsed given the global default and per-bubble overrides.
fn said_is_collapsed(default_collapse: bool, overrides: &HashMap<(usize, usize), bool>, key: (usize, usize)) -> bool {
    chat::user_message_is_collapsed(default_collapse, overrides.get(&key).copied())
}

/// Toggle the expand/collapse override for a `Row::Said` bubble keyed by
/// `(source_item, ordinal)`.
fn toggle_said_override(default_collapse: bool, overrides: &mut HashMap<(usize, usize), bool>, key: (usize, usize)) {
    let collapsed = said_is_collapsed(default_collapse, overrides, key);
    overrides.insert(key, collapsed);
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashMap,
        time::{Duration, SystemTime},
    };

    use core::prelude::v1::test;
    use dove_agents::{Attachment, Item};
    use gpui_kit::*;

    use super::{
        chat, context_after, draft_of, edited_since, join_and, pending_rewind_valid, pretty_model, replying, said_is_collapsed,
        stop_question, toggle_said_override, undo_files,
    };
    use crate::{agents::PendingRewind, changes::edits::FileChanges};

    #[test]
    fn stopping_a_team_at_work_or_by_escape_asks_first() {
        let title = |working, ask| stop_question(working, ask).map(|(title, _)| title);
        // Stop clicked on a task working alone stops at once.
        assert_eq!(title(0, false), None);
        // Esc never stops work without asking, a task working alone too.
        assert_eq!(title(0, true).as_deref(), Some("Stop this task?"));
        assert_eq!(title(1, false).as_deref(), Some("Stop this task and its agent?"));
        assert_eq!(title(2, true).as_deref(), Some("Stop this task and its 2 agents?"));
    }

    #[test]
    fn models_read_by_their_names() {
        assert_eq!(pretty_model("anthropic/claude-opus-5-5"), "Opus 5.5");
        assert_eq!(pretty_model("fake/scripted"), "Scripted");
    }

    #[test]
    fn a_rewind_says_what_goes() {
        assert_eq!(join_and(&["1 reply", "the plan", "the work of Worker"]), "1 reply, the plan and the work of Worker");
        assert_eq!(join_and(&["Worker"]), "Worker");
    }

    #[test]
    fn the_context_after_a_rewind_is_the_share_kept() {
        let text = |n: usize| Item::Assistant { id: format!("a{n}").into(), text: "x".repeat(n) };
        let items = [text(25), text(75)];
        assert!((context_after(&items, 1, 0.4) - 0.1).abs() < 1e-6);
        assert_eq!(context_after(&[], 0, 0.3), 0.3);
    }

    #[test]
    fn putting_files_back_asks_when_one_changed_since() {
        let mut plan = crate::changes::edits::UndoPlan::default();
        assert_eq!(edited_since(&plan), None, "nothing of yours would go");
        plan.edited_since = vec!["/repo/src/foo.rs".into(), "/repo/bar.rs".into()];
        assert_eq!(
            edited_since(&plan).as_deref(),
            Some("foo.rs and bar.rs changed since; putting the files back drops those changes too.")
        );
    }

    #[test]
    fn a_message_comes_back_with_its_attachments_and_the_passage_it_replied_to() {
        let screenshot = Attachment::from_path(std::path::Path::new("/tmp/shot.png"));
        let text = replying(Some("I split it into 4 steps\n\nand ran them"), "why 4?".into());
        assert_eq!(text, "> I split it into 4 steps\n>\n> and ran them\n\nwhy 4?");
        let message = Item::User { id: "u".into(), text: text.clone(), attachments: vec![screenshot.clone()] };
        let draft = draft_of(&message).unwrap();
        assert_eq!(draft.text, "why 4?");
        assert_eq!(draft.attachments, vec![screenshot]);
        assert_eq!(draft.reply, Some(("I split it into 4 steps".into(), "I split it into 4 steps\n\nand ran them".to_string())));
        // Sent again, it is the message it was.
        assert_eq!(replying(draft.reply.as_ref().map(|(_, passage)| passage.as_str()), draft.text), text);
        // Without a passage it is what you wrote.
        let plain = draft_of(&Item::User { id: "p".into(), text: "fix this layout".into(), attachments: Vec::new() }).unwrap();
        assert_eq!((plain.text.as_str(), plain.reply), ("fix this layout", None));
        assert_eq!(draft_of(&Item::Assistant { id: "a".into(), text: "done".into() }), None);
    }

    /// Rewind and Retry put back files nobody touched since the agent from
    /// inside the chat's own update, then update the chat (#314): that
    /// happens once the click is over, never inside it.
    #[test]
    fn putting_back_untouched_files_finishes_after_the_click() {
        let dir = std::env::temp_dir().join(format!("dove-undo-files-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let made = dir.join("CHANGELOG.md");
        std::fs::write(&made, "# Changes\n").unwrap();
        let files = vec![FileChanges {
            path: made.clone(),
            before: None,
            restorable: true,
            after: Some("# Changes\n".into()),
            added: 1,
            removed: 0,
            agents: Vec::new(),
        }];
        let cx = gpui_test::TestAppContext::single();
        let window = cx
            .update(|cx| cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| EmptyView)).expect("the test platform opens windows"));
        let chat = cx.update(|cx| cx.new(|_| (0, false)));
        cx.update(|cx| {
            window
                .update(cx, |_, window, cx| {
                    let view = chat.downgrade();
                    chat.update(cx, |_, cx| {
                        undo_files(&files, window, cx, move |_, all, _, cx| {
                            view.update(cx, |chat, _| *chat = (chat.0 + 1, all)).unwrap();
                        });
                    });
                })
                .unwrap();
        });
        cx.run_until_parked();
        assert_eq!(cx.update(|cx| *chat.read(cx)), (1, true), "the chat heard once that every file is back");
        assert!(!made.exists(), "the file the agent made is gone");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_pending_rewind_is_not_sent_to_the_backend() {
        let user = |id: &str| Item::User { id: id.into(), text: id.into(), attachments: Vec::new() };
        let reply = |id: &str| Item::Assistant { id: id.into(), text: id.into() };
        let rewind = PendingRewind { item: 2, user: 1, restored: Vec::new(), files_undone: false };
        assert!(pending_rewind_valid(&[user("u1"), reply("a1"), user("u2"), reply("a2")], &rewind));
        // After Retry rewinds turn 1, only one user turn remains.
        assert!(!pending_rewind_valid(&[user("u1"), reply("a1")], &rewind));
    }

    #[test]
    fn said_expanded_stays_attached_when_earlier_rows_shift_across_rebuilds() {
        let at = |secs: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000 + secs);
        let user = |id: &str, text: String| Item::User { id: id.into(), text, attachments: Vec::new() };
        let say = |id: &str, text: &str| Item::Assistant { id: id.into(), text: text.into() };
        let briefing =
            "<flock-briefing>\n- Message #1 from @Flock: first message\n- Message #2 from @Flock: second message\n</flock-briefing>";
        let followup = format!("{}third message", dove_agent::subagent::registry::USER_WROTE);
        let said_list = vec!["first message".to_string(), "second message".to_string()];

        // Initial build: item 1 is empty thinking, so no Row::Log appears before item 2.
        let before_items = [
            user("u0", "assignment".into()),
            Item::Thinking { id: "t1".into(), text: String::new() },
            user("u2", briefing.into()),
            say("a3", "Got it"),
            user("u4", followup.clone()),
        ];
        let times = [at(0), at(1), at(2), at(3), at(4)];
        let before_rows = chat::build(&chat::Inputs {
            items: &before_items,
            times: &times,
            working: false,
            task: false,
            agents: Vec::new(),
            context: 0.1,
            rewound_from: None,
            brief: Some("From the plan: x".into()),
            said: &said_list,
            now: at(20),
        });
        let find_said = |rows: &[chat::Row], needle: &str| {
            rows.iter()
                .enumerate()
                .find_map(|(ix, row)| match row {
                    chat::Row::Said { item, ordinal, text } if text.as_ref() == needle => Some((ix, (*item, *ordinal))),
                    _ => None,
                })
                .expect("expected Row::Said")
        };
        let (first_ix_before, first_key) = find_said(&before_rows, "first message");
        let (second_ix_before, second_key) = find_said(&before_rows, "second message");
        let (third_ix_before, third_key) = find_said(&before_rows, "third message");
        assert_eq!(first_key, (2, 0));
        assert_eq!(second_key, (2, 1));
        assert_eq!(third_key, (4, 0));

        // Expand only the second message ("second message").
        let mut overrides = HashMap::new();
        toggle_said_override(true, &mut overrides, second_key);
        assert!(said_is_collapsed(true, &overrides, first_key));
        assert!(!said_is_collapsed(true, &overrides, second_key));
        assert!(said_is_collapsed(true, &overrides, third_key));

        // Rebuild after thinking text arrives and a time gap adds a Row::Day before item 4:
        // earlier Row::Log and Row::Day shift every Row::Said's ListState row index.
        let after_items = [
            user("u0", "assignment".into()),
            Item::Thinking { id: "t1".into(), text: "checking files".into() },
            user("u2", briefing.into()),
            say("a3", "Got it"),
            user("u4", followup),
        ];
        let after_times = [at(0), at(1), at(2), at(3), at(4000)];
        let after_rows = chat::build(&chat::Inputs {
            items: &after_items,
            times: &after_times,
            working: false,
            task: false,
            agents: Vec::new(),
            context: 0.1,
            rewound_from: None,
            brief: Some("From the plan: x".into()),
            said: &said_list,
            now: at(4020),
        });
        let (first_ix_after, first_key_after) = find_said(&after_rows, "first message");
        let (second_ix_after, second_key_after) = find_said(&after_rows, "second message");
        let (third_ix_after, third_key_after) = find_said(&after_rows, "third message");

        // Row indices shifted (in fact, "first message" moved into "second message"'s old row!).
        assert_eq!(first_ix_after, second_ix_before);
        assert!(first_ix_after > first_ix_before);
        assert!(second_ix_after > second_ix_before);
        assert!(third_ix_after > third_ix_before + 1);

        // Stable keys are unchanged, so expand/collapse state stays attached to "second message".
        assert_eq!(first_key_after, first_key);
        assert_eq!(second_key_after, second_key);
        assert_eq!(third_key_after, third_key);
        assert!(said_is_collapsed(true, &overrides, first_key_after));
        assert!(!said_is_collapsed(true, &overrides, second_key_after));
        assert!(said_is_collapsed(true, &overrides, third_key_after));
    }

    fn test_step(item: usize, end: super::super::steps::End, shows_body: bool) -> super::super::steps::Step {
        super::super::steps::Step {
            item,
            kind: "read",
            icon: gpui_kit::assets::IconName::FileText,
            verb: "Read".into(),
            object: super::super::steps::Object::Nothing,
            detail: None,
            range: None,
            counts: None,
            badge: None,
            end,
            opens: true,
            shows_body,
            opened: None,
            time: None,
            guard_id: None,
        }
    }

    fn test_cached_log(steps: Vec<super::super::steps::Step>, live: bool, open: bool) -> super::CachedLog {
        let has_running = steps.iter().any(|step| step.end == super::super::steps::End::Running);
        let failed_count = steps.iter().filter(|step| matches!(step.end, super::super::steps::End::Failed(_))).count();
        super::CachedLog {
            range: 0..steps.len(),
            live,
            open,
            all: true,
            failed_only: false,
            failed_count,
            stopped: false,
            run_stopped: false,
            waiting: false,
            last_of_turn: false,
            has_running,
            dirty: false,
            steps,
            title: "Working 1s".into(),
            rest: String::new(),
            groups: None,
            chips: Vec::new(),
        }
    }

    #[test]
    fn expanding_inherited_rows_remeasures_shifted_chat_indices() {
        use super::{Row, ViewRow, diff_logical_rows, plan_view_row_sync};

        let collapsed = vec![Row::ForkDivider { messages: 2, expanded: false }, Row::User { item: 2, user: 1 }, Row::Reply { item: 3 }];
        let expanded = vec![
            Row::User { item: 0, user: 0 },
            Row::Reply { item: 1 },
            Row::ForkDivider { messages: 2, expanded: true },
            Row::User { item: 2, user: 1 },
            Row::Reply { item: 3 },
        ];
        let changed = diff_logical_rows(&collapsed, &expanded);
        assert_eq!(changed, std::collections::HashSet::from([0, 1, 2, 3, 4]));

        let old_vr = vec![ViewRow::Chat(0), ViewRow::Chat(1), ViewRow::Chat(2)];
        let new_vr = vec![ViewRow::Chat(0), ViewRow::Chat(1), ViewRow::Chat(2), ViewRow::Chat(3), ViewRow::Chat(4)];
        let plan = plan_view_row_sync(&old_vr, &new_vr, |vr| changed.contains(&vr.chat_row()));
        // New rows 3..5 are spliced in; existing indices 0..3 changed logical rows and must be remeasured.
        assert_eq!(plan.splice, Some((3..3, 2)));
        assert_eq!(plan.remeasure, vec![0..3]);
    }

    #[test]
    fn live_log_step_update_remeasures_running_and_changed_steps_only() {
        use super::super::steps::End;
        use super::{From, ViewRow, diff_cached_log, plan_view_row_sync};

        let prev = test_cached_log(
            vec![test_step(0, End::Took(None), false), test_step(1, End::Running, false), test_step(2, End::Running, false)],
            true,
            true,
        );
        // Step 1 transitions Running -> Failed with shows_body = true; step 2 keeps Running; step 0 is untouched.
        let next = test_cached_log(
            vec![
                test_step(0, End::Took(None), false),
                test_step(1, End::Failed(Some("exit 1".into())), true),
                test_step(2, End::Running, true),
            ],
            true,
            true,
        );
        let diff = diff_cached_log(Some(&prev), &next, From::Shown, None, &std::collections::HashSet::new());
        assert!(diff.header);
        assert!(diff.footer);
        assert!(!diff.steps.contains(&0), "finished untouched step should not remeasure");
        assert!(diff.steps.contains(&1), "step that changed end/shows_body must remeasure");
        assert!(diff.steps.contains(&2), "running step must remeasure as its body streams");

        let rows = vec![
            ViewRow::Chat(0),
            ViewRow::LogHeader { row_ix: 1, from: From::Shown, start: 0 },
            ViewRow::LogStep {
                row_ix: 1,
                from: From::Shown,
                start: 0,
                step_ix: 0,
                indented: false,
                first_in_rail: true,
                last_in_rail: false,
            },
            ViewRow::LogStep {
                row_ix: 1,
                from: From::Shown,
                start: 0,
                step_ix: 1,
                indented: false,
                first_in_rail: false,
                last_in_rail: false,
            },
            ViewRow::LogStep {
                row_ix: 1,
                from: From::Shown,
                start: 0,
                step_ix: 2,
                indented: false,
                first_in_rail: false,
                last_in_rail: true,
            },
            ViewRow::LogFooter { row_ix: 1, from: From::Shown, start: 0 },
        ];
        let plan = plan_view_row_sync(&rows, &rows, |vr| match vr {
            ViewRow::LogHeader { .. } => diff.header,
            ViewRow::LogFooter { .. } => diff.footer,
            ViewRow::LogStep { step_ix, .. } => diff.steps.contains(step_ix),
            _ => false,
        });
        assert_eq!(plan.splice, None);
        // Header (1), step 1 (3), step 2 (4), footer (5) — skipping Chat(0) and finished step 0 (2).
        assert_eq!(plan.remeasure, vec![1..2, 3..6]);
    }

    #[test]
    fn cached_log_reuse_rejects_dirty_waiting_stopped_and_turn_tail_changes() {
        use super::super::steps::End;
        use super::can_reuse_cached_log;

        let base = test_cached_log(vec![test_step(0, End::Took(None), false)], false, false);
        assert!(can_reuse_cached_log(&base, &(0..1), false, true, false, None, false, false));

        // Dirty from session event -> must rebuild.
        let mut dirty = test_cached_log(vec![test_step(0, End::Took(None), false)], false, false);
        dirty.dirty = true;
        assert!(!can_reuse_cached_log(&dirty, &(0..1), false, true, false, None, false, false));

        // Waiting on approval/guard -> must rebuild.
        let mut waiting = test_cached_log(vec![test_step(0, End::NeedsYou, false)], false, true);
        waiting.waiting = true;
        assert!(!can_reuse_cached_log(&waiting, &(0..1), false, true, false, None, false, false));

        // Stopped log (continuing after stop) -> must rebuild.
        let mut stopped = test_cached_log(vec![test_step(0, End::Stopped, false)], false, true);
        stopped.stopped = true;
        assert!(!can_reuse_cached_log(&stopped, &(0..1), false, true, false, None, false, false));

        // Non-live log with a running step (e.g. waits_on_agents) -> must rebuild.
        let running = test_cached_log(vec![test_step(0, End::Running, false)], false, true);
        assert!(!can_reuse_cached_log(&running, &(0..1), false, true, false, None, false, false));

        // Turn-tail status changed or session became stopped at turn tail -> must rebuild.
        let mut tail = test_cached_log(vec![test_step(0, End::Took(None), false)], false, false);
        tail.last_of_turn = true;
        assert!(can_reuse_cached_log(&tail, &(0..1), false, true, false, None, true, false));
        assert!(!can_reuse_cached_log(&tail, &(0..1), false, true, false, None, false, false));
        assert!(!can_reuse_cached_log(&tail, &(0..1), false, true, false, None, true, true));

        // Failure filter toggle changed on an open log with failures -> must rebuild;
        // folded logs never activate the failure filter.
        let failed = test_cached_log(vec![test_step(0, End::Failed(None), false)], false, true);
        assert!(can_reuse_cached_log(&failed, &(0..1), false, true, false, None, false, false));
        assert!(!can_reuse_cached_log(&failed, &(0..1), false, true, true, None, false, false));
        let folded_failed = test_cached_log(vec![test_step(0, End::Failed(None), false)], false, false);
        assert!(can_reuse_cached_log(&folded_failed, &(0..1), false, true, true, None, false, false));
    }

    #[test]
    fn evict_lru_keys_caps_reply_cache_and_keeps_active_and_recent_items() {
        let mut map: HashMap<usize, &'static str> = HashMap::from([(1, "a"), (2, "b"), (3, "c"), (4, "d")]);
        let mut ticks: HashMap<usize, u64> = HashMap::from([(1, 10), (2, 5), (3, 20), (4, 1)]);
        // Item 4 is the active item being rendered (`keep = 4`) even though its tick is lowest;
        // capping to 2 entries must evict 2 (tick 5) and 1 (tick 10), keeping 3 and 4.
        super::evict_lru_keys(&mut map, &mut ticks, 4, 2);
        assert_eq!(map.len(), 2);
        assert!(map.contains_key(&3));
        assert!(map.contains_key(&4));
        assert!(!map.contains_key(&1));
        assert!(!map.contains_key(&2));
        assert_eq!(ticks.len(), 2);
    }

    #[test]
    fn list_scrolled_up_handles_virtualized_long_short_and_tall_last_rows() {
        struct HeightList {
            state: ListState,
            heights: Vec<Pixels>,
        }

        impl Render for HeightList {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let heights = self.heights.clone();
                list(self.state.clone(), move |ix, _, _| div().w_full().h(heights[ix]).into_any_element()).size_full()
            }
        }

        let cx = gpui_test::TestAppContext::single();
        cx.update(|cx| cx.set_global(ScrollMotion { smooth: false }));
        let viewport = size(px(320.), px(300.));
        let open_list = |state: ListState, heights: Vec<Pixels>| {
            let bounds = Bounds { origin: Point::default(), size: viewport };
            let handle = cx.update(|cx| {
                cx.open_window(
                    WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), ..WindowOptions::default() },
                    |_, cx| cx.new(|_| HeightList { state, heights }),
                )
                .expect("the test platform opens windows")
            });
            let mut vcx = gpui_test::VisualTestContext::from_window(handle.into(), &cx);
            vcx.update(|window, cx| {
                let _ = window.draw(cx);
            });
            vcx
        };

        // 1. Long virtualized list: 40 rows x 60px = 2400px in a 300px viewport.
        let list_state = ListState::new(40, ListAlignment::Bottom, px(400.));
        let mut vcx = open_list(list_state.clone(), vec![px(60.); 40]);

        // Off-screen early rows are unmeasured, so GPUI's `is_scrolled_to_end` returns None.
        assert_eq!(list_state.is_scrolled_to_end(), None, "long virtualized list has unmeasured off-screen rows");
        assert!(!super::list_scrolled_up(&list_state, 40), "at the bottom initially");

        // Scroll up via wheel event: `is_scrolled_to_end` is still None, yet `list_scrolled_up` detects it.
        vcx.simulate_event(ScrollEvent {
            position: point(px(160.), px(150.)),
            delta: ScrollDelta::Lines(point(0., 5.)),
            ..Default::default()
        });
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        assert_eq!(list_state.is_scrolled_to_end(), None, "early rows remain unmeasured");
        assert!(super::list_scrolled_up(&list_state, 40), "must report scrolled up even with unmeasured off-screen rows");

        // Mid-stream remeasure of the last row leaves it temporarily unmeasured before paint; still scrolled up.
        list_state.remeasure_items(39..40);
        assert!(super::list_scrolled_up(&list_state, 40), "must not flicker off while the last row remeasures");

        // Scroll way up to item 0 and resize width (unmeasures all rows, including the last row).
        list_state.scroll_to(ListOffset { item_ix: 0, offset_in_item: px(0.) });
        vcx.update(|window, cx| {
            window.resize(size(px(360.), px(300.)));
            let _ = window.draw(cx);
        });
        assert!(list_state.bounds_for_item(39).is_none(), "last row is unmeasured after resize at top");
        assert!(super::list_scrolled_up(&list_state, 40), "must stay scrolled up when last row is unmeasured past overdraw");

        // Jumping to the end immediately clears `list_scrolled_up` and re-anchors to the bottom.
        list_state.scroll_to_end();
        assert!(!super::list_scrolled_up(&list_state, 40), "cleared immediately before next paint");
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        assert!(!super::list_scrolled_up(&list_state, 40), "stays at the bottom after paint");
        assert_eq!(list_state.logical_scroll_top(), ListOffset { item_ix: 40, offset_in_item: px(0.) });
        assert_eq!(list_state.scroll_px_offset_for_scrollbar().y, -list_state.max_offset_for_scrollbar().y);

        // Scrolling up and then manually scrolling all the way back down also clears `list_scrolled_up`.
        vcx.simulate_event(ScrollEvent {
            position: point(px(160.), px(150.)),
            delta: ScrollDelta::Lines(point(0., 5.)),
            ..Default::default()
        });
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        assert!(super::list_scrolled_up(&list_state, 40));
        vcx.simulate_event(ScrollEvent {
            position: point(px(160.), px(150.)),
            delta: ScrollDelta::Lines(point(0., -10.)),
            ..Default::default()
        });
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        assert!(!super::list_scrolled_up(&list_state, 40), "manually scrolling back to bottom clears scrolled_up");

        // 2. Single tall final message: scrolling up inside the last item (top.item_ix == count - 1).
        let tall_state = ListState::new(2, ListAlignment::Bottom, px(400.));
        let mut tall_vcx = open_list(tall_state.clone(), vec![px(50.), px(900.)]);
        assert!(!super::list_scrolled_up(&tall_state, 2));
        tall_vcx.simulate_event(ScrollEvent {
            position: point(px(160.), px(150.)),
            delta: ScrollDelta::Lines(point(0., 8.)),
            ..Default::default()
        });
        tall_vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        assert_eq!(tall_state.logical_scroll_top().item_ix, 1, "still inside the last item");
        assert!(super::list_scrolled_up(&tall_state, 2), "scrolled up inside a tall last item must show Latest");
        tall_state.scroll_to_end();
        assert!(!super::list_scrolled_up(&tall_state, 2));

        // 3. Short chat that fits completely inside the viewport never reports scrolled up.
        let short_state = ListState::new(3, ListAlignment::Bottom, px(400.));
        let mut short_vcx = open_list(short_state.clone(), vec![px(40.); 3]);
        short_vcx.simulate_event(ScrollEvent {
            position: point(px(160.), px(150.)),
            delta: ScrollDelta::Lines(point(0., 5.)),
            ..Default::default()
        });
        short_vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        assert!(!super::list_scrolled_up(&short_state, 3), "short chat that fits in viewport is never scrolled up");
    }

    #[test]
    fn task_view_latest_button_shows_on_scroll_up_and_jumps_to_last_message() {
        const CHILD: &str = "DOVE_TASK_VIEW_LATEST_TEST_CHILD";
        let Some(_home) = std::env::var_os(CHILD) else {
            let home = std::env::temp_dir().join(format!("dove-task-view-latest-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&home);
            std::fs::create_dir_all(&home).unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "panes::agents_panel::task_view::tests::task_view_latest_button_shows_on_scroll_up_and_jumps_to_last_message",
                    "--nocapture",
                ])
                .env(CHILD, &home)
                .env(dove_home::OVERRIDE, &home)
                .env("DOVE_AUTOMATION", "1")
                .status()
                .unwrap();
            let _ = std::fs::remove_dir_all(&home);
            assert!(status.success(), "the child test failed");
            return;
        };

        // Contrast check: the Latest pill uses `t.text` on `t.raised_bg` in both light and dark themes.
        for t in [crate::theme::Tokens::light(), crate::theme::Tokens::dark()] {
            let ratio = crate::types_compat::hsla_from_gpui(t.text)
                .to_rgba()
                .contrast_ratio(crate::types_compat::hsla_from_gpui(t.raised_bg).to_rgba());
            assert!(ratio >= 4.5, "Latest pill contrast too low: {ratio}");
        }

        let cx = gpui_test::TestAppContext::single();
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
            cx.set_global(ScrollMotion { smooth: false });
            crate::theme::init(crate::theme::ThemeKey::light(), cx);
            crate::agents::tests::install_store(cx);
        });

        let session = cx.update(|cx| cx.new(|_| crate::agents::tests::session()));
        let mut events = Vec::new();
        for turn in 0..25 {
            events.push(dove_agents::Event::ItemAdded(Item::User {
                id: format!("u{turn}").into(),
                text: format!("Question #{turn}: explain how the chat scroll anchor works when messages overflow."),
                attachments: Vec::new(),
            }));
            events.push(dove_agents::Event::ItemAdded(Item::Assistant {
                id: format!("a{turn}").into(),
                text: format!(
                    "Reply #{turn}: here is a multi-line response explaining virtualization, overdraw, and bottom alignment in detail.\n\nLine two of reply #{turn} so each turn takes plenty of vertical space."
                ),
            }));
        }
        cx.update(|cx| crate::agents::tests::feed(&session, events, cx));

        let bounds = Bounds { origin: Point::default(), size: size(px(520.), px(640.)) };
        let (handle, view) = cx.update(|cx| {
            let mut task_view = None;
            let handle = cx
                .open_window(
                    WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), ..WindowOptions::default() },
                    |window, cx| {
                        let view = cx.new(|cx| super::TaskView::new(session.clone(), super::Host::CodePanel, window, cx));
                        task_view = Some(view.clone());
                        cx.new(|cx| gpui_kit::base::Root::new(view, window, cx))
                    },
                )
                .expect("the test platform opens windows");
            (handle, task_view.expect("TaskView built"))
        });

        let mut vcx = gpui_test::VisualTestContext::from_window(handle.into(), &cx);
        let draw = |vcx: &mut gpui_test::VisualTestContext| {
            vcx.update(|window, cx| {
                let _ = window.draw(cx);
            });
            vcx.update(|window, cx| {
                let _ = window.draw(cx);
            });
        };
        draw(&mut vcx);

        // Initially at the bottom: Latest button is hidden, and early off-screen rows are unmeasured.
        let (initially_up, initial_btn, viewport, row_count) = vcx.update(|_, cx| {
            let v = view.read(cx);
            assert_eq!(v.list.is_scrolled_to_end(), None, "long chat has unmeasured off-screen rows");
            (v.scrolled_up(), v.latest_button_bounds.get(), v.list.viewport_bounds(), v.view_rows.len())
        });
        assert!(!initially_up, "starts at the bottom");
        assert!(initial_btn.is_none(), "Latest button hidden at bottom");
        assert!(row_count >= 50);

        // Scroll far up inside the chat viewport with real wheel events (past trailing overdraw).
        let center = viewport.center();
        for _ in 0..12 {
            vcx.simulate_event(ScrollEvent { position: center, delta: ScrollDelta::Lines(point(0., 8.)), ..Default::default() });
            draw(&mut vcx);
        }

        let (up_after_scroll, btn_bounds) = vcx.update(|_, cx| {
            let v = view.read(cx);
            (v.scrolled_up(), v.latest_button_bounds.get())
        });
        assert!(up_after_scroll, "chat must detect being scrolled up in a long virtualized transcript");
        let btn_bounds = btn_bounds.expect("Latest button must be rendered and report its bounds");
        assert!(btn_bounds.size.width > px(40.) && btn_bounds.size.height > px(16.));
        assert!(viewport.contains(&btn_bounds.center()), "Latest button sits inside the chat viewport");

        // Appending a new reply while scrolled far up keeps the button visible and leaves the new reply off-screen.
        let final_item_ix = 50usize;
        vcx.update(|_, cx| {
            crate::agents::tests::feed(
                &session,
                vec![dove_agents::Event::ItemAdded(Item::Assistant {
                    id: "a-final".into(),
                    text: "Final message at the very bottom of the chat.".into(),
                })],
                cx,
            );
        });
        draw(&mut vcx);
        let btn_bounds = vcx.update(|_, cx| {
            let v = view.read(cx);
            assert!(v.scrolled_up(), "stays scrolled up when a new message arrives");
            assert!(!v.replies.contains_key(&final_item_ix), "new final reply is still off-screen before clicking Latest");
            v.latest_button_bounds.get().expect("Latest button stays visible")
        });

        // Click the Latest button with real mouse events: jumps all the way to the last message and hides the button.
        let click_at = btn_bounds.center();
        vcx.simulate_mouse_move(click_at, None, Modifiers::none());
        vcx.simulate_mouse_down(click_at, MouseButton::Left, Modifiers::none());
        vcx.simulate_mouse_up(click_at, MouseButton::Left, Modifiers::none());
        draw(&mut vcx);

        let (up_after_click, btn_after_click, scroll_top, row_count_after, final_rendered, scroll_y, max_y) = vcx.update(|_, cx| {
            let v = view.read(cx);
            (
                v.scrolled_up(),
                v.latest_button_bounds.get(),
                v.list.logical_scroll_top(),
                v.view_rows.len(),
                v.replies.contains_key(&final_item_ix),
                v.list.scroll_px_offset_for_scrollbar().y,
                v.list.max_offset_for_scrollbar().y,
            )
        });
        assert!(!up_after_click, "clicking Latest returns to the bottom");
        assert!(btn_after_click.is_none(), "Latest button hides once back at the bottom");
        assert_eq!(scroll_top, ListOffset { item_ix: row_count_after, offset_in_item: px(0.) }, "re-anchored to the end");
        assert_eq!(scroll_y, -max_y, "scrollbar sits at the bottom");
        assert!(final_rendered, "the newly arrived final reply is now rendered in view");
    }

    #[test]
    fn a_running_turn_after_approval_stays_live_instead_of_showing_stopped_by_you() {
        const CHILD: &str = "DOVE_TASK_VIEW_APPROVAL_TURN_TEST_CHILD";
        let Some(_home) = std::env::var_os(CHILD) else {
            let home = std::env::temp_dir().join(format!("dove-task-view-approval-turn-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&home);
            std::fs::create_dir_all(&home).unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "panes::agents_panel::task_view::tests::a_running_turn_after_approval_stays_live_instead_of_showing_stopped_by_you",
                    "--nocapture",
                ])
                .env(CHILD, &home)
                .env(dove_home::OVERRIDE, &home)
                .env("DOVE_AUTOMATION", "1")
                .status()
                .unwrap();
            let _ = std::fs::remove_dir_all(&home);
            assert!(status.success(), "the child test failed");
            return;
        };

        let cx = gpui_test::TestAppContext::single();
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
            cx.set_global(ScrollMotion { smooth: false });
            crate::theme::init(crate::theme::ThemeKey::light(), cx);
            crate::agents::tests::install_store(cx);
        });

        let session = cx.update(|cx| cx.new(|_| crate::agents::tests::session()));
        let bounds = Bounds { origin: Point::default(), size: size(px(520.), px(640.)) };
        let (handle, view) = cx.update(|cx| {
            let mut task_view = None;
            let handle = cx
                .open_window(
                    WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), ..WindowOptions::default() },
                    |window, cx| {
                        let view = cx.new(|cx| super::TaskView::new(session.clone(), super::Host::CodePanel, window, cx));
                        task_view = Some(view.clone());
                        cx.new(|cx| gpui_kit::base::Root::new(view, window, cx))
                    },
                )
                .expect("the test platform opens windows");
            (handle, task_view.expect("TaskView built"))
        });

        let mut vcx = gpui_test::VisualTestContext::from_window(handle.into(), &cx);
        let draw = |vcx: &mut gpui_test::VisualTestContext| {
            vcx.update(|window, cx| {
                let _ = window.draw(cx);
            });
        };

        // Turn 1 finishes, then a flow approval asks and the user approves.
        let approval = dove_agents::Approval {
            id: "flow-ask-plan".into(),
            request: None,
            expires_at: None,
            title: "Approve plan?".into(),
            detail: None,
            tool: None,
            options: vec![dove_agents::ApprovalOption {
                id: "approve".into(),
                label: "Approve".into(),
                kind: dove_agents::ApprovalKind::AllowOnce,
            }],
        };
        let edit_call = dove_agents::ToolCall {
            id: "tool-edit".into(),
            kind: dove_agents::ToolKind::Edit,
            title: "Edit core.cpp".into(),
            status: dove_agents::ToolStatus::Done,
            output: "Edited core.cpp".into(),
            locations: vec![std::path::PathBuf::from("core.cpp")],
            diff: Some(dove_agents::Diff {
                path: std::path::PathBuf::from("core.cpp"),
                old_text: Some("a\nb\n".into()),
                new_text: "a\n".into(),
            }),
            duration: Some(Duration::from_millis(100)),
            card: None,
            input: None,
            exit: None,
        };
        let build_call = dove_agents::ToolCall {
            id: "tool-build".into(),
            kind: dove_agents::ToolKind::Execute,
            title: "$ cmake --build build --config Release".into(),
            status: dove_agents::ToolStatus::Running,
            output: String::new(),
            locations: Vec::new(),
            diff: None,
            duration: None,
            card: None,
            input: None,
            exit: None,
        };

        vcx.update(|_, cx| {
            crate::agents::tests::feed(
                &session,
                vec![
                    dove_agents::Event::Status(dove_agents::Status::Working),
                    dove_agents::Event::ItemAdded(Item::User {
                        id: "u1".into(),
                        text: "Fix recurring white screen".into(),
                        attachments: Vec::new(),
                    }),
                    dove_agents::Event::ItemAdded(Item::Assistant { id: "a1".into(), text: "Plan ready.".into() }),
                    dove_agents::Event::Status(dove_agents::Status::Done),
                    dove_agents::Event::ApprovalRequested(approval),
                    dove_agents::Event::ApprovalResolved { id: "flow-ask-plan".into() },
                ],
                cx,
            );
        });
        draw(&mut vcx);

        // Turn 2 starts after approval: edits core.cpp and runs a build command.
        vcx.update(|_, cx| {
            crate::agents::tests::feed(
                &session,
                vec![
                    dove_agents::Event::Status(dove_agents::Status::Working),
                    dove_agents::Event::ItemAdded(Item::Tool(edit_call)),
                    dove_agents::Event::ItemAdded(Item::Tool(build_call)),
                ],
                cx,
            );
        });
        draw(&mut vcx);

        vcx.update(|_, cx| {
            use crate::panes::agents_panel::{chat::From as LogFrom, steps::End};

            assert!(super::turn_runs(session.read(cx)), "turn_runs must be true while Turn 2 runs after approval");
            let (range, run_stopped) = {
                let v = view.read(cx);
                let live_log = v.rows.iter().rev().find_map(|row| match row {
                    super::Row::Log { from: LogFrom::Shown, range, live } => Some((range.clone(), *live)),
                    _ => None,
                });
                let (range, live) = live_log.expect("active work log row exists");
                assert!(live, "active work log must be live");
                let cached = v.log_cache.get(&(LogFrom::Shown, range.start)).expect("active work log is cached");
                assert!(cached.live, "cached log must be live");
                assert!(!cached.stopped && !cached.run_stopped, "running turn must not be marked stopped");
                let last_step = cached.steps.last().expect("running build step exists");
                assert_eq!(last_step.end, End::Running, "running build command must read Running, not Stopped");
                (range, cached.run_stopped)
            };

            let t = crate::theme::tokens(cx);
            let card = view.update(cx, |v, cx| v.stopped_card(LogFrom::Shown, range.clone(), run_stopped, &t, cx));
            assert!(card.is_none(), "Stopped by you card must not render while the turn is running");
        });
    }

    #[test]
    fn task_view_surfaces_held_merges_banner_and_clears_after_settle() {
        const CHILD: &str = "DOVE_TASK_VIEW_HELD_MERGES_TEST_CHILD";
        let Some(_home) = std::env::var_os(CHILD) else {
            let home = std::env::temp_dir().join(format!("dove-task-view-held-merges-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&home);
            std::fs::create_dir_all(&home).unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "panes::agents_panel::task_view::tests::task_view_surfaces_held_merges_banner_and_clears_after_settle",
                    "--nocapture",
                ])
                .env(CHILD, &home)
                .env(dove_home::OVERRIDE, &home)
                .env("DOVE_AUTOMATION", "1")
                .status()
                .unwrap();
            let _ = std::fs::remove_dir_all(&home);
            assert!(status.success(), "the child test failed");
            return;
        };

        let cx = gpui_test::TestAppContext::single();
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
            cx.set_global(ScrollMotion { smooth: false });
            crate::theme::init(crate::theme::ThemeKey::dark(), cx);
            crate::agents::tests::install_store(cx);
        });

        let session = cx.update(|cx| cx.new(|_| crate::agents::tests::session()));
        let subagent = |name: &str| dove_agents::Subagent {
            id: name.into(),
            name: name.into(),
            task: format!("Work on {name}"),
            status: dove_agents::Status::Done,
            usage: Default::default(),
            role: None,
            model: None,
            activity: None,
            parent: None,
            agent: Some("worker".into()),
            node: None,
            isolated: true,
            ran_ms: None,
        };
        cx.update(|cx| {
            crate::agents::tests::feed(
                &session,
                vec![
                    dove_agents::Event::ItemAdded(Item::User {
                        id: "u1".into(),
                        text: "Run isolated workers".into(),
                        attachments: Vec::new(),
                    }),
                    dove_agents::Event::Subagents(vec![subagent("WorkerReview"), subagent("WorkerConflict")]),
                ],
                cx,
            );
        });

        let bounds = Bounds { origin: Point::default(), size: size(px(520.), px(640.)) };
        let (handle, view) = cx.update(|cx| {
            let mut task_view = None;
            let handle = cx
                .open_window(
                    WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), ..WindowOptions::default() },
                    |window, cx| {
                        let view = cx.new(|cx| super::TaskView::new(session.clone(), super::Host::CodePanel, window, cx));
                        task_view = Some(view.clone());
                        cx.new(|cx| gpui_kit::base::Root::new(view, window, cx))
                    },
                )
                .expect("the test platform opens windows");
            (handle, task_view.expect("TaskView built"))
        });

        let mut vcx = gpui_test::VisualTestContext::from_window(handle.into(), &cx);
        let draw = |vcx: &mut gpui_test::VisualTestContext| {
            vcx.update(|window, cx| {
                let _ = window.draw(cx);
            });
        };
        draw(&mut vcx);

        // No held merges yet: banner is completely absent.
        assert!(vcx.debug_bounds("held-merge-review-WorkerReview").is_none());

        // Populate one clean review held merge and one merge conflict.
        let held = |worker: &str, clean: bool, file: &str| dove_agent::isolation::HeldMerge {
            worker: worker.into(),
            root: std::path::PathBuf::from("repo"),
            patch: std::path::PathBuf::from(format!("worktrees/s/{worker}.patch")),
            copy: std::path::PathBuf::from(format!("worktrees/s/{worker}")),
            files: vec![file.into()],
            added: 5,
            removed: 1,
            clean,
        };
        vcx.update(|_, cx| {
            session.update(cx, |s, cx| {
                s.set_held_merges_for_test(vec![held("WorkerReview", true, "a.rs"), held("WorkerConflict", false, "b.rs")], cx);
            });
        });
        draw(&mut vcx);

        // All Review / Merge / Discard buttons render inside TaskView.
        for selector in [
            "held-merge-review-WorkerReview",
            "held-merge-apply-WorkerReview",
            "held-merge-discard-WorkerReview",
            "held-merge-review-WorkerConflict",
            "held-merge-apply-WorkerConflict",
            "held-merge-discard-WorkerConflict",
        ] {
            let btn = vcx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} must render in TaskView"));
            assert!(btn.right() <= bounds.size.width, "{selector} overflows TaskView: {btn:?}");
        }

        // Inspecting WorkerReview's own chat shows only WorkerReview's held merge controls.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.open_agent(Some("WorkerReview".into()), window, cx));
        });
        draw(&mut vcx);
        assert!(vcx.debug_bounds("held-merge-apply-WorkerReview").is_some());
        assert!(vcx.debug_bounds("held-merge-apply-WorkerConflict").is_none());

        // Back to main task chat: settling both held merges removes the banner completely.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.open_agent(None, window, cx));
            session.update(cx, |s, cx| {
                s.worker_merged("WorkerReview", cx);
                s.worker_discarded("WorkerConflict", cx);
            });
        });
        draw(&mut vcx);
        assert!(vcx.debug_bounds("held-merge-review-WorkerReview").is_none());
        assert!(vcx.debug_bounds("held-merge-review-WorkerConflict").is_none());
    }
}
