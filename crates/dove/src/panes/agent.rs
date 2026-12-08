//! The agent block: one [`AgentSession`]'s chat, laid out as the Flock chat
//! v2 frames draw it (`design/dove-agent-chat-flock-v2-*.png`).
//!
//! The transcript is grouped into turns ([`turns`]): finished turns fold to
//! one line, the latest shows its prompt card, its work logs (grouped steps
//! with mini-diffs, collapsed to one summary line once the turn ends), its
//! prose (markdown, with mermaid fences drawn as diagram cards), images, and
//! at its end the Flock card (one row per working agent; one line once
//! they are done) and the Changes card (Review all, Undo, Keep).
//! Compactions show as dividers; the turns they summarized fade and fold. A
//! pinned bar shows agents still working in the background once the lead is
//! idle.
//!
//! The list is a virtualised [`MessageScroller`] over [`Block`]s derived from
//! the session's items; the blocks are rebuilt when the structure changes
//! and spliced into the list from the first that differs, while streamed
//! text only grows its row's markdown state.
//!
//! The composer ([`composer::Composer`]) takes prompts (queued while the
//! session is busy), steers, the approval dock and the model pill.
//!
//! A block remembers its chat in the saved layout (Flock's session id in
//! `dove.db`): restored, it reopens it, transcript and Flock card replayed,
//! ready to go on. A chat dove closed on while it worked comes back
//! interrupted: a line over the composer says so and offers Resume, one
//! action for the session and its agents (taken by itself when the user
//! set interrupted agents to resume). The ⋯
//! menu's "Chat history", the palette's and `/resume` show the project's
//! earlier chats ([`history`]); "New chat" leaves this one in the history.
//! A restored or emptied block starts Flock as soon as it has loaded, as a
//! new block does; one that can't start yet starts on the first prompt
//! (which says why it can't).

pub mod composer;

mod cards;
pub(crate) mod code_context;
mod changes;
pub mod flock;
mod guards;
#[cfg(automation)]
pub(crate) use guards::automation_targets as guard_targets;
pub(crate) use guards::{
    countdown_change as guard_countdown_change, countdown_text as guard_countdown, now_ms, outcome as guard_outcome,
    probe as guard_probe, subject as guard_subject,
};
mod history;
mod prose;
mod prompt_card;
mod review;
pub(crate) mod turns;
mod tool_cards;
mod tool_detail;
mod worklog;

use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

use dove_agents::{ChosenBy, FlowChoice, InstallState, Item, ModelInfo, Status, Usage};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
    dock::{BasePanel, Panel, PanelControl, PanelEvent, PanelState},
    h_flex,
    input::{MoveDown, MoveUp},
    menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    message_scroller::{MessageScroller, MessageScrollerState},
    spinner::Spinner,
    text::{TextViewMotion, TextViewState},
    tooltip::{ManagedTooltipExt as _, Tooltip},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde::{Deserialize, Serialize};

use crate::{
    actions::KeepChanges,
    agents::{self, AgentSession, AgentSessionEvent, AgentStore, AgentStoreEvent},
    chrome::{
        agent_stack::{flock_tile, format_cost, resume_pill},
        confirm::Confirm,
        model_picker::{ModelPicker, ModelPickerEvent},
        provider_logo,
    },
    motion,
    panes::{PaneDeps, ease, ease_id, home_relative, panel_state},
    project::NoticeLevel,
    theme::{Tokens, tokens},
    workspace::notify,
};

use self::{
    changes::{FileChanges, Outcome},
    composer::{ApprovalView, Composer, ComposerDeps, ComposerEvent, ContextView, FlowPill, ModelPill, PinnedChip},
    flock::FlockCard,
    history::{Chat, ChatHistory, ChatHistoryEvent},
    prose::Segment,
    turns::{Part, Shape, Turn},
};

pub const PANEL_NAME: &str = "dove.agent";

/// Key context of the agent block.
pub const AGENT_CONTEXT: &str = "DoveAgent";

/// How long new blocks take to rise in (before the pace scales it).
const BLOCK_ENTER: Duration = Duration::from_millis(200);
/// How long streamed text takes to fade in.
const STREAM_FADE: Duration = Duration::from_millis(180);
/// A press on the model pill this soon after its picker closed is the press
/// that closed it, not a new open.
const PICKER_REOPEN: Duration = Duration::from_millis(250);
/// How long the header's team chip fades and narrows in or out.
const TEAM_EASE: Duration = Duration::from_millis(220);
/// The team chip's widest, which it narrows from.
const TEAM_MAX_W: f32 = 220.;
/// Heights the empty state needs for its title, its hint and its mark.
const EMPTY_WITH_TITLE: f32 = 36.;
const EMPTY_WITH_HINT: f32 = 90.;
const EMPTY_WITH_MARK: f32 = 160.;

/// Persisted state of an agent block: where it works and which chat it
/// shows.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentState {
    pub cwd: Option<PathBuf>,
    /// Flock's session id in `dove.db`.
    #[serde(default)]
    pub session: Option<String>,
    /// Saved by a dove that keeps `session`: without it (a layout from
    /// before) a Flock block reopens its folder's latest chat.
    #[serde(default)]
    pub keeps_chat: bool,
}

/// What a restored block does about the chat it showed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reopen {
    /// Nothing to reopen: an empty block.
    Nothing,
    /// Flock's saved session.
    Chat(Arc<str>),
    /// The folder's latest Flock chat that no block shows (a layout saved
    /// before blocks kept their chat).
    Latest,
}

impl AgentState {
    pub fn reopen(&self) -> Reopen {
        match self.session.as_deref().filter(|id| !id.is_empty()) {
            Some(id) => Reopen::Chat(id.into()),
            None if !self.keeps_chat => Reopen::Latest,
            None => Reopen::Nothing,
        }
    }
}

/// What the block caches about one item, parallel to the session's items.
#[derive(Default)]
struct Row {
    /// A thinking item's markdown.
    thought: Option<Entity<TextViewState>>,
    /// An assistant item's prose, split at its mermaid fences.
    segments: Vec<Segment>,
    /// An edit's preview, ready to draw.
    diff: Option<Rc<worklog::EditPreview>>,
    /// The diff's source, so an update that leaves it alone keeps the preview.
    diff_key: Option<(usize, usize)>,
    /// A prompt's question and code, read from its text.
    prompt: Option<prompt_card::PromptRow>,
    /// A finished command's test counts, read from its output.
    tests: Option<(u32, u32)>,
}

/// How a turn's prompt line is tagged by a compaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tag {
    Summarizing,
    Summarized,
}

/// A turn and what the block shows of it.
struct TurnView {
    turn: Turn,
    tag: Option<Tag>,
    folded: bool,
    changes: Rc<[FileChanges]>,
}

/// One row of the transcript list.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Block {
    /// A finished turn's one-line summary (`open` once unfolded).
    Folded { turn: usize, open: bool },
    User(usize),
    /// A run of thinking and tool calls; `live` while it is the running
    /// turn's last part.
    Work { range: Range<usize>, live: bool },
    Prose { item: usize, streaming: bool },
    Image(usize),
    Plan(usize),
    Notice(usize),
    /// The running turn's streaming dots, when nothing else shows it.
    Dots,
    /// The Flock card: the agents of the run.
    Flock,
    Changes { turn: usize },
    /// A tool call's card; `current` while it is the latest of its lineage
    /// in the latest turn (else it folds to its header).
    Card { item: usize, current: bool },
    Compacting,
    Compacted(usize),
    Summary(usize),
    /// A guard firing (index into the session's) that followed text: its
    /// chip on a row of its own.
    Guard(usize),
    /// A guard suggested from the user's correction (index into the
    /// session's): "Make this a guard?".
    Suggestion(usize),
}

/// What the composer was last told, so syncing is cheap.
#[derive(Default, PartialEq)]
struct ComposerSync {
    busy: bool,
    compacting: bool,
    queue_len: Option<usize>,
    sent_len: Option<usize>,
    approval: Option<(Arc<str>, Option<SharedString>)>,
    model: Option<ModelPill>,
    flow: Option<FlowPill>,
    context: Option<(u32, Option<u64>)>,
}

pub struct AgentPanel {
    deps: PaneDeps,
    cwd: PathBuf,
    session: Option<Entity<AgentSession>>,
    /// Parallel to the session's items.
    rows: Vec<Row>,
    shapes: Vec<Shape>,
    turns: Vec<TurnView>,
    blocks: Vec<Block>,
    /// When each block appeared live, for its entrance.
    born: Vec<Option<Instant>>,
    scroller: Entity<MessageScrollerState>,
    composer: Entity<Composer>,
    synced: ComposerSync,
    /// Flock's name.
    name: SharedString,
    /// Folds the user chose, by the turn's prompt item.
    folds: HashMap<usize, bool>,
    /// Work logs the user opened or closed, by their first item.
    work_open: HashMap<usize, bool>,
    /// Edits whose preview the user opened or closed, by item.
    diff_open: HashMap<usize, bool>,
    /// Tool cards the user opened or folded, by item.
    card_open: HashMap<usize, bool>,
    /// Thoughts shown in full, by item.
    thought_open: HashSet<usize>,
    /// Tool steps showing their detail, by item, with their output's view.
    call_open: HashMap<usize, Entity<TextViewState>>,
    /// Mermaid cards showing their source, by (item, segment).
    source_open: HashSet<(usize, usize)>,
    summary_open: HashSet<usize>,
    /// Guard firings whose detail is open, by firing id.
    guard_open: HashSet<Arc<str>>,
    /// Where the firings show, and what their rewinds dropped.
    guard_places: guards::GuardPlaces,
    /// A prompt's code chips the user unfolded, by (item, part), with when.
    context_open: HashMap<(usize, usize), Instant>,
    /// A prompt's long code blocks shown whole, by (item, part).
    context_all: HashSet<(usize, usize)>,
    /// Changes cards the user kept or undid, by the turn's first item.
    outcomes: HashMap<usize, Outcome>,
    /// Changes per turn, by the turn's first item, with the fingerprint of
    /// the edits they were derived from.
    changes_cache: HashMap<usize, (u64, Rc<[FileChanges]>)>,
    flock: FlockCard,
    /// Drawn inside the watch view: the transcript alone, with no composer,
    /// background bar, Flock or Changes cards.
    embedded: bool,
    /// The model the agent runs on before it says (its first `Models`):
    /// Flock's lead model (`provider/id`) from its roles and config.
    default_model: Option<SharedString>,
    _default_model_load: Option<Task<()>>,
    /// The image item shown zoomed over the block.
    zoom: Option<usize>,
    /// The open model picker and its subscription.
    model_picker: Option<(Entity<ModelPicker>, Subscription)>,
    model_picker_closed: Option<Instant>,
    /// The pinned chips last offered to the composer.
    pinned: Vec<PinnedChip>,
    /// The team chip as last shown, kept while it animates out.
    team_shown: Option<(Vec<Hsla>, SharedString)>,
    /// The transcript region's height at the last layout: a short block's
    /// empty state drops its mark, then its hint, so it never overlaps the
    /// composer.
    transcript_height: Rc<std::cell::Cell<Pixels>>,
    /// Redraws when a clock or an age that shows reads differently (see
    /// [`Self::tick`]): when, and the timer's task.
    ticker: Option<(Instant, Task<()>)>,
    /// When the soonest clock or age the block being drawn drew reads
    /// differently.
    next_change: std::cell::Cell<Option<Instant>>,
    /// The blocks drawn in the last frame that drew a clock or an age, and
    /// when its soonest reads differently.
    clocks: HashMap<usize, Instant>,
    session_subscriptions: Vec<Subscription>,
    /// The chat to reopen once the agent can start (the catalog loads).
    pending_resume: Option<Arc<str>>,
    /// Start a fresh session once the agent can start (a restored or
    /// emptied block), so its composer works as a new block's does.
    start_fresh: bool,
    /// Looking up the chat to reopen (the saved one still exists, or the
    /// folder's latest for [`Reopen::Latest`]); nothing starts meanwhile.
    lookup: Option<Task<()>>,
    /// The chat the saved layout names, so a new id saves the layout.
    saved_chat: Option<Arc<str>>,
    /// The open chat history, and whether the composer's `/resume` drives
    /// it (then the prompt keeps focus and the filter).
    history: Option<(Entity<ChatHistory>, bool, Subscription)>,
    _subscriptions: Vec<Subscription>,
}

impl AgentPanel {
    /// A block showing `session`, which is already running.
    pub fn new(deps: PaneDeps, session: Entity<AgentSession>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let cwd = session.read(cx).cwd().to_path_buf();
        let mut this = Self::build(deps, cwd, window, cx);
        this.attach(session, window, cx);
        this
    }

    /// A block in `cwd` restored from a saved layout: it reopens the chat
    /// it showed (`reopen`) once Flock can start;
    /// with none, it starts the agent then, as a new block does (so the
    /// model pill, the mode switch and the rest of the composer work).
    pub fn restore(deps: PaneDeps, cwd: PathBuf, reopen: Reopen, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self::build(deps, cwd, window, cx);
        match reopen {
            Reopen::Nothing => this.start_fresh = true,
            Reopen::Chat(id) => {
                this.saved_chat = Some(id.clone());
                this.pending_resume = Some(id.clone());
                this.check_chat(id, window, cx);
            }
            Reopen::Latest => this.find_latest(window, cx),
        }
        // Flock may have loaded already: start once this block is in
        // place (the workspace is mid-update now).
        let weak = cx.weak_entity();
        window.defer(cx, move |window, cx| {
            weak.update(cx, |this, cx| this.try_start(window, cx)).ok();
        });
        this
    }

    /// `session`'s transcript alone, for the watch view: no composer,
    /// background bar, Flock or Changes cards.
    pub fn embedded(deps: PaneDeps, session: Entity<AgentSession>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let cwd = session.read(cx).cwd().to_path_buf();
        let mut this = Self::build(deps, cwd, window, cx);
        this.embedded = true;
        this.attach(session, window, cx);
        this
    }

    fn build(deps: PaneDeps, cwd: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = SharedString::new_static(dove_agents::native::NAME);
        let composer = cx.new(|cx| {
            Composer::new(
                ComposerDeps {
                    cwd: cwd.clone(),
                    agent_name: name.clone(),
                },
                window,
                cx,
            )
        });
        let scroller = cx.new(|cx| MessageScrollerState::new(0, cx));
        let store = AgentStore::global(cx);
        let mut subscriptions = vec![
            cx.subscribe_in(&composer, window, Self::on_composer_event),
            // Until a session exists the store says whether Flock can start.
            cx.subscribe_in(&store, window, |this, _, event: &AgentStoreEvent, window, cx| {
                if let AgentStoreEvent::ChatDeleted(id) = event {
                    // A deleted chat doesn't stay on screen (or in the layout).
                    if this.chat_id(cx).as_ref() == Some(id) {
                        this.clear_chat(window, cx);
                    }
                    return;
                }
                if this.session.is_none() && matches!(event, AgentStoreEvent::Changed) {
                    this.sync_mode(cx);
                    this.sync_composer(cx);
                    this.try_start(window, cx);
                    cx.notify();
                }
            }),
        ];
        // The file in front is offered to the composer as a pinned chip.
        if let Some(workspace) = deps.workspace.upgrade() {
            subscriptions.push(cx.observe(&workspace, |this, _, cx| this.sync_pinned(cx)));
        }
        // Service cards say whether their service still runs.
        let service_tabs = crate::tool_watch::service_tabs(cx);
        subscriptions.push(cx.observe(&service_tabs, |_, _, cx| cx.notify()));
        // The flow chip's menu lists the saved Flock flows.
        if let Some(library) = crate::flow_triggers::FlowLibrary::global(cx) {
            subscriptions.push(cx.observe(&library, |this, _, cx| this.sync_composer(cx)));
        }
        // A firing marked a false alarm (here or in Settings) redraws its
        // chip; a suggestion saved or dismissed changes its card.
        let guard_library = crate::guards::GuardLibrary::global(cx);
        subscriptions.push(cx.observe(&guard_library, |this, _, cx| {
            this.rebuild_blocks(true, cx);
            this.remeasure_guards(cx);
            cx.notify();
        }));
        let mut this = Self {
            deps,
            cwd,
            session: None,
            rows: Vec::new(),
            shapes: Vec::new(),
            turns: Vec::new(),
            blocks: Vec::new(),
            born: Vec::new(),
            scroller,
            composer,
            synced: ComposerSync::default(),
            name,
            folds: HashMap::new(),
            work_open: HashMap::new(),
            diff_open: HashMap::new(),
            card_open: HashMap::new(),
            thought_open: HashSet::new(),
            call_open: HashMap::new(),
            source_open: HashSet::new(),
            summary_open: HashSet::new(),
            guard_open: HashSet::new(),
            guard_places: guards::GuardPlaces::default(),
            context_open: HashMap::new(),
            context_all: HashSet::new(),
            outcomes: HashMap::new(),
            changes_cache: HashMap::new(),
            flock: FlockCard::default(),
            embedded: false,
            default_model: None,
            _default_model_load: None,
            zoom: None,
            model_picker: None,
            model_picker_closed: None,
            pinned: Vec::new(),
            team_shown: None,
            transcript_height: Rc::new(std::cell::Cell::new(px(f32::MAX))),
            ticker: None,
            next_change: std::cell::Cell::new(None),
            clocks: HashMap::new(),
            session_subscriptions: Vec::new(),
            pending_resume: None,
            start_fresh: false,
            lookup: None,
            saved_chat: None,
            history: None,
            _subscriptions: subscriptions,
        };
        let roles = cx.background_executor().spawn(async { dove_agents::native::roles() });
        this._default_model_load = Some(cx.spawn(async move |this, cx| {
            let model = lead_model(roles.await);
            let _ = this.update(cx, |this, cx| {
                this.default_model = model;
                this.sync_composer(cx);
                cx.notify();
            });
        }));
        // Panels are built inside a workspace update, so the workspace can't be
        // read yet: pick up the file in front once that update has finished.
        let weak = cx.weak_entity();
        cx.defer(move |cx| {
            weak.update(cx, |this, cx| this.sync_pinned(cx)).ok();
        });
        this.sync_mode(cx);
        this
    }

    /// The session shown, once started.
    pub fn session(&self) -> Option<&Entity<AgentSession>> {
        self.session.as_ref()
    }

    fn attach(&mut self, session: Entity<AgentSession>, window: &mut Window, cx: &mut Context<Self>) {
        self.model_picker = None;
        self.session_subscriptions = vec![
            cx.subscribe_in(&session, window, Self::on_session_event),
            cx.observe(&session, |this, _, cx| {
                this.sync_composer(cx);
                this.note_chat(cx);
                cx.notify();
            }),
        ];
        // A review run's card follows its jobs.
        if let Some(run) = crate::pr_flock::run::of(&session, cx) {
            self.session_subscriptions.push(cx.observe(&run, |this, _, cx| {
                this.rebuild_blocks(true, cx);
                this.remeasure_where(|block| *block == Block::Flock, cx);
                cx.notify();
            }));
        }
        self.session = Some(session.clone());
        self.rows.clear();
        self.shapes.clear();
        self.blocks.clear();
        self.born.clear();
        self.changes_cache.clear();
        // What the user opened and folded belonged to the last chat's items.
        self.folds.clear();
        self.work_open.clear();
        self.diff_open.clear();
        self.card_open.clear();
        self.thought_open.clear();
        self.call_open.clear();
        self.source_open.clear();
        self.summary_open.clear();
        self.context_open.clear();
        self.context_all.clear();
        self.outcomes.clear();
        self.zoom = None;
        self.flock = FlockCard::default();
        let count = session.read(cx).items().len();
        for ix in 0..count {
            self.push_row(ix, false, cx);
        }
        self.scroller.update(cx, |scroller, cx| scroller.reset(0, cx));
        self.synced = ComposerSync::default();
        self.rebuild_blocks(false, cx);
        self.sync_composer(cx);
        self.sync_mode(cx);
        self.note_chat(cx);
        cx.notify();
    }

    /// The chat the block shows: its session's saved id, or the one it
    /// will reopen.
    fn chat_id(&self, cx: &App) -> Option<Arc<str>> {
        match &self.session {
            Some(session) => session.read(cx).session_id().cloned(),
            None => self.pending_resume.clone(),
        }
    }

    /// Whether the block holds a conversation (or is reopening one): a
    /// chat picked from the history opens in a new block then.
    fn has_conversation(&self, cx: &App) -> bool {
        self.pending_resume.is_some()
            || self.session.as_ref().is_some_and(|session| {
                session.read(cx).items().iter().any(|item| matches!(item, Item::User { .. }))
            })
    }

    /// Save the layout once the block's chat changes (Flock names a new
    /// chat when its first message is saved), so a restart finds it even
    /// when dove doesn't quit cleanly.
    fn note_chat(&mut self, cx: &mut Context<Self>) {
        if self.embedded {
            return;
        }
        let chat = self.chat_id(cx);
        if chat == self.saved_chat {
            return;
        }
        self.saved_chat = chat;
        let workspace = self.deps.workspace.clone();
        cx.defer(move |cx| {
            workspace.update(cx, |workspace, cx| workspace.pane_state_changed(cx)).ok();
        });
    }

    /// Once Flock has loaded, reopen [`Self::pending_resume`],
    /// or start a fresh session for [`Self::start_fresh`]. A chat another
    /// block shows already stays there; this one starts fresh instead.
    fn try_start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.lookup.is_some() || (self.pending_resume.is_none() && !self.start_fresh) {
            return;
        }
        if self.session.is_some() {
            self.pending_resume = None;
            self.start_fresh = false;
            return;
        }
        let store = AgentStore::global(cx);
        if let Some(id) = &self.pending_resume
            && store.read(cx).session_of_chat(id, cx).is_some()
        {
            self.pending_resume = None;
            self.start_fresh = true;
        }
        let (info, loading) = {
            let store = store.read(cx);
            (store.flock().cloned(), store.loading())
        };
        let Some(info) = info.filter(agents::can_start) else {
            if !loading {
                // Flock can't start yet (no sign-in): the first prompt says why.
                self.pending_resume = None;
                self.start_fresh = false;
                cx.notify();
            }
            return;
        };
        let resume = self.pending_resume.take();
        self.start_fresh = false;
        let session = store.update(cx, |store, cx| store.start_restored(&info, self.cwd.clone(), resume, cx));
        self.attach(session, window, cx);
    }

    /// A saved chat may be gone (deleted, `dove.db` reset): then the block
    /// starts fresh rather than failing to resume it.
    fn check_chat(&mut self, id: Arc<str>, window: &mut Window, cx: &mut Context<Self>) {
        let lookup = id.clone();
        let found = cx.background_executor().spawn(async move {
            dove_agents::native::sessions().and_then(|store| store.open_session(&lookup)).map(|_| ())
        });
        self.lookup = Some(cx.spawn_in(window, async move |this, cx| {
            let found = found.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.lookup = None;
                if let Err(error) = found {
                    log::warn!("the saved chat {id} can't be reopened, starting a new one: {error:#}");
                    if this.pending_resume.as_ref() == Some(&id) {
                        this.pending_resume = None;
                        this.start_fresh = true;
                    }
                }
                this.try_start(window, cx);
                cx.notify();
            });
        }));
    }

    /// A layout from before blocks kept their chat: reopen the folder's
    /// latest Flock chat that no block shows.
    fn find_latest(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cwd = self.cwd.clone();
        let recent = cx.background_executor().spawn(async move {
            dove_agents::native::sessions().and_then(|store| store.list_recent(&cwd, 8))
        });
        self.lookup = Some(cx.spawn_in(window, async move |this, cx| {
            let recent = recent.await.unwrap_or_else(|error| {
                log::warn!("finding the folder's latest chat failed: {error:#}");
                Vec::new()
            });
            let _ = this.update_in(cx, |this, window, cx| {
                this.lookup = None;
                if this.session.is_some() {
                    return;
                }
                let store = AgentStore::read_global(cx);
                match recent.into_iter().find(|info| store.session_of_chat(&info.id, cx).is_none()) {
                    Some(info) => this.pending_resume = Some(info.id),
                    None => this.start_fresh = true,
                }
                this.try_start(window, cx);
                cx.notify();
            });
        }));
    }

    /// Cache item `ix`, just appended to the session.
    fn push_row(&mut self, ix: usize, live: bool, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else { return };
        let (shape, text, diff, prompt, tests) = {
            let items = session.read(cx).items();
            let Some(item) = items.get(ix) else { return };
            let text = match item {
                Item::Assistant { text, .. } | Item::Thinking { text, .. } => Some(text.clone()),
                _ => None,
            };
            (
                turns::shape(item),
                text,
                worklog::item_diff(item),
                prompt_card::PromptRow::of(item),
                worklog::item_tests(item),
            )
        };
        let mut row = Row {
            prompt,
            tests,
            ..Row::default()
        };
        let fade = TextViewMotion::default().with_stream_fade(if live {
            motion::duration(STREAM_FADE, cx)
        } else {
            Duration::ZERO
        });
        match (shape, text) {
            (Shape::Thinking, Some(text)) => {
                row.thought = Some(cx.new(|cx| TextViewState::markdown(&text, cx).motion(fade)));
            }
            (Shape::Assistant | Shape::Blank, Some(text)) => {
                prose::sync(&mut row.segments, &text, fade, cx);
            }
            _ => {}
        }
        if let Some((key, view)) = diff {
            row.diff_key = Some(key);
            row.diff = Some(Rc::new(view));
        }
        self.rows.push(row);
        self.shapes.push(shape);
    }

    /// Bring row `ix` up to date with its item (replaced or appended to).
    /// True when its segments changed shape (a mermaid fence opened).
    fn refresh_row(&mut self, ix: usize, cx: &mut Context<Self>) -> bool {
        let Some(session) = self.session.clone() else { return false };
        let (text, diff_key, prompt, tests) = {
            let items = session.read(cx).items();
            let Some(item) = items.get(ix) else { return false };
            let text = match item {
                Item::Assistant { text, .. } | Item::Thinking { text, .. } => Some(text.clone()),
                _ => None,
            };
            (text, worklog::diff_key(item), prompt_card::PromptRow::of(item), worklog::item_tests(item))
        };
        let Some(row) = self.rows.get_mut(ix) else { return false };
        if row.prompt.as_ref().map(|row| &row.parts) != prompt.as_ref().map(|prompt| &prompt.parts) {
            row.prompt = prompt;
        }
        row.tests = tests;
        let mut reshaped = false;
        if let Some(text) = text {
            if let Some(state) = &row.thought {
                state.update(cx, |state, cx| state.set_text(&text, cx));
            } else {
                let before = row.segments.len();
                let fade = TextViewMotion::default().with_stream_fade(motion::duration(STREAM_FADE, cx));
                reshaped = prose::sync(&mut row.segments, &text, fade, cx) || before != row.segments.len();
            }
        }
        if diff_key != row.diff_key {
            row.diff_key = diff_key;
            row.diff = session
                .read(cx)
                .items()
                .get(ix)
                .and_then(worklog::item_diff)
                .map(|(_, view)| Rc::new(view));
        }
        reshaped
    }

    /// Stream appended text into row `ix`'s markdown.
    fn append_row_text(&mut self, ix: usize, cx: &mut Context<Self>) -> bool {
        let Some(session) = self.session.clone() else { return false };
        let text = match session.read(cx).items().get(ix) {
            Some(Item::Assistant { text, .. } | Item::Thinking { text, .. }) => text.clone(),
            _ => return false,
        };
        let Some(row) = self.rows.get_mut(ix) else { return false };
        if let Some(state) = &row.thought {
            state.update(cx, |state, cx| state.set_text(&text, cx));
            return false;
        }
        let before = row.segments.len();
        let fade = TextViewMotion::default().with_stream_fade(motion::duration(STREAM_FADE, cx));
        prose::sync(&mut row.segments, &text, fade, cx) || before != row.segments.len()
    }

    fn on_session_event(
        &mut self,
        session: &Entity<AgentSession>,
        event: &AgentSessionEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            AgentSessionEvent::ItemsAdded(range) => {
                if range.start != self.rows.len() {
                    log::warn!("agent rows out of step: {} rows, items from {}", self.rows.len(), range.start);
                    let session = session.clone();
                    self.attach(session, window, cx);
                    return;
                }
                // A reopened chat's transcript replays while the session
                // starts: it is there at once, not streamed in.
                let live = !matches!(session.read(cx).status(), Status::Starting);
                for ix in range.clone() {
                    self.push_row(ix, live, cx);
                }
                self.rebuild_blocks(live, cx);
            }
            AgentSessionEvent::ItemsRemoved(range) => {
                let start = range.start.min(self.rows.len());
                self.rows.truncate(start);
                self.shapes.truncate(start);
                self.folds.retain(|ix, _| *ix < start);
                self.work_open.retain(|ix, _| *ix < start);
                self.diff_open.retain(|ix, _| *ix < start);
                self.card_open.retain(|ix, _| *ix < start);
                self.thought_open.retain(|ix| *ix < start);
                self.call_open.retain(|ix, _| *ix < start);
                self.source_open.retain(|(ix, _)| *ix < start);
                self.context_open.retain(|(ix, _), _| *ix < start);
                self.context_all.retain(|(ix, _)| *ix < start);
                self.outcomes.retain(|ix, _| *ix < start);
                self.changes_cache.clear();
                if self.zoom.is_some_and(|ix| ix >= start) {
                    self.zoom = None;
                }
                self.rebuild_blocks(false, cx);
                if let Some(text) = session.update(cx, |session, _| session.take_composer_text()) {
                    self.composer.update(cx, |composer, cx| {
                        composer.set_text(text, window, cx);
                        composer.focus(window, cx);
                    });
                }
            }
            AgentSessionEvent::TextAppended(ix) => {
                if self.append_row_text(*ix, cx) {
                    self.rebuild_blocks(true, cx);
                }
                self.remeasure_item(*ix, cx);
            }
            AgentSessionEvent::ItemChanged(ix) => {
                self.refresh_row(*ix, cx);
                self.refresh_call_view(*ix, cx);
                self.rebuild_blocks(true, cx);
                self.remeasure_item(*ix, cx);
            }
            AgentSessionEvent::StatusChanged => {
                self.rebuild_blocks(true, cx);
            }
            AgentSessionEvent::CompactionChanged => {
                self.rebuild_blocks(true, cx);
            }
            AgentSessionEvent::FlockChanged => {
                self.changes_cache.clear();
                self.rebuild_blocks(true, cx);
                self.remeasure_where(|block| matches!(block, Block::Flock | Block::Changes { .. }), cx);
            }
            AgentSessionEvent::Message(_) => {
                // The Flock card's footer shows the latest message.
                self.remeasure_where(|block| *block == Block::Flock, cx);
            }
            AgentSessionEvent::QueueChanged | AgentSessionEvent::Activity | AgentSessionEvent::NeedsYouChanged => {}
            // The composer's flow chip follows it (`sync_composer` below).
            AgentSessionEvent::FlowChanged => {}
            AgentSessionEvent::GuardsChanged => {
                if let Some(session) = &self.session {
                    let ids: Vec<Arc<str>> = session.read(cx).guards().iter().map(|firing| firing.id.clone()).collect();
                    crate::guards::GuardLibrary::global(cx).update(cx, |library, cx| library.check(ids, cx));
                }
                self.rebuild_blocks(true, cx);
                self.remeasure_guards(cx);
            }
        }
        self.sync_composer(cx);
        cx.notify();
    }

    /// Remeasure the blocks that draw item `ix`.
    fn remeasure_item(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.remeasure_where(
            |block| match block {
                Block::User(item) | Block::Image(item) | Block::Plan(item) | Block::Notice(item) => *item == ix,
                Block::Prose { item, .. } => *item == ix,
                Block::Work { range, .. } => range.contains(&ix),
                Block::Card { item, .. } => *item == ix,
                Block::Changes { .. } => true,
                _ => false,
            },
            cx,
        );
    }

    fn remeasure_where(&mut self, matches: impl Fn(&Block) -> bool, cx: &mut Context<Self>) {
        let ranges: Vec<usize> = self
            .blocks
            .iter()
            .enumerate()
            .filter(|(_, block)| matches(block))
            .map(|(ix, _)| ix)
            .collect();
        if ranges.is_empty() {
            return;
        }
        self.scroller.update(cx, |scroller, cx| {
            for ix in ranges {
                scroller.remeasure_items(ix..ix + 1, cx);
            }
        });
    }

    /// Derive the turns and the blocks from the session again, and splice
    /// the list from the first block that changed. `live`: new blocks rise in.
    fn rebuild_blocks(&mut self, live: bool, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else {
            if !self.blocks.is_empty() {
                let count = self.blocks.len();
                self.blocks.clear();
                self.born.clear();
                self.turns.clear();
                self.scroller.update(cx, |scroller, cx| {
                    scroller.splice(0..count, 0, cx);
                });
            }
            return;
        };
        // A review run shows its card before Flock starts any worker.
        let review = crate::pr_flock::run::of(&session, cx).is_some();
        let session = session.read(cx);
        let items = session.items();
        // A shape follows its item's text (an answer that was blank grows).
        self.shapes = turns::shapes(items);
        // What guard rewinds dropped never ran: its text isn't drawn.
        self.guard_places = guards::GuardPlaces::new(session, &mut self.shapes);
        let turns = turns::turns(&self.shapes);
        // The latest card of each lineage: an older one folds.
        let mut latest_cards: HashMap<String, usize> = HashMap::new();
        for (ix, item) in items.iter().enumerate() {
            if let Item::Tool(dove_agents::ToolCall { card: Some(card), .. }) = item {
                latest_cards.insert(card.lineage(), ix);
            }
        }
        let running = session.is_working();
        let has_flock = !self.embedded && (review || !session.subagents().is_empty());
        let workers = if self.embedded { 0 } else { flock::running_workers(session.subagents()) };
        let summarized_before = session.compactions().iter().map(|compaction| compaction.at).max().unwrap_or(0);
        let summarizing_before = session.compacting().map_or(0, |compacting| compacting.at);
        let count = turns.len();
        let mut views = Vec::with_capacity(count);
        for (ix, turn) in turns.into_iter().enumerate() {
            let tag = if turn.user.is_none() {
                None
            } else if turn.range.start < summarizing_before {
                Some(Tag::Summarizing)
            } else if turn.range.start < summarized_before {
                Some(Tag::Summarized)
            } else {
                None
            };
            let folded = turn
                .user
                .and_then(|user| self.folds.get(&user).copied())
                .unwrap_or_else(|| tag.is_some() || turns::folds_by_default(&turn, ix, count));
            let changes = self.turn_changes(&turn, session);
            views.push(TurnView {
                turn,
                tag,
                folded,
                changes,
            });
        }

        let flock_turn = has_flock
            .then(|| {
                let turns: Vec<&Turn> = views.iter().map(|view| &view.turn).collect();
                flock::flock_turn(&turns, &self.shapes, workers > 0)
            })
            .flatten();
        let mut blocks = Vec::new();
        let dividers = |at: usize, blocks: &mut Vec<Block>| {
            if session.compacting().is_some_and(|compacting| compacting.at == at) {
                blocks.push(Block::Compacting);
            }
            for (cix, compaction) in session.compactions().iter().enumerate() {
                if compaction.at == at {
                    blocks.push(Block::Compacted(cix));
                    if self.summary_open.contains(&cix) {
                        blocks.push(Block::Summary(cix));
                    }
                }
            }
        };
        // Suggested guards, after the turn of the message that corrected
        // the agent (after its summary when it is folded); dismissed ones
        // are gone.
        let library = crate::guards::GuardLibrary::try_global(cx);
        let mut suggested: Vec<(usize, usize)> = session
            .suggestions()
            .iter()
            .enumerate()
            .filter(|(_, suggestion)| {
                let dismissed = library.as_ref().and_then(|library| library.read(cx).decided(&suggestion.id).cloned())
                    == Some(crate::guards::Decided::Dismissed);
                !dismissed && suggestion.status != dove_agents::SuggestionStatus::Dismissed
            })
            .map(|(six, suggestion)| (suggestion.anchor.as_deref().and_then(|id| session.item_index(id)).unwrap_or(usize::MAX), six))
            .collect();
        for (tix, view) in views.iter().enumerate() {
            dividers(view.turn.range.start, &mut blocks);
            let latest = tix + 1 == count;
            if view.turn.user.is_some() && (view.folded || !latest || view.tag.is_some()) {
                blocks.push(Block::Folded {
                    turn: tix,
                    open: !view.folded,
                });
            }
            // The last turn takes those whose message isn't shown.
            let ours: Vec<usize> = suggested
                .iter()
                .filter(|(anchor, _)| view.turn.range.contains(anchor) || (latest && *anchor >= view.turn.range.end))
                .map(|(_, six)| *six)
                .collect();
            suggested.retain(|(_, six)| !ours.contains(six));
            if view.folded {
                blocks.extend(ours.into_iter().map(Block::Suggestion));
                continue;
            }
            let live_turn = latest && running;
            let last_part = view.turn.parts.len().saturating_sub(1);
            // Firings that followed text go after the part they followed.
            let mut alone: Vec<(usize, usize)> =
                self.guard_places.alone.iter().copied().filter(|(anchor, _)| view.turn.range.contains(anchor)).collect();
            for (pix, part) in view.turn.parts.iter().enumerate() {
                let last_item = match part {
                    Part::Work(range) => range.end.saturating_sub(1),
                    Part::User(ix) | Part::Prose(ix) | Part::Image(ix) | Part::Plan(ix) | Part::Notice(ix) | Part::Card(ix) => *ix,
                };
                blocks.push(match part {
                    Part::User(ix) => Block::User(*ix),
                    Part::Work(range) => Block::Work {
                        range: range.clone(),
                        live: live_turn && pix == last_part,
                    },
                    Part::Prose(ix) => Block::Prose {
                        item: *ix,
                        streaming: live_turn && *ix + 1 == items.len(),
                    },
                    Part::Image(ix) => Block::Image(*ix),
                    Part::Plan(ix) => Block::Plan(*ix),
                    Part::Notice(ix) => Block::Notice(*ix),
                    Part::Card(ix) => Block::Card {
                        item: *ix,
                        current: latest
                            && matches!(&items[*ix], Item::Tool(dove_agents::ToolCall { card: Some(card), .. })
                                if latest_cards.get(&card.lineage()) == Some(ix)),
                    },
                });
                alone.retain(|&(anchor, firing)| {
                    let here = anchor <= last_item;
                    if here {
                        blocks.push(Block::Guard(firing));
                    }
                    !here
                });
            }
            blocks.extend(alone.into_iter().map(|(_, firing)| Block::Guard(firing)));
            blocks.extend(ours.into_iter().map(Block::Suggestion));
            if live_turn && !matches!(view.turn.parts.last(), Some(Part::Work(_) | Part::Prose(_))) {
                blocks.push(Block::Dots);
            }
            if flock_turn == Some(tix) {
                blocks.push(Block::Flock);
            }
            let outcome = view.turn.range.start;
            if !self.embedded
                && !view.changes.is_empty()
                && !self.outcomes.contains_key(&outcome)
                && (!live_turn || workers > 0)
            {
                blocks.push(Block::Changes { turn: tix });
            }
        }
        dividers(items.len(), &mut blocks);
        if views.last().is_some_and(|view| view.turn.range.end < items.len()) {
            // Nothing past the last turn: dividers above cover it.
        }
        self.turns = views;

        let prefix = self
            .blocks
            .iter()
            .zip(&blocks)
            .take_while(|(old, new)| old == new)
            .count();
        let old_len = self.blocks.len();
        let now = Instant::now();
        let mut born: Vec<Option<Instant>> = self.born[..prefix.min(self.born.len())].to_vec();
        born.extend(blocks[prefix..].iter().map(|block| {
            // A block that only moved (or changed its live flag) keeps still.
            let existed = self.blocks.iter().any(|old| same_kind(old, block));
            (live && !existed).then_some(now)
        }));
        let new_len = blocks.len();
        self.blocks = blocks;
        self.born = born;
        if prefix < old_len || prefix < new_len {
            self.scroller.update(cx, |scroller, cx| {
                scroller.splice(prefix..old_len, new_len - prefix, cx);
            });
        }
    }

    /// The files turn `turn` changed, from the cache while its edits are
    /// the same.
    fn turn_changes(&mut self, turn: &Turn, session: &AgentSession) -> Rc<[FileChanges]> {
        let key = changes::fingerprint(session.items(), turn.range.clone(), session.worker_edits());
        if let Some((cached, changes)) = self.changes_cache.get(&turn.range.start)
            && *cached == key
        {
            return changes.clone();
        }
        let changes: Rc<[FileChanges]> =
            changes::turn_changes(session.items(), turn.range.clone(), session.worker_edits(), &self.cwd).into();
        self.changes_cache.insert(turn.range.start, (key, changes.clone()));
        changes
    }

    /// Tell the composer what changed since it was last told.
    fn sync_composer(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else {
            // Before a session starts (a restored block): the model it will
            // run on, the ring empty.
            let model = pill_model(None, &[], self.default_model.as_deref(), flock_effort());
            if self.synced.model != model {
                self.synced.model = model.clone();
                self.composer.update(cx, |composer, cx| composer.set_model(model, cx));
            }
            return;
        };
        let library = crate::flow_triggers::FlowLibrary::global(cx);
        let (busy, compacting, queue, sent, waits_for_tool, approval, model, context, flow) = {
            let session = session.read(cx);
            // The pill shows the model's short id in mono ("opus-5-5") and its
            // provider's logo; until the agent names it, the one it was
            // configured to run on. Its effort is the session's once the
            // agent said ("auto · high" after an Auto session escalated).
            let (current, models) = session.models();
            let effort = session.effort().map_or_else(flock_effort, effort_label);
            let model = pill_model(current.as_deref(), models, self.default_model.as_deref(), effort);
            let context = context_view(session.usage());
            let flow = library.as_ref().and_then(|library| flow_pill(session.flow(), library.read(cx).flows()));
            (
                session.is_busy(),
                session.compacting().is_some(),
                session.queue().to_vec(),
                session.deliveries().to_vec(),
                session.steer_waits_for_tool(),
                session.approval().cloned().map(|approval| {
                    let guard = guard_label(session, &approval);
                    approval_view(approval, guard)
                }),
                model,
                context,
                flow,
            )
        };
        let synced = &mut self.synced;
        let composer = self.composer.clone();
        composer.update(cx, |composer, cx| {
            if synced.busy != busy {
                synced.busy = busy;
                composer.set_busy(busy, cx);
            }
            if synced.compacting != compacting {
                synced.compacting = compacting;
                composer.set_compacting(compacting, cx);
            }
            if synced.queue_len != Some(queue.len()) || !queue.is_empty() {
                synced.queue_len = Some(queue.len());
                composer.set_queue(queue, cx);
            }
            if synced.sent_len != Some(sent.len()) || !sent.is_empty() {
                synced.sent_len = Some(sent.len());
                composer.set_sent(sent, waits_for_tool, cx);
            }
            let approval_key = approval.as_ref().map(|approval| (approval.id.clone(), approval.guard.clone()));
            if synced.approval != approval_key {
                synced.approval = approval_key;
                composer.set_approval(approval, cx);
            }
            if synced.model != model {
                synced.model = model.clone();
                composer.set_model(model, cx);
            }
            if synced.flow != flow {
                synced.flow = flow.clone();
                composer.set_flow(flow, cx);
            }
            let context_key = context.as_ref().map(|context| ((context.used * 1000.) as u32, context.tokens));
            if synced.context != context_key {
                synced.context = context_key;
                composer.set_context(context, cx);
            }
        });
    }

    /// Show Flock's approval mode (`approvals.mode`) on the composer.
    fn sync_mode(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = dove_agents::native::agent_dir() else { return };
        let mode = dove_agent::load_defaults(&dir).approval;
        self.composer.update(cx, |composer, cx| composer.set_mode(mode, cx));
    }

    /// Offer the file in front as a pinned chip.
    fn sync_pinned(&mut self, cx: &mut Context<Self>) {
        let Some(workspace) = self.deps.workspace.upgrade() else { return };
        let pinned: Vec<PinnedChip> = workspace
            .read(cx)
            .active_file()
            .map(|file| PinnedChip {
                path: file.read(cx).path().to_path_buf(),
                lines: None,
            })
            .into_iter()
            .collect();
        if pinned != self.pinned {
            self.pinned = pinned.clone();
            self.composer.update(cx, |composer, cx| composer.set_pinned(pinned, cx));
        }
    }

    /// A clock or an age drawn reads differently `after` from now (the
    /// block drawing it keeps the soonest, [`Self::block_drawn`]).
    fn clock_drawn(&self, after: Duration) {
        let at = Instant::now() + after;
        self.next_change.set(Some(self.next_change.get().map_or(at, |next| next.min(at))));
    }

    /// Block `ix` was drawn: when its soonest clock or age reads differently,
    /// if it drew one, and a redraw then ([`Self::tick`]).
    fn block_drawn(&mut self, ix: usize, cx: &mut Context<Self>) {
        match self.next_change.take() {
            Some(at) => {
                self.clocks.insert(ix, at);
                self.arm_ticker(at, cx);
            }
            None => {
                self.clocks.remove(&ix);
            }
        }
    }

    fn arm_ticker(&mut self, at: Instant, cx: &mut Context<Self>) {
        if self.ticker.as_ref().is_some_and(|(armed, _)| *armed <= at) {
            return;
        }
        let wait = at.saturating_duration_since(Instant::now());
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |this, cx| this.tick(cx));
        });
        self.ticker = Some((at, task));
    }

    /// Redraw when a clock or an age that shows reads differently, and only
    /// then: a label showing seconds redraws once a second, one showing
    /// minutes once a minute. The redraw draws them again, which arms the
    /// next tick. Rows the list draws out of view (its overdraw) don't
    /// count; clocks no longer drawn (a hidden panel, a turn that ended) arm
    /// nothing, so the ticker stops.
    fn tick(&mut self, cx: &mut Context<Self>) {
        self.ticker = None;
        let scroller = self.scroller.read(cx);
        self.clocks.retain(|ix, _| scroller.item_in_view(*ix).unwrap_or(true));
        let now = Instant::now();
        if self.clocks.values().any(|at| *at <= now) {
            cx.notify();
        } else if let Some(&next) = self.clocks.values().min() {
            self.arm_ticker(next, cx);
        }
    }

    fn on_composer_event(
        &mut self,
        _: &Entity<Composer>,
        event: &ComposerEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            ComposerEvent::Submit {
                text,
                attachments,
                steer,
            } => {
                let session = match &self.session {
                    Some(session) => session.clone(),
                    None => match self.start_session(window, cx) {
                        Some(session) => session,
                        None => return,
                    },
                };
                let (text, attachments) = (text.clone(), attachments.clone());
                let steer = *steer;
                session.update(cx, |session, cx| {
                    if steer {
                        session.steer(text, attachments, cx)
                    } else {
                        session.prompt(text, attachments, cx)
                    }
                });
                self.scroller.update(cx, |scroller, cx| scroller.scroll_to_end(cx));
            }
            ComposerEvent::Stop => {
                if let Some(session) = &self.session {
                    session.update(cx, |session, cx| session.cancel(cx));
                }
            }
            ComposerEvent::ModeChanged(mode) => {
                let mode = *mode;
                if let Some(dir) = dove_agents::native::agent_dir() {
                    // Flock reads `approvals.mode` again on its next decision.
                    cx.background_executor()
                        .spawn(async move {
                            if let Err(err) = dove_agent::save_approval_mode(&dir, mode) {
                                log::error!("saving the approval mode failed: {err:#}");
                            }
                        })
                        .detach();
                }
            }
            ComposerEvent::QueueSendNow(ix) => {
                if let Some(session) = &self.session {
                    let ix = *ix;
                    session.update(cx, |session, cx| session.send_queued_now(ix, cx));
                }
            }
            ComposerEvent::QueueEdit(ix) | ComposerEvent::QueueRemove(ix) => {
                // An edit: the composer took the prompt back already.
                if let Some(session) = &self.session {
                    let ix = *ix;
                    session.update(cx, |session, cx| {
                        session.take_queued(ix, cx);
                    });
                }
            }
            ComposerEvent::GuardAnswer { approval, answer } => {
                if let Some(session) = &self.session {
                    let (approval, answer) = (approval.clone(), answer.clone());
                    session.update(cx, |session, cx| session.answer_guard(approval, answer, cx));
                }
            }
            ComposerEvent::GuardHold { approval } => {
                if let Some(session) = &self.session {
                    let approval = approval.clone();
                    session.update(cx, |session, cx| session.hold_guard(approval, cx));
                }
            }
            ComposerEvent::ApprovalChosen { approval, option } => {
                if let Some(session) = &self.session {
                    let (approval, option) = (approval.clone(), option.clone());
                    session.update(cx, |session, cx| session.respond(approval, option, cx));
                }
            }
            ComposerEvent::ModelPicker => self.toggle_model_picker(window, cx),
            ComposerEvent::FlowPicked(id) => {
                if let Some(session) = &self.session {
                    let choice = if &**id == dove_flow::BUILTIN_ID { FlowChoice::Builtin } else { FlowChoice::Saved(id.clone()) };
                    session.update(cx, |session, cx| session.set_flow(choice, cx));
                }
            }
            ComposerEvent::EditFlow(id) => {
                let (workspace, id) = (self.deps.workspace.clone(), dove_flow::model::FlowId::new(id.as_ref()));
                window.defer(cx, move |window, cx| {
                    let _ = workspace.update(cx, |workspace, cx| workspace.open_flow_editor(id, false, window, cx));
                });
            }
            ComposerEvent::Compact => {
                if let Some(session) = &self.session {
                    session.update(cx, |session, cx| session.compact(cx));
                }
            }
            ComposerEvent::Focused(_) => {}
            ComposerEvent::Resume(Some(query)) => {
                let query = query.clone();
                match &self.history {
                    Some((history, true, _)) => {
                        history.update(cx, |history, cx| history.set_query(&query, window, cx));
                    }
                    _ => self.open_history(&query, true, window, cx),
                }
            }
            ComposerEvent::Resume(None) => {
                if matches!(self.history, Some((_, true, _))) {
                    self.history = None;
                    cx.notify();
                }
            }
            ComposerEvent::ResumePick => {
                let Some((history, from_composer, _)) = &mut self.history else { return };
                // ↵ before the chats are read: the history opens the
                // highlighted one once they are, so it stays up for that
                // (the `Resume(None)` right behind this leaves it).
                if history.read(cx).is_loading() {
                    *from_composer = false;
                    history.update(cx, |history, cx| history.open_selected(cx));
                    return;
                }
                // Opened here, not through the history's event: the
                // `Resume(None)` right behind this puts the history away.
                let chat = history.read(cx).selected_chat();
                if let Some(chat) = chat {
                    self.close_history(window, cx);
                    self.open_chat(chat, window, cx);
                }
            }
        }
    }

    /// Start Flock through the store and show its session, or say why it
    /// can't start.
    fn start_session(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<Entity<AgentSession>> {
        let store = AgentStore::global(cx);
        let Some(info) = store.read(cx).flock().cloned() else {
            notify(window, cx, NoticeLevel::Error, "Flock is still loading; try again in a moment".to_string());
            return None;
        };
        if let InstallState::Unavailable(reason) = &info.install {
            notify(window, cx, NoticeLevel::Error, format!("{} can't run yet: {reason}", info.name));
            return None;
        }
        let cwd = self.cwd.clone();
        let session = store.update(cx, |store, cx| store.start(&info, cwd, cx));
        self.attach(session.clone(), window, cx);
        Some(session)
    }

    /// Replace an ended session with a fresh one of the same agent.
    fn restart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.end_session(cx);
        self.rebuild_blocks(false, cx);
        self.start_session(window, cx);
        cx.notify();
    }

    /// A fresh chat in this block; the one it showed stays in the history.
    pub fn new_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.history = None;
        self.clear_chat(window, cx);
        self.composer.update(cx, |composer, cx| composer.focus(window, cx));
    }

    /// End the chat shown (or about to be reopened): the block is empty,
    /// with a fresh session of its agent.
    fn clear_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pending_resume = None;
        self.lookup = None;
        self.end_session(cx);
        self.rebuild_blocks(false, cx);
        self.sync_composer(cx);
        self.note_chat(cx);
        self.start_fresh = true;
        self.try_start(window, cx);
        cx.notify();
    }

    /// The chat history over the block, the caret in its search field (the
    /// ⋯ menu, the palette).
    pub fn show_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.embedded {
            return;
        }
        match &self.history {
            Some((history, _, _)) => {
                let history = history.clone();
                history.update(cx, |history, cx| history.focus_search(window, cx));
            }
            None => self.open_history("", false, window, cx),
        }
    }

    /// Open the history filtered by `query`; `from_composer` (`/resume`)
    /// leaves the caret in the prompt.
    fn open_history(&mut self, query: &str, from_composer: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (root, project) = {
            let project = self.deps.project.read(cx);
            (project.root().to_path_buf(), project.name())
        };
        let current = self.chat_id(cx);
        let history = cx.new(|cx| ChatHistory::new(root, project, current, query, from_composer, window, cx));
        if !from_composer {
            history.update(cx, |history, cx| history.focus_search(window, cx));
        }
        let subscription = cx.subscribe_in(&history, window, Self::on_history_event);
        self.model_picker = None;
        self.history = Some((history, from_composer, subscription));
        cx.notify();
    }

    /// ↑/↓ while the composer's `/resume` drives the history: move its
    /// highlight (and keep the key from the prompt). Otherwise the key goes on.
    fn step_resume(&mut self, down: bool, cx: &mut Context<Self>) {
        let Some((history, true, _)) = &self.history else { return };
        cx.stop_propagation();
        history.update(cx, |history, cx| history.step(down, cx));
    }

    /// Put the history away; the caret goes back to the prompt (which
    /// drops a `/resume` that drove it).
    fn close_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, from_composer, _)) = self.history.take() else { return };
        self.composer.update(cx, |composer, cx| {
            if from_composer {
                composer.set_text(String::new(), window, cx);
            }
            composer.focus(window, cx);
        });
        cx.notify();
    }

    fn on_history_event(
        &mut self,
        _: &Entity<ChatHistory>,
        event: &ChatHistoryEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            ChatHistoryEvent::Open(chat) => {
                let chat = chat.clone();
                self.close_history(window, cx);
                self.open_chat(chat, window, cx);
            }
            ChatHistoryEvent::Dismissed => self.close_history(window, cx),
            ChatHistoryEvent::Deleting(id) => {
                // Every block showing it (this one too) empties.
                let id = id.clone();
                AgentStore::global(cx).update(cx, |store, cx| store.chat_deleted(id, cx));
            }
            ChatHistoryEvent::Renamed { id, title } => {
                if let Some(open) = AgentStore::read_global(cx).session_of_chat(id, cx) {
                    let title = title.clone();
                    open.update(cx, |session, cx| session.rename(title, cx));
                }
            }
        }
    }

    /// Open `chat`: where a block shows it already, that block; here when
    /// this Flock block has no conversation and works in the chat's
    /// folder; else in a new block.
    fn open_chat(&mut self, chat: Chat, window: &mut Window, cx: &mut Context<Self>) {
        let store = AgentStore::global(cx);
        if let Some(open) = store.read(cx).session_of_chat(&chat.id, cx) {
            if self.session.as_ref() != Some(&open) {
                let workspace = self.deps.workspace.clone();
                window.defer(cx, move |window, cx| {
                    workspace.update(cx, |workspace, cx| workspace.open_session(open, window, cx)).ok();
                });
            }
            return;
        }
        let Some(info) = store.read(cx).startable().cloned() else {
            notify(window, cx, NoticeLevel::Error, "Flock can't start here yet, so the chat can't be reopened".to_string());
            return;
        };
        let cwd = if chat.cwd.is_dir() { chat.cwd.clone() } else { self.cwd.clone() };
        let same_folder = history::same_folder(&cwd, &self.cwd);
        if !self.has_conversation(cx) && same_folder {
            self.end_session(cx);
            let session = store.update(cx, |store, cx| store.start_resumed(&info, cwd, Some(chat.id), cx));
            self.attach(session, window, cx);
            self.composer.update(cx, |composer, cx| composer.focus(window, cx));
            return;
        }
        let session = store.update(cx, |store, cx| store.start_resumed(&info, cwd, Some(chat.id), cx));
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace.update(cx, |workspace, cx| workspace.open_session(session, window, cx)).ok();
        });
    }

    fn end_session(&mut self, cx: &mut Context<Self>) {
        self.session_subscriptions.clear();
        self.ticker = None;
        self.model_picker = None;
        if let Some(session) = self.session.take() {
            AgentStore::global(cx).update(cx, |store, cx| store.close(&session, cx));
        }
        self.rows.clear();
        self.shapes.clear();
    }

    /// Whether the block may close now: yes unless the agent is working,
    /// when it asks first and closes itself on Stop and Close. Leaving the
    /// dock ends the session ([`BasePanel::on_removed`]).
    fn ask_to_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let working = self.session.as_ref().is_some_and(|session| session.read(cx).is_working());
        if !working {
            return true;
        }
        let name = self.name.clone();
        let answer = Confirm::new(format!("Stop {name} and close?"))
            .detail("The agent is still working. Closing the block ends its session.")
            .danger("Stop and Close")
            .cancel("Cancel")
            .ask(window, cx);
        let this = cx.entity();
        window
            .spawn(cx, async move |cx| {
                if let Some(0) = answer.await {
                    let _ = this.update_in(cx, |this, window, cx| this.remove(window, cx));
                }
            })
            .detach();
        false
    }

    fn remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity();
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.remove_panel(this, window, cx));
        });
    }

    /// Open `path` (relative to the agent's folder) in an editor block.
    fn open_path(&self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let path = self.absolute(path);
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.open_file(path, window, cx));
        });
    }

    fn absolute(&self, path: &Path) -> PathBuf {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.cwd.join(path)
        }
    }

    /// The watch view of this session: every changed file's diff, live.
    fn open_watch(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_watch_on(None, window, cx);
    }

    /// The watch view of this session on `agent`'s tab (a worker's name;
    /// `None` for the lead).
    fn open_watch_on(&self, agent: Option<Arc<str>>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else { return };
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.open_watch_on(session, agent, window, cx));
        });
    }

    /// The Changes view on this session's change (everyone's edits), where
    /// it is reviewed and the comments go back to its agents.
    fn review_changes(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else { return };
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| {
                workspace.open_agent_changes(session, crate::changes::Who::Everyone, crate::changes::Span::Session, window, cx)
            });
        });
    }

    /// Open the model picker over the composer's model pill, or close it.
    fn toggle_model_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model_picker.take().is_some() {
            cx.notify();
            return;
        }
        if self.model_picker_closed.take().is_some_and(|at| at.elapsed() < PICKER_REOPEN) {
            return;
        }
        let Some(session) = self.session.clone() else { return };
        let (current, models) = {
            let session = session.read(cx);
            let (current, models) = session.models();
            (current.clone(), models.to_vec())
        };
        let anchor = self.composer.read(cx).model_anchor();
        let picker = cx.new(|cx| ModelPicker::new(models, current, anchor, window, cx));
        let subscription = cx.subscribe_in(&picker, window, move |this, picker, event: &ModelPickerEvent, window, cx| {
            if !this.model_picker.as_ref().is_some_and(|(open, _)| open == picker) {
                return;
            }
            if let ModelPickerEvent::Selected(id) = event {
                let id = id.clone();
                session.update(cx, |session, cx| session.set_model(id, cx));
            }
            this.model_picker = None;
            this.model_picker_closed = Some(Instant::now());
            this.composer.update(cx, |composer, cx| composer.focus(window, cx));
            cx.notify();
        });
        self.model_picker = Some((picker, subscription));
        cx.notify();
    }

    /// Ask, then rewind the session to just before its `user_index`th
    /// prompt; the prompt comes back into the composer.
    fn confirm_rewind(&mut self, user_index: usize, preview: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        let answer = Confirm::new("Rewind to before this message?")
            .detail(format!("“{preview}” and everything after it leave the conversation. The message comes back into the composer."))
            .danger("Rewind")
            .cancel("Cancel")
            .ask(window, cx);
        let session = self.session.clone();
        window
            .spawn(cx, async move |cx| {
                if let (Some(0), Some(session)) = (answer.await, session) {
                    session.update(cx, |session, cx| session.rewind(user_index, cx));
                }
            })
            .detach();
    }

    /// Fold or unfold turn `turn`.
    fn toggle_turn(&mut self, turn: usize, cx: &mut Context<Self>) {
        let Some(view) = self.turns.get(turn) else { return };
        let Some(user) = view.turn.user else { return };
        self.folds.insert(user, !view.folded);
        self.rebuild_blocks(true, cx);
        cx.notify();
    }

    fn toggle_work(&mut self, start: usize, open: bool, cx: &mut Context<Self>) {
        self.work_open.insert(start, !open);
        self.remeasure_where(|block| matches!(block, Block::Work { range, .. } if range.start == start), cx);
        cx.notify();
    }

    /// The team chip: scroll to the Flock card, or watch the agents when the
    /// card isn't in the transcript.
    fn show_flock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.reveal_flock(cx) {
            self.open_watch(window, cx);
        }
    }

    /// Scroll the Flock card into view; false when the transcript has none.
    pub fn reveal_flock(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(ix) = self.blocks.iter().position(|block| *block == Block::Flock) else {
            return false;
        };
        self.scroller.update(cx, |scroller, cx| {
            scroller.scroll_to_item(ix, cx);
        });
        true
    }

    /// Keep (Ctrl+Y): dismiss the latest Changes card.
    fn keep_changes(&mut self, _: &KeepChanges, _: &mut Window, cx: &mut Context<Self>) {
        let latest = self.blocks.iter().rev().find_map(|block| match block {
            Block::Changes { turn } => Some(*turn),
            _ => None,
        });
        match latest {
            Some(turn) => self.settle_changes(turn, Outcome::Kept, cx),
            None => cx.propagate(),
        }
    }

    fn settle_changes(&mut self, turn: usize, outcome: Outcome, cx: &mut Context<Self>) {
        let Some(view) = self.turns.get(turn) else { return };
        self.outcomes.insert(view.turn.range.start, outcome);
        self.rebuild_blocks(true, cx);
        cx.notify();
    }

    /// Flock's logo, as a tile of `size` with corners of `radius`.
    fn logo(&self, size: Pixels, radius: Pixels, t: &Tokens) -> AnyElement {
        flock_tile(size, radius, t).into_any_element()
    }

    fn render_block(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(block) = self.blocks.get(ix).cloned() else {
            return div().into_any_element();
        };
        let t = tokens(cx);
        // A prompt card, or a folded turn without a tag, shows its age.
        let age_of = match &block {
            Block::User(item) => Some(*item),
            Block::Folded { turn, .. } => self
                .turns
                .get(*turn)
                .filter(|view| view.tag.is_none())
                .and_then(|view| view.turn.user),
            _ => None,
        };
        let age_time = age_of.and_then(|item| self.session.as_ref()?.read(cx).times().get(item).copied());
        if let Some(time) = age_time {
            self.clock_drawn(next_age_change(time, SystemTime::now()));
        }
        let element = match &block {
            Block::Folded { turn, open } => self.render_folded(*turn, *open, &t, cx),
            Block::User(item) => self.render_user(*item, &t, cx),
            Block::Work { range, live } => self.render_work(range.clone(), *live, &t, window, cx),
            Block::Prose { item, streaming } => self.render_prose(*item, *streaming, &t, cx),
            Block::Image(item) => self.render_image(*item, &t, cx),
            Block::Plan(item) => self.render_plan(*item, &t, cx),
            Block::Notice(item) => self.render_notice(*item, &t, cx),
            Block::Dots => cards::dots(&t, cx),
            Block::Flock => self.render_flock(&t, window, cx),
            Block::Changes { turn } => self.render_changes(*turn, &t, cx),
            Block::Card { item, current } => self.render_card(*item, *current, &t, cx),
            Block::Compacting => self.render_compacting(&t, cx),
            Block::Compacted(compaction) => self.render_compacted(*compaction, &t, cx),
            Block::Summary(compaction) => self.render_summary(*compaction, &t, cx),
            Block::Guard(firing) => self.render_guard_row(*firing, &t, cx),
            Block::Suggestion(suggestion) => self.render_suggestion(*suggestion, &t, cx),
        };
        self.block_drawn(ix, cx);
        // Summarized turns fade back.
        let faded = match &block {
            Block::Folded { turn, .. } => self.turns.get(*turn).is_some_and(|view| view.tag.is_some()),
            _ => false,
        };
        let element = div()
            .w_full()
            .pb(px(10.))
            .when(faded, |this| this.opacity(0.55))
            .child(element);
        let enter = motion::duration(BLOCK_ENTER, cx);
        match self.born.get(ix).copied().flatten() {
            Some(born) if born.elapsed() < enter => element
                .relative()
                .with_animation(ElementId::NamedInteger("agent-block-in".into(), ix as u64), Animation::new(enter), |row, t| {
                    let eased = 1. - (1. - t).powi(3);
                    row.opacity(eased).top(px(6. * (1. - eased)))
                })
                .into_any_element(),
            _ => element.into_any_element(),
        }
    }

    fn render_empty(&self, t: &Tokens, cx: &App) -> AnyElement {
        let name = self.name.clone();
        let loading = self.session.is_none() && AgentStore::read_global(cx).flock().is_none();
        let status = self.session.as_ref().map(|session| session.read(cx).status().clone());
        let folder = home_relative(&self.cwd);
        let reopening = self.pending_resume.is_some()
            || (matches!(status, Some(Status::Starting)) && self.chat_id(cx).is_some());
        let hint: AnyElement = match &status {
            _ if reopening => h_flex()
                .gap(px(8.))
                .child(Spinner::new().xsmall().color(t.text_muted))
                .child("Reopening the chat…")
                .into_any_element(),
            Some(Status::Starting) => h_flex()
                .gap(px(8.))
                .child(Spinner::new().xsmall().color(t.text_muted))
                .child(format!("Starting {name}…"))
                .into_any_element(),
            Some(Status::Failed(message)) => div()
                .text_color(t.danger)
                .child(SharedString::from(message.clone()))
                .into_any_element(),
            _ if loading => h_flex()
                .gap(px(8.))
                .child(Spinner::new().xsmall().color(t.text_muted))
                .child(format!("Starting {name}…"))
                .into_any_element(),
            _ => div()
                .child(format!("Ask {name} to explain, change or run anything in {folder}."))
                .into_any_element(),
        };
        // Taller than the whole: the mark (44 + gap), the title (20) and the
        // hint (two lines) give way in that order.
        let height = f32::from(self.transcript_height.get());
        v_flex()
            .size_full()
            .overflow_hidden()
            .items_center()
            .justify_center()
            .gap(px(10.))
            .px(px(24.))
            .when(height >= EMPTY_WITH_MARK, |this| this.child(self.logo(px(44.), px(12.), t)))
            .when(height >= EMPTY_WITH_TITLE, |this| {
                this.child(
                    div()
                        .flex_none()
                        .text_size(px(15.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text)
                        .child(name),
                )
            })
            .when(height >= EMPTY_WITH_HINT, |this| {
                this.child(
                    div()
                        .max_w(px(360.))
                        .text_center()
                        .text_size(t.row_size)
                        .text_color(t.text_muted)
                        .child(hint),
                )
            })
            .into_any_element()
    }

    /// The transcript (or empty state): it takes the room the composer
    /// leaves, never more, and clips; its height is measured for
    /// [`Self::render_empty`].
    fn transcript_region(&self, transcript: AnyElement) -> Div {
        let height = self.transcript_height.clone();
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .child(transcript)
            .child(
                canvas(
                    move |bounds, window, _| {
                        let measured = bounds.size.height;
                        let before = f32::from(height.replace(measured));
                        let after = f32::from(measured);
                        // Redraw only when the empty state crosses a step.
                        let step = |h: f32| [EMPTY_WITH_TITLE, EMPTY_WITH_HINT, EMPTY_WITH_MARK].iter().filter(|s| h >= **s).count();
                        if step(before) != step(after) {
                            window.refresh();
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
    }

    /// A line offering to go on with what dove's closing cut off: the
    /// session and every agent under it, in one action.
    fn render_interrupted(&self, session: &AgentSession, t: &Tokens, cx: &Context<Self>) -> Option<AnyElement> {
        let cut = session.interruption()?;
        let hint = SharedString::from(cut.hint());
        Some(
            h_flex()
                .flex_none()
                .px(px(24.))
                .pb(px(10.))
                .gap(px(8.))
                .text_size(t.row_size)
                .text_color(t.warning)
                .child(Icon::new(IconName::CirclePause).size(px(13.)))
                .child(div().min_w_0().truncate().child(cut.line()))
                .child(
                    resume_pill("agent-resume", t)
                        .managed_tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx))
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            if let Some(session) = &this.session {
                                session.update(cx, |session, cx| session.resume(cx));
                            }
                        }))
                        .child(guard_probe("resume")),
                )
                .into_any_element(),
        )
    }

    /// A line offering a restart once the session has ended.
    fn render_ended(&self, session: &AgentSession, t: &Tokens, cx: &Context<Self>) -> Option<AnyElement> {
        if session.is_live() {
            return None;
        }
        let failed = matches!(session.status(), Status::Failed(_));
        Some(
            h_flex()
                .flex_none()
                .px(px(24.))
                .pb(px(10.))
                .gap(px(8.))
                .text_size(t.row_size)
                .text_color(if failed { t.danger } else { t.text_muted })
                .child(Icon::new(if failed { IconName::CircleX } else { IconName::Info }).size(px(13.)))
                .child(if failed { "The session failed" } else { "The session has ended" })
                .child(
                    Button::new("agent-restart")
                        .ghost()
                        .xsmall()
                        .icon(IconName::RotateCw)
                        .label("Restart")
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.restart(window, cx))),
                )
                .into_any_element(),
        )
    }

    /// The header's history button: the session's prompts, newest first;
    /// choosing one rewinds to just before it.
    fn history_button(&self, t: &Tokens, cx: &Context<Self>) -> Option<AnyElement> {
        let session = self.session.as_ref()?.read(cx);
        let prompts: Vec<(usize, SharedString)> = session
            .items()
            .iter()
            .filter(|item| matches!(item, Item::User { .. }))
            .enumerate()
            .filter_map(|(user_index, item)| match item {
                Item::User { text, .. } if !turns::is_injected(text) => {
                    Some((user_index, clip(first_line(text), 64)))
                }
                _ => None,
            })
            .collect();
        if prompts.is_empty() {
            return None;
        }
        let weak = cx.weak_entity();
        Some(
            Button::new("agent-history")
                .ghost()
                .rounded(px(7.))
                .w(px(26.))
                .h(px(26.))
                .p_0()
                .child(Icon::new(IconName::RotateCcwClock).size(px(15.)).text_color(t.text_muted))
                .tooltip("Rewind to an earlier message")
                .dropdown_menu(move |mut menu, _, _| {
                    menu = menu.min_w(px(260.)).label("Rewind to before…");
                    for (user_index, preview) in prompts.iter().rev().cloned() {
                        let weak = weak.clone();
                        let label = preview.clone();
                        menu = menu.item(PopupMenuItem::new(label).icon(IconName::Rewind).on_click(
                            move |_, window, cx| {
                                let preview = preview.clone();
                                let _ = weak.update(cx, |this, cx| this.confirm_rewind(user_index, preview, window, cx));
                            },
                        ));
                    }
                    menu
                })
                .anchor(Anchor::TopRight)
                .into_any_element(),
        )
    }
}

impl EventEmitter<PanelEvent> for AgentPanel {}

impl Focusable for AgentPanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.composer.focus_handle(cx)
    }
}

impl BasePanel for AgentPanel {
    fn panel_name(&self) -> &'static str {
        PANEL_NAME
    }

    fn on_removed(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.end_session(cx);
    }

    fn dump(&self, cx: &App) -> PanelState {
        panel_state(
            PANEL_NAME,
            &AgentState {
                session: self.chat_id(cx).map(|id| id.to_string()),
                keeps_chat: true,
                cwd: Some(self.cwd.clone()),
            },
        )
    }
}

impl Panel for AgentPanel {
    fn tab_name(&self, cx: &App) -> Option<SharedString> {
        Some(match &self.session {
            Some(session) => session.read(cx).title(),
            None => self.name.clone(),
        })
    }

    /// The agent's mark, its name and the session's title.
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let title = self.session.as_ref().and_then(|session| {
            let session = session.read(cx);
            session.has_title().then(|| session.title())
        });
        h_flex()
            .gap(px(8.))
            .max_w(px(360.))
            .overflow_hidden()
            .child(self.logo(px(22.), px(6.), &t))
            .child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .text_size(px(13.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.text)
                    .child(self.name.clone()),
            )
            .when_some(title, |this, title| {
                this.child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_size(px(12.5))
                        .text_color(t.text_muted)
                        .font_weight(FontWeight::NORMAL)
                        .child(title),
                )
            })
    }

    /// The team chip (the workers running now), the cost and the history
    /// (rewind) button.
    fn title_suffix(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let session = self.session.clone()?;
        let t = tokens(cx);
        let (team, cost, usage) = {
            let session = session.read(cx);
            let running = flock::running_team(session.subagents());
            let team = flock::team_label(running.len()).map(|label| {
                let colors: Vec<Hsla> = running.iter().map(|ix| flock::agent_color(*ix, &t)).collect();
                (colors, SharedString::from(label))
            });
            let cost = session.usage().cost_usd.filter(|cost| *cost > 0.).map(format_cost);
            (team, cost, session.usage().clone())
        };
        // The chip fades and narrows out once the last worker finishes: the
        // last look it had stays while it goes.
        let visible = team.is_some();
        if let Some(team) = &team {
            self.team_shown = Some(team.clone());
        }
        let shown = ease(
            ease_id("agent-team", cx.entity_id().as_u64()),
            if visible { 1. } else { 0. },
            TEAM_EASE,
            window,
            cx,
        );
        let team = if visible || shown > 0.01 { self.team_shown.clone() } else { None };
        if !visible && shown <= 0.01 {
            self.team_shown = None;
        }
        let history = self.history_button(&t, cx);
        if team.is_none() && cost.is_none() && history.is_none() {
            return None;
        }
        let ring = t.panel_bg;
        Some(
            h_flex()
                .gap(px(8.))
                .when_some(team, |this, (colors, label)| {
                    this.child(
                        h_flex()
                            .id("agent-team")
                            .flex_none()
                            .max_w(px(TEAM_MAX_W * shown))
                            .opacity(shown)
                            .overflow_hidden()
                            .gap(px(6.))
                            .pl(px(6.))
                            .pr(px(9.))
                            .py(px(3.))
                            .rounded(px(20.))
                            .bg(t.pill_bg)
                            .cursor_pointer()
                            .managed_tooltip(|window, cx| Tooltip::new("Show the Flock").build(window, cx))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.show_flock(window, cx)))
                            .child(h_flex().flex_none().children(colors.into_iter().enumerate().map(
                                move |(ix, color)| {
                                    div()
                                        .size(px(14.))
                                        .when(ix > 0, |this| this.ml(px(-4.)))
                                        .rounded_full()
                                        .border_2()
                                        .border_color(ring)
                                        .bg(color)
                                },
                            )))
                            .child(
                                div()
                                    .flex_none()
                                    .whitespace_nowrap()
                                    .text_size(px(11.5))
                                    .text_color(t.text_secondary)
                                    .child(label),
                            ),
                    )
                })
                .when_some(cost, |this, cost| {
                    let breakdown = format!(
                        "Session cost · {} in · {} out · {} cached",
                        format_count(usage.input_tokens),
                        format_count(usage.output_tokens),
                        format_count(usage.cache_read_tokens)
                    );
                    this.child(
                        div()
                            .id("agent-cost")
                            .flex_none()
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.5))
                            .text_color(t.text_muted)
                            .child(cost)
                            .managed_tooltip(move |window, cx| Tooltip::new(breakdown.clone()).build(window, cx)),
                    )
                })
                .children(history),
        )
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        Some(PanelControl::Menu)
    }

    fn confirm_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.ask_to_close(window, cx)
    }

    /// New chat (this one stays in the history) and the chat history.
    fn dropdown_menu(&mut self, menu: PopupMenu, _: &mut Window, cx: &mut Context<Self>) -> PopupMenu {
        if self.embedded {
            return menu;
        }
        let new = cx.weak_entity();
        let history = cx.weak_entity();
        menu.item(PopupMenuItem::new("New chat").icon(IconName::MessageSquarePlus).on_click(move |_, window, cx| {
            new.update(cx, |this, cx| this.new_chat(window, cx)).ok();
        }))
        .item(PopupMenuItem::new("Chat history").icon(IconName::MessagesSquare).on_click(move |_, window, cx| {
            history.update(cx, |this, cx| this.show_history(window, cx)).ok();
        }))
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Render for AgentPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        // The blocks drawn in this frame say again what clocks they show.
        self.clocks.clear();
        // The picker follows the model pill when the pane moves.
        if let Some((picker, _)) = &self.model_picker {
            let anchor = self.composer.read(cx).model_anchor();
            picker.update(cx, |picker, cx| picker.set_anchor(anchor, cx));
        }
        let transcript = if self.blocks.is_empty() {
            self.render_empty(&t, cx)
        } else {
            let this = cx.entity();
            MessageScroller::new("agent-transcript", self.scroller.clone(), move |ix, window, cx| {
                this.update(cx, |this, cx| this.render_block(ix, window, cx))
            })
            .with_list_style(StyleRefinement::default().pt(px(8.)).pb(px(8.)))
            .with_row_style(if self.embedded {
                // The watch view's main column: a readable measure, centred.
                StyleRefinement::default().px(px(14.)).max_w(t.reading_width).mx_auto()
            } else {
                StyleRefinement::default().px(px(24.))
            })
            .with_bottom_fade(t.panel_bg)
            .into_any_element()
        };
        let zoom = self.zoom.and_then(|item| self.render_zoom(item, &t, window, cx));
        let root = v_flex()
            .relative()
            .size_full()
            .key_context(AGENT_CONTEXT)
            .on_action(cx.listener(Self::keep_changes));
        if self.embedded {
            return root.child(self.transcript_region(transcript)).children(zoom);
        }
        let background = self.render_background(&t, cx);
        let ended = self.session.clone().and_then(|session| self.render_ended(session.read(cx), &t, cx));
        let interrupted = self.session.clone().and_then(|session| self.render_interrupted(session.read(cx), &t, cx));
        root.pb(px(12.))
            // Files dropped anywhere on the panel attach to the composer. The
            // popovers (model picker, history) occlude, so a drop on them is
            // refused on purpose; the zoom overlay lets it through.
            .group(DROP_GROUP)
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                this.composer.update(cx, |composer, cx| {
                    composer.add_paths(paths.paths().to_vec(), cx);
                    composer.focus(window, cx);
                });
            }))
            // ↑/↓ in a prompt holding `/resume` move the history's highlight.
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| this.step_resume(false, cx)))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| this.step_resume(true, cx)))
            .children(background)
            .child(self.transcript_region(transcript))
            .children(ended)
            .children(interrupted)
            .child(div().flex_none().px(px(24.)).child(self.composer.clone()))
            .children(self.model_picker.as_ref().map(|(picker, _)| picker.clone()))
            .children(self.history.as_ref().map(|(history, _, _)| history.clone()))
            .children(zoom)
            .child(render_drop_target(&t))
    }
}

/// The group the panel's drop highlight follows.
const DROP_GROUP: &str = "agent-drop";

/// The panel's one drop highlight: hidden until files are dragged over the
/// panel, then an accent outline over all of it saying a drop attaches them.
/// It has no handlers, so it never takes the pointer from what is under it.
fn render_drop_target(t: &Tokens) -> Div {
    let (border, tint) = (t.accent_border, t.accent_tint);
    div().absolute().inset_0().p(px(6.)).child(
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .rounded(t.radius_pane)
            .border_2()
            .text_size(px(13.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(t.accent)
            .invisible()
            .group_drag_over::<ExternalPaths>(DROP_GROUP, move |style| style.visible().bg(tint).border_color(border))
            .child("Drop to attach"),
    )
}

/// Whether two blocks are the same thing (an old one moved or changed its
/// live flag), so it doesn't rise in again.
fn same_kind(old: &Block, new: &Block) -> bool {
    match (old, new) {
        (Block::Folded { turn: a, .. }, Block::Folded { turn: b, .. }) => a == b,
        (Block::Work { range: a, .. }, Block::Work { range: b, .. }) => a.start == b.start,
        (Block::Prose { item: a, .. }, Block::Prose { item: b, .. }) => a == b,
        (Block::Changes { turn: a }, Block::Changes { turn: b }) => a == b,
        (Block::Card { item: a, .. }, Block::Card { item: b, .. }) => a == b,
        _ => old == new,
    }
}

/// The Flock flow chip, from the flow the session runs and the saved
/// flows: shown once the user has a flow of their own or the chat runs
/// one (only the built-in and nothing saved: no chip).
fn flow_pill(flow: Option<&agents::FlowView>, library: &[crate::flow_triggers::LibraryFlow]) -> Option<FlowPill> {
    let flow = flow?;
    if library.is_empty() && flow.is_builtin() {
        return None;
    }
    let name: SharedString = if flow.is_builtin() || flow.name.is_empty() { "Flock (default)".into() } else { flow.name.clone().into() };
    let mut flows: Vec<(Arc<str>, SharedString, Option<SharedString>)> = vec![(dove_flow::BUILTIN_ID.into(), "Flock (default)".into(), None)];
    flows.extend(library.iter().map(|saved| {
        // Why a chat can't run it (F02 is `validate::chat_problem`).
        let refused: Option<SharedString> = if saved.flow.is_none() {
            Some("couldn't open".into())
        } else if !saved.chat {
            Some("no On prompt, so a chat can't run it".into())
        } else if saved.errors > 0 {
            Some(if saved.errors == 1 { "1 problem".into() } else { format!("{} problems", saved.errors).into() })
        } else {
            None
        };
        (Arc::from(saved.id.as_str()), SharedString::from(saved.name.clone()), refused)
    }));
    Some(FlowPill { name, this_chat: flow.chosen_by == ChosenBy::Chat, current: flow.id.clone(), flows })
}

/// The model pill: the model the session names (`provider/id`, its
/// provider from `models` when it lists it), else `default`, the one it was
/// configured to run on.
fn pill_model(
    current: Option<&str>,
    models: &[ModelInfo],
    default: Option<&str>,
    effort: Option<SharedString>,
) -> Option<ModelPill> {
    let id = current.filter(|model| !model.trim().is_empty()).or(default)?;
    let provider = models.iter().find(|model| &*model.id == id).and_then(|model| model.provider.as_deref());
    Some(ModelPill {
        label: SharedString::from(flock::short_model(id)),
        effort,
        logo: provider_logo::logo(id, provider),
    })
}

/// Flock's lead model, as `provider/id`, from its roles.
fn lead_model(roles: anyhow::Result<Vec<dove_agent::RoleInfo>>) -> Option<SharedString> {
    let roles = roles.inspect_err(|err| log::warn!("reading Flock's roles failed: {err:#}")).ok()?;
    let lead = roles.into_iter().find(|role| role.role == "lead")?;
    lead.model.map(|model| SharedString::from(format!("{}/{}", model.provider, model.id)))
}

/// The context ring's numbers from the usage, when the agent reports them.
fn context_view(usage: &Usage) -> Option<ContextView> {
    let used = usage.context_used.or_else(|| {
        let (tokens, window) = (usage.context_tokens?, usage.context_window?);
        (window > 0).then(|| tokens as f32 / window as f32)
    })?;
    Some(ContextView {
        used: used.clamp(0., 1.),
        tokens: usage.context_tokens,
        window: usage.context_window,
        breakdown: usage.context_breakdown,
        compact_at: usage.compact_at,
    })
}

/// A guard pause's heading ("Guard · same failing command ×5"), when the
/// approval is one: its options are the guard's.
fn guard_label(session: &AgentSession, approval: &dove_agents::Approval) -> Option<SharedString> {
    if !approval.options.iter().any(|option| option.id.as_ref() == dove_agents::GUARD_CHANGE) {
        return None;
    }
    Some(match session.guard_pause(&approval.id) {
        Some(firing) => format!("Guard · {}", guards::subject(firing)).into(),
        None => "Guard".into(),
    })
}

/// The approval dock's view of `approval`: a worker's (`[Worker] title`)
/// names the worker; a guard's pause has its heading.
fn approval_view(approval: dove_agents::Approval, guard: Option<SharedString>) -> ApprovalView {
    let (agent, title) = match approval
        .title
        .strip_prefix('[')
        .and_then(|rest| rest.split_once("] "))
    {
        Some((agent, title)) => (Some(SharedString::from(agent.to_string())), title.to_string()),
        None => (None, approval.title.clone()),
    };
    ApprovalView {
        id: approval.id,
        agent,
        title: title.into(),
        detail: approval.detail.map(SharedString::from),
        options: approval.options,
        guard,
        expires_at: approval.expires_at,
    }
}

/// Flock's default reasoning effort, for the model pill.
fn flock_effort() -> Option<SharedString> {
    let dir = dove_agents::native::agent_dir()?;
    match dove_agent::load_defaults(&dir).thinking {
        dove_agent::Thinking::Off => None,
        thinking => Some(thinking.name().into()),
    }
}

/// The pill's effort from what the session said: its level, after `auto ·`
/// while it is set to Auto.
fn effort_label(effort: &dove_agents::EffortInfo) -> Option<SharedString> {
    match (effort.auto, effort.level.as_deref()) {
        (true, Some(level)) => Some(format!("auto · {level}").into()),
        (true, None) => Some("auto".into()),
        (false, level) => level.map(|level| SharedString::from(level.to_string())),
    }
}

/// The first non-empty line of `text`.
fn first_line(text: &str) -> &str {
    text.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or_default()
}

/// `text` cut to `max` characters, with an ellipsis when cut.
fn clip(text: &str, max: usize) -> SharedString {
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", text[..end].trim_end()).into(),
        None => SharedString::from(text.to_string()),
    }
}

/// How long ago `time` was: `40s`, `2m`, `3h`, `2d`.
fn format_age(time: SystemTime) -> SharedString {
    let secs = time.elapsed().map_or(0, |elapsed| elapsed.as_secs());
    if secs < 60 {
        format!("{secs}s").into()
    } else if secs < 3600 {
        format!("{}m", secs / 60).into()
    } else if secs < 86_400 {
        format!("{}h", secs / 3600).into()
    } else {
        format!("{}d", secs / 86_400).into()
    }
}

/// How long after `now` the age (as [`format_age`] reads it) of a prompt
/// sent at `time` reads differently.
fn next_age_change(time: SystemTime, now: SystemTime) -> Duration {
    let age = now.duration_since(time).unwrap_or_default();
    let unit = match age.as_secs() {
        0..60 => 1,
        60..3600 => 60,
        3600..86_400 => 3600,
        _ => 86_400,
    };
    until_change(age, Duration::from_secs(unit))
}

/// How long until a clock that shows `shown` in steps of `unit` reads
/// differently: a little past the step, so the redraw reads the new label.
fn until_change(shown: Duration, unit: Duration) -> Duration {
    let unit = unit.as_millis().max(1);
    Duration::from_millis((unit - shown.as_millis() % unit) as u64 + 20)
}

/// How long until [`format_span`] of a running `shown` reads differently.
fn span_change(shown: Duration) -> Duration {
    until_change(shown, Duration::from_secs(1))
}

/// How long until [`format_duration`] of a running `shown` reads
/// differently: its tenths (and milliseconds) are read every half second.
fn duration_change(shown: Duration) -> Duration {
    let unit = if shown < Duration::from_secs(10) { Duration::from_millis(500) } else { Duration::from_secs(1) };
    until_change(shown, unit)
}

/// `4s`, `38s`, `1m 12s`.
fn format_span(duration: Duration) -> SharedString {
    let secs = duration.as_secs();
    if secs < 60 {
        format!("{secs}s").into()
    } else {
        format!("{}m {:02}s", secs / 60, secs % 60).into()
    }
}

/// `12ms`, `1.8s`, `12s`, `2m 05s`.
fn format_duration(duration: Duration) -> SharedString {
    let millis = duration.as_millis();
    if millis < 1000 {
        return format!("{millis}ms").into();
    }
    let secs = duration.as_secs_f32();
    if secs < 10. {
        format!("{secs:.1}s").into()
    } else if secs < 60. {
        format!("{}s", secs as u64).into()
    } else {
        let secs = secs as u64;
        format!("{}m {:02}s", secs / 60, secs % 60).into()
    }
}

/// `950`, `34k`, `1.2M`.
fn format_count(count: u64) -> String {
    if count < 1_000 {
        count.to_string()
    } else if count < 100_000 {
        let k = count as f64 / 1_000.;
        if k < 10. { format!("{k:.1}k") } else { format!("{k:.0}k") }
    } else if count < 1_000_000 {
        format!("{}k", count / 1_000)
    } else {
        format!("{:.1}M", count as f64 / 1_000_000.)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn the_flow_chip_shows_once_there_is_a_flow_to_pick() {
        let file = include_str!("../../../dove-flow/tests/fixtures/research-build.dove-flow");
        let builtin = agents::FlowView::loaded("flock".into(), "Flock (default)".into(), 0, ChosenBy::Builtin, "{}");
        assert_eq!(flow_pill(Some(&builtin), &[]), None, "nothing saved: no chip");
        assert_eq!(flow_pill(None, &[]), None);
        let parsed = std::sync::Arc::new(dove_flow::parse(file).unwrap());
        let saved = crate::flow_triggers::LibraryFlow {
            id: dove_flow::model::FlowId::new("rb"),
            name: "Research + build".into(),
            errors: 0,
            flow: Some(parsed.clone()),
            chat: true,
        };
        let triggers_only = crate::flow_triggers::LibraryFlow {
            id: dove_flow::model::FlowId::new("pr"),
            name: "PR reviewer".into(),
            errors: 0,
            flow: Some(parsed),
            chat: false,
        };
        let broken = crate::flow_triggers::LibraryFlow {
            id: dove_flow::model::FlowId::new("old"),
            name: "old".into(),
            errors: 0,
            flow: None,
            chat: false,
        };
        let pill = flow_pill(Some(&builtin), &[saved.clone(), triggers_only, broken]).unwrap();
        assert_eq!(pill.name, "Flock (default)");
        assert!(!pill.this_chat);
        assert_eq!(
            pill.flows.iter().map(|(id, _, refused)| (&**id, refused.as_deref())).collect::<Vec<_>>(),
            [("flock", None), ("rb", None), ("pr", Some("no On prompt, so a chat can't run it")), ("old", Some("couldn't open"))]
        );
        let chat = agents::FlowView::loaded("rb".into(), "Research + build".into(), 3, ChosenBy::Chat, file);
        let pill = flow_pill(Some(&chat), &[saved]).unwrap();
        assert_eq!((pill.name.as_ref(), pill.this_chat, &*pill.current), ("Research + build", true, "rb"));
    }

    #[test]
    fn a_restored_block_reopens_its_chat() {
        let state = |session: Option<&str>, keeps_chat: bool| AgentState {
            cwd: None,
            session: session.map(Into::into),
            keeps_chat,
        };
        assert_eq!(state(Some("0199-ab"), true).reopen(), Reopen::Chat("0199-ab".into()));
        assert_eq!(state(None, true).reopen(), Reopen::Nothing, "a block that never chatted");
        assert_eq!(state(Some(""), true).reopen(), Reopen::Nothing);
        assert_eq!(state(None, false).reopen(), Reopen::Latest, "a layout from before");
        // A block saved by a dove that also ran other agents: it is Flock's now.
        let other: AgentState =
            serde_json::from_str(r#"{"agent":"claude","cwd":"C:/w","keeps_chat":true,"had_chat":true}"#).unwrap();
        assert_eq!(other.reopen(), Reopen::Nothing);
        // A layout from before this field: the folder's latest chat.
        let old: AgentState = serde_json::from_str(r#"{"agent":"dove","cwd":"C:/w"}"#).unwrap();
        assert_eq!(old.reopen(), Reopen::Latest);
    }

    #[test]
    fn the_pill_names_the_configured_model_until_the_agent_does() {
        let label = |pill: Option<ModelPill>| pill.map(|pill| pill.label);
        let lead = Some("anthropic/claude-opus-5-5");
        assert_eq!(label(pill_model(None, &[], lead, None)).as_deref(), Some("opus-5-5"));
        assert_eq!(label(pill_model(Some(""), &[], lead, None)).as_deref(), Some("opus-5-5"), "never a blank pill");
        assert_eq!(label(pill_model(Some("anthropic/claude-sonnet-5"), &[], lead, None)).as_deref(), Some("sonnet-5"));
        assert_eq!(pill_model(None, &[], None, None), None);
    }

    #[test]
    fn the_pill_shows_the_provider_logo() {
        let logo = |current, models: &[ModelInfo]| pill_model(current, models, None, None).and_then(|pill| pill.logo);
        assert_eq!(logo(Some("anthropic/claude-opus-5-5"), &[]), Some("icons/providers/anthropic.svg"));
        assert_eq!(logo(Some("openai-codex/gpt-5.6-sol"), &[]), Some("icons/providers/openai.svg"));
        // The listed model's provider decides.
        let listed = ModelInfo { id: "grok-4.20".into(), name: "Grok 4.20".into(), provider: Some("openrouter".into()) };
        assert_eq!(logo(Some("grok-4.20"), &[listed]), Some("icons/providers/openrouter.svg"));
        assert_eq!(logo(Some("lm-studio/qwen3-coder"), &[]), None);
        let pill = pill_model(Some("anthropic/claude-opus-5-5"), &[], None, Some("high".into())).unwrap();
        assert_eq!(pill.effort.as_deref(), Some("high"));
    }

    #[test]
    fn the_pill_shows_an_auto_sessions_level() {
        let info = |level: Option<&str>, auto, escalated: Option<&str>| dove_agents::EffortInfo {
            level: level.map(Into::into),
            auto,
            escalated: escalated.map(str::to_owned),
        };
        assert_eq!(effort_label(&info(Some("low"), true, None)).as_deref(), Some("auto · low"));
        assert_eq!(effort_label(&info(Some("high"), true, Some("the plan is long (9 items)"))).as_deref(), Some("auto · high"));
        assert_eq!(effort_label(&info(Some("medium"), false, None)).as_deref(), Some("medium"));
        assert_eq!(effort_label(&info(None, false, None)), None);
    }

    #[test]
    fn counts_durations_and_ages_read_short() {
        assert_eq!(format_count(950), "950");
        assert_eq!(format_count(1_234), "1.2k");
        assert_eq!(format_count(340_500), "340k");
        assert_eq!(format_count(1_200_000), "1.2M");
        assert_eq!(format_duration(Duration::from_millis(12)).as_ref(), "12ms");
        assert_eq!(format_duration(Duration::from_millis(1800)).as_ref(), "1.8s");
        assert_eq!(format_duration(Duration::from_secs(125)).as_ref(), "2m 05s");
        assert_eq!(format_span(Duration::from_secs(72)).as_ref(), "1m 12s");
        let ago = SystemTime::now() - Duration::from_secs(14 * 60 + 5);
        assert_eq!(format_age(ago).as_ref(), "14m");
    }

    #[test]
    fn clocks_redraw_only_when_a_shown_label_changes() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        // 12.3 s old: "12s" turns "13s" in 0.7 s (and a little).
        let second = now - Duration::from_millis(12_300);
        assert_eq!(next_age_change(second, now), Duration::from_millis(720));
        // 2 min 10 s old: "2m" turns "3m" in 50 s.
        let minute = now - Duration::from_secs(130);
        assert_eq!(next_age_change(minute, now), Duration::from_millis(50_020));
        // A prompt stamped after `now` (a clock step) reads "0s".
        let ahead = now + Duration::from_secs(3);
        assert_eq!(next_age_change(ahead, now), Duration::from_millis(1_020));
        // "Working 2m 05s" a quarter second in: the next second.
        assert_eq!(span_change(Duration::from_millis(125_250)), Duration::from_millis(770));
        // "1.8s" is read again at 2.0 s, "12s" at 13 s.
        assert_eq!(duration_change(Duration::from_millis(1_800)), Duration::from_millis(220));
        assert_eq!(duration_change(Duration::from_millis(12_300)), Duration::from_millis(720));
    }

    #[test]
    fn worker_approvals_name_the_worker() {
        let approval = |title: &str| dove_agents::Approval {
            id: "a".into(),
            title: title.into(),
            detail: None,
            tool: None,
            options: Vec::new(),
            expires_at: None,
        };
        let view = approval_view(approval("[Worker] cargo test --workspace"), None);
        assert_eq!(view.agent.as_ref().map(|agent| agent.as_ref()), Some("Worker"));
        assert_eq!(view.title.as_ref(), "cargo test --workspace");
        assert!(approval_view(approval("Run cargo test?"), None).agent.is_none());
    }

    #[test]
    fn context_falls_back_to_tokens_over_the_window() {
        let usage = Usage {
            context_tokens: Some(418_000),
            context_window: Some(1_000_000),
            ..Usage::default()
        };
        let view = context_view(&usage).expect("a ring");
        assert!((view.used - 0.418).abs() < 1e-4);
        assert!(context_view(&Usage::default()).is_none());
    }
}
