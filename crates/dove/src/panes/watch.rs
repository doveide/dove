//! The agent watch view: what one [`AgentSession`] is working on, live.
//! Double-clicking an agent (its logo in the dock's stack, its row in the
//! agents popover or manager, its card in the nest) opens it; a row of the
//! Flock card opens it on that worker. The layout follows
//! `design/code/frame-agent-watch-ivory.html`:
//!
//! - on top, for a Flock run, a tab per agent ("Flock (lead)", then the
//!   workers, running ones first) with its status dot and short model id;
//!   the tab picks the agent everything below shows;
//! - left, the agent (logo, name, status, the task it was given, cost, time,
//!   tokens and context), the files it changed with their line counts and a
//!   live dot on the one it is editing, the files it read, and Following,
//!   Pop out and Stop;
//! - centre, a tab per changed file. Diff shows the agent's whole change on
//!   the diff surface (the Changes view's rows: every file in one scroll,
//!   complete, with Keep and Undo per change); a tab jumps to its file.
//!   Its lines take comments as in the Changes view: the change's review
//!   threads, the same ones, with the review bar under the diff, sent to
//!   the agent shown. Ask on selected lines puts them in the composer at
//!   the right. File shows the file as it is now in the code editor,
//!   read-only, with the agent's caret and name flag on the line it is
//!   editing. While Following, the view goes to the newest edit: the diff
//!   opens to its line, the editor springs there;
//! - right, the agent's live transcript (the agent block's own work logs,
//!   prose, diagrams, images and streaming dots) or its activity feed
//!   (reads, edits, commands, messages), a pending approval of that agent,
//!   and a composer that writes to the agent shown: it steers the lead, or
//!   messages the worker through its lead.
//!
//! Everything comes from [`AgentSession::work`], which the session keeps up
//! to date item by item; the view rebuilds only what a revision changed. A
//! worker's transcript is a session of its own the lead keeps
//! ([`AgentSession::watch_worker`]). Pop out moves the view into a window of
//! its own ([`open_window`]).

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

use dove_agents::{Approval, ApprovalKind, Attachment, Status, Subagent, ToolStatus};
use dove_diff::{Diff, DiffOptions, Side};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
    dock::{BasePanel, Panel, PanelControl, PanelEvent, PanelState},
    h_flex,
    input::{Editor, EditorState, GutterDecoration, GutterDecorationCollection, RopeExt as _, TabSize},
    menu::{DropdownMenu as _, PopupMenuItem},
    tooltip::{ManagedTooltipExt as _, Tooltip},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    agents::{ActivityKind, AgentSession, ChangedFile, EditLocation, FileChange},
    changes::{ChangeSet, ChangeSetEvent, FileId, FileTexts, SideText, Span, Who},
    chrome::{
        agent_stack::{
            activity_label, agent_logo, context_bar, format_cost, format_elapsed, format_tokens, session_color,
            status_pill, total_tokens, worker_logo,
        },
        top_strip::{Crumb, TopStrip, TopStripInfo},
    },
    motion,
    panes::{
        PaneDeps, SELECT_EASE, Tool, Tools,
        agent::{
            AgentPanel,
            code_context::Quote,
            composer::{Composer, ComposerDeps, ComposerEvent, SteerBox},
            flock::{agent_color, short_model},
        },
        diff_surface::{DiffSurface, Lookups, SurfaceEvent},
        ease, ease_id,
        file::{crumbs_for, read_text},
        file_icon, language_for, mix,
        review::{self, ReviewEvent, ReviewThreads},
    },
    project::{NoticeLevel, Project, ProjectEvent},
    settings::Material,
    theme::{ThemeId, Tokens, tokens},
    win_icon,
    workspace::{Workspace, window_options},
};

pub const PANEL_NAME: &str = "dove.watch";

/// The left and right columns (`pane-watch`, `pane-activity`).
const LEFT_WIDTH: Pixels = px(300.);
const RIGHT_WIDTH: Pixels = px(332.);
/// The right column showing a transcript, wider for its cards.
const TRANSCRIPT_WIDTH: Pixels = px(420.);
/// In a narrow pane the side columns give way down to these, so the centre
/// keeps [`CENTRE_MIN`] for its tabs, controls and diff.
const LEFT_MIN: Pixels = px(224.);
const RIGHT_MIN: Pixels = px(256.);
const CENTRE_MIN: Pixels = px(280.);
/// Below this the centre's header drops its controls' labels: Diff and File
/// as icons, the live chip without whom it follows.
const CENTRE_LABELLED: Pixels = px(480.);
/// One cycle of a working agent's tab dot.
const GLOW: Duration = Duration::from_millis(1600);
/// The design's 22px caret bar spans 17px of a 21px row.
const CARET_HEIGHT: Pixels = px(17.);
/// How far down the view the followed line sits.
const FOLLOW_AT: f32 = 0.35;
/// While the shown agent works, its running clock and the activity's
/// relative times tick this often. An idle or finished agent's view has no
/// clock: its time stands and the activity shows times of day.
const TICK: Duration = Duration::from_secs(1);
/// The pop-out window's size before the display clamps it.
const WINDOW_SIZE: Size<Pixels> = size(px(1440.), px(900.));

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Diff,
    File,
}

/// What the right column shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Right {
    Transcript,
    Activity,
}

/// What an agent tab's dot says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TabState {
    /// Working (a glow).
    Working,
    /// Waiting on you.
    NeedsYou,
    Done,
    Failed,
    /// Idle or exited.
    Idle,
}

impl TabState {
    fn of(status: &Status) -> Self {
        match status {
            Status::Starting | Status::Working => TabState::Working,
            Status::NeedsYou => TabState::NeedsYou,
            Status::Done => TabState::Done,
            Status::Failed(_) => TabState::Failed,
            Status::Idle | Status::Exited | Status::Interrupted => TabState::Idle,
        }
    }

    fn running(self) -> bool {
        matches!(self, TabState::Working | TabState::NeedsYou)
    }
}

/// One tab of the agent strip.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AgentTab {
    /// The worker's name; `None` for the lead.
    pub agent: Option<Arc<str>>,
    pub name: SharedString,
    /// The short model id (`opus-5-5`), when known.
    pub model: Option<SharedString>,
    pub state: TabState,
    /// Index among the subagents, for a worker's colour.
    pub ix: Option<usize>,
}

/// The strip's tabs: the lead, then the workers, running ones (working or
/// waiting on you) first, each group in the order they started.
pub(crate) fn agent_tabs(lead: AgentTab, subagents: &[Subagent]) -> Vec<AgentTab> {
    let worker = |(ix, agent): (usize, &Subagent)| AgentTab {
        agent: Some(Arc::from(agent.name.as_str())),
        name: SharedString::from(agent.name.clone()),
        model: agent.model.as_deref().map(|model| SharedString::from(short_model(model))),
        state: TabState::of(&agent.status),
        ix: Some(ix),
    };
    let workers: Vec<AgentTab> = subagents.iter().enumerate().map(worker).collect();
    let (running, rest): (Vec<AgentTab>, Vec<AgentTab>) = workers.into_iter().partition(|tab| tab.state.running());
    std::iter::once(lead).chain(running).chain(rest).collect()
}

/// The tab of `agent` (a worker's name, `None` for the lead).
pub(crate) fn tab_of(tabs: &[AgentTab], agent: Option<&str>) -> Option<usize> {
    tabs.iter().position(|tab| tab.agent.as_deref() == agent)
}

/// Which activity rows show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Filter {
    All,
    Edits,
    Reads,
    Commands,
    Messages,
}

impl Filter {
    const ALL: [Filter; 5] = [Filter::All, Filter::Edits, Filter::Reads, Filter::Commands, Filter::Messages];

    fn label(self) -> &'static str {
        match self {
            Filter::All => "All activity",
            Filter::Edits => "Edits",
            Filter::Reads => "Reads",
            Filter::Commands => "Commands",
            Filter::Messages => "Messages",
        }
    }

    fn shows(self, kind: ActivityKind) -> bool {
        match self {
            Filter::All => true,
            Filter::Edits => matches!(kind, ActivityKind::Edit | ActivityKind::Delete | ActivityKind::Move),
            Filter::Reads => matches!(kind, ActivityKind::Read | ActivityKind::Search | ActivityKind::Fetch),
            Filter::Commands => matches!(kind, ActivityKind::Command | ActivityKind::Task | ActivityKind::Tool),
            Filter::Messages => kind == ActivityKind::Message,
        }
    }
}

/// Where the agent changed a file, for the file view's gutter: the runs of
/// new lines it added and the new lines its removals were before (0-based,
/// in the edit's new text).
#[derive(Debug, Default, PartialEq)]
struct FileMarks {
    added: Vec<Range<u32>>,
    removed_at: Vec<u32>,
}

impl FileMarks {
    fn new(old: Option<&str>, new: &str) -> Self {
        let diff = Diff::new(old.unwrap_or_default(), new, &DiffOptions::default());
        let mut marks = Self::default();
        for block in diff.blocks() {
            if !block.old.is_empty() {
                marks.removed_at.push(block.new.start as u32);
            }
            if !block.new.is_empty() {
                marks.added.push(block.new.start as u32..block.new.end as u32);
            }
        }
        marks
    }
}

/// Where `text` (an edit's new text) starts in `content` (the file now), in
/// lines: 0 when it is the whole file, `None` when it is not in the file.
fn locate(content: &str, text: &str) -> Option<u32> {
    if content == text {
        return Some(0);
    }
    if text.is_empty() {
        return None;
    }
    let at = content.find(text)?;
    Some(content[..at].matches('\n').count() as u32)
}

/// The file view's editor.
struct CodeView {
    editor: Entity<EditorState>,
    marks: GutterDecorationCollection,
}

impl CodeView {
    fn new(path: &Path, text: String, window: &mut Window, cx: &mut App) -> Self {
        let line_number_size = tokens(cx).line_number_size;
        let language = language_for(path);
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language(language)
                .line_number(true)
                .line_number_text_size(line_number_size)
                .indent_guides(true)
                .folding(false)
                .tab_size(TabSize {
                    tab_size: 4,
                    hard_tabs: false,
                })
                .soft_wrap(false)
                .default_value(text)
        });
        let marks = editor.update(cx, |editor, cx| {
            editor.set_readonly(true, cx);
            editor.create_gutter_decorations_collection(Vec::new(), cx)
        });
        Self { editor, marks }
    }

    /// Replace the text, keeping where the view is scrolled to.
    fn set_text(&self, text: &str, window: &mut Window, cx: &mut App) {
        self.editor.update(cx, |editor, cx| {
            let offset = editor.scroll_offset();
            editor.set_value(text, window, cx);
            editor.set_scroll_offset(offset, cx);
        });
    }
}

/// A changed file's tab.
struct Tab {
    path: PathBuf,
    name: SharedString,
    /// The folder it is in, for its row.
    dir: SharedString,
    /// The project's name, then each path component.
    crumbs: Vec<SharedString>,
    change: FileChange,
    added: SharedString,
    removed: SharedString,
    /// "+31 −6".
    counts: SharedString,
    /// The file's revision in the agent's work.
    revision: u64,
    /// 1-based line of the edit's new text where the latest edit ended.
    line: Option<u32>,
    marks: FileMarks,
    /// The file revision `marks` were made from, `None` before they are.
    marks_revision: Option<u64>,
    file: Option<CodeView>,
    /// The file on disk as last read (or why it could not be), and the
    /// revision it was read for.
    disk: Option<(u64, Result<Arc<str>, SharedString>)>,
    /// Where the edit's new text starts in the file on disk, in lines.
    offset: Option<u32>,
    load: Option<Task<()>>,
}

/// A read file's row.
struct ReadRow {
    path: PathBuf,
    name: SharedString,
    dir: SharedString,
}

/// An activity row, with its relative time formatted once per change.
struct ActivityRow {
    kind: ActivityKind,
    title: SharedString,
    detail: SharedString,
    status: Option<ToolStatus>,
    time: SystemTime,
    path: Option<PathBuf>,
    /// The seconds the relative time was formatted for (`None`: a time of
    /// day, while the agent is idle), and the label.
    ago: (Option<u64>, SharedString),
}

/// The editor scroll springing to the followed line.
struct FollowScroll {
    editor: WeakEntity<EditorState>,
    row: u32,
    state: SpringState,
    last: Instant,
}

/// What a view moved between its page, a tab and a window of its own
/// carries over.
#[derive(Clone)]
pub struct WatchState {
    following: bool,
    mode: Mode,
    active: Option<PathBuf>,
    agent: Option<Arc<str>>,
}

pub struct WatchPanel {
    deps: PaneDeps,
    /// The lead's session. `None` only for a view restored from a saved
    /// layout: sessions don't outlive dove, so it removes itself.
    session: Option<Entity<AgentSession>>,
    /// The agent whose tab shows: a Flock worker by name, or the lead.
    agent: Option<Arc<str>>,
    /// The session drawn: the lead's, or the selected worker's.
    shown: Option<Entity<AgentSession>>,
    shown_subscription: Option<Subscription>,
    /// The shown agent's transcript, drawn by the agent block.
    transcript: Option<Entity<AgentPanel>>,
    right: Right,
    strip_scroll: ScrollHandle,
    /// The workspace's window, when the view is popped out into its own.
    home: Option<AnyWindowHandle>,
    focus_handle: FocusHandle,
    following: bool,
    mode: Mode,
    filter: Filter,
    tabs: Vec<Tab>,
    active: Option<usize>,
    reads: Vec<ReadRow>,
    activity: Vec<ActivityRow>,
    current: Option<EditLocation>,
    /// The first message the agent was given.
    task: Option<SharedString>,
    /// "3 files", "+42 −9", "14 files".
    changed_label: SharedString,
    totals_label: SharedString,
    read_label: SharedString,
    /// The work revision the rows were built from.
    synced: Option<u64>,
    /// The usage line, keyed by cents, elapsed seconds and tokens.
    usage: Option<((i64, u64, u64), SharedString, SharedString, SharedString)>,
    /// The shown agent's steer box: the chat's composer, its attachments
    /// and voice.
    composer: Entity<Composer>,
    /// Every agent's steer box, by worker name (`None`: the lead's), each
    /// sending to its own agent: what was written or quoted for one agent
    /// stays with it while another agent's tab shows.
    composers: HashMap<Option<Arc<str>>, (Entity<Composer>, Subscription)>,
    /// The composer's placeholder says "Steer" (a turn is running).
    steering: Option<bool>,
    follow: Option<FollowScroll>,
    /// Diff mode's rows: the shown agent's whole change. Made when Diff is
    /// first shown for that agent.
    surface: Option<Entity<DiffSurface>>,
    /// The threads of the shown agent's change, on the diff's rows: the
    /// review the Changes view shows for it.
    review: Option<Entity<ReviewThreads>>,
    _surface_subscriptions: Vec<Subscription>,
    _review_subscriptions: Vec<Subscription>,
    /// The edit's line (1-based) to open the diff to once its file is in
    /// the change: Following, the change set may hear of an edit after
    /// the view does.
    reveal: Option<(PathBuf, u32)>,
    activity_scroll: ScrollHandle,
    /// The centre's width at the last layout (0 before the first), for
    /// whether its header has room for labels.
    centre_width: Rc<Cell<Pixels>>,
    /// Minimize to a tab (on the page) or Open as a page (in a tab), and
    /// Pop out.
    tools: Tools,
    /// The view is its run's page (crate::views::ViewKind::Watch).
    paged: bool,
    /// Redraws once a [`TICK`] while the shown agent works.
    ticker: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl WatchPanel {
    /// A view of `session`, on `agent`'s tab (a worker; `None` for the lead).
    pub fn new(
        deps: PaneDeps,
        session: Entity<AgentSession>,
        agent: Option<Arc<str>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::build(deps, Some(session), None, window, cx);
        this.select_agent(agent, window, cx);
        this
    }

    /// A view of `session` going on from `state`: one moved between its
    /// page, a tab and a window of its own (`home`, the workspace's window,
    /// for that).
    pub fn restore(
        deps: PaneDeps,
        session: Entity<AgentSession>,
        state: WatchState,
        home: Option<AnyWindowHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut panel = Self::build(deps, Some(session), home, window, cx);
        panel.following = state.following;
        panel.mode = state.mode;
        panel.select_agent(state.agent, window, cx);
        if let Some(ix) = state.active.and_then(|active| panel.tabs.iter().position(|tab| tab.path == active)) {
            panel.select_tab(ix, false, window, cx);
        }
        panel
    }

    /// A view restored from a saved layout, with no session to watch.
    pub fn orphan(deps: PaneDeps, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::build(deps, None, None, window, cx)
    }

    fn build(
        deps: PaneDeps,
        session: Option<Entity<AgentSession>>,
        home: Option<AnyWindowHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (composer, sends) = Self::composer_for(&deps, session.as_ref(), None, window, cx);
        let composers = HashMap::from([(None, (composer.clone(), sends))]);
        let mut subscriptions = Vec::new();
        if let Some(session) = &session {
            // The lead's changes move the agent strip, even with a worker shown.
            subscriptions.push(cx.observe_in(session, window, |this, _, window, cx| {
                this.sync(window, cx);
                cx.notify();
            }));
        }
        let tools = Self::tools_for(false, cx);
        Self {
            deps,
            session,
            agent: None,
            shown: None,
            shown_subscription: None,
            transcript: None,
            right: Right::Transcript,
            strip_scroll: ScrollHandle::new(),
            home,
            focus_handle: cx.focus_handle(),
            following: true,
            mode: Mode::Diff,
            filter: Filter::All,
            tabs: Vec::new(),
            active: None,
            reads: Vec::new(),
            activity: Vec::new(),
            current: None,
            task: None,
            changed_label: SharedString::default(),
            totals_label: SharedString::default(),
            read_label: SharedString::default(),
            synced: None,
            usage: None,
            composer,
            composers,
            steering: None,
            follow: None,
            surface: None,
            review: None,
            _surface_subscriptions: Vec::new(),
            _review_subscriptions: Vec::new(),
            reveal: None,
            activity_scroll: ScrollHandle::new(),
            centre_width: Rc::new(Cell::new(px(0.))),
            tools,
            paged: false,
            ticker: None,
            _subscriptions: subscriptions,
        }
    }

    /// The header's tools: Minimize to a tab on the page, Open as a page in
    /// a tab; then Pop out.
    fn tools_for(paged: bool, cx: &Context<Self>) -> Tools {
        let (page, pop) = (cx.weak_entity(), cx.weak_entity());
        Rc::new([
            Tool {
                id: "watch-page",
                icon: if paged { IconName::Minimize2 } else { IconName::Maximize2 },
                label: if paged { "Minimize to a tab" } else { "Open as a page" },
                run: Box::new(move |window, cx| {
                    let _ = page.update(cx, |this, cx| this.toggle_page(window, cx));
                }),
            },
            Tool {
                id: "watch-pop-out",
                icon: IconName::AppWindow,
                label: "Pop out",
                run: Box::new(move |window, cx| {
                    let _ = pop.update(cx, |this, cx| this.pop_out(window, cx));
                }),
            },
        ])
    }

    /// Whether the view is its run's page (else a tab of the code view).
    pub(crate) fn set_paged(&mut self, paged: bool, cx: &mut Context<Self>) {
        if self.paged != paged {
            self.paged = paged;
            self.tools = Self::tools_for(paged, cx);
            cx.notify();
        }
    }

    /// Minimize the page to a tab, or open the tab as the run's page.
    fn toggle_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.home.is_some() {
            return;
        }
        let (this, paged) = (cx.entity(), self.paged);
        self.with_workspace(window, cx, move |workspace, window, cx| {
            if paged {
                workspace.minimize_watch(this, window, cx);
            } else {
                workspace.page_watch(this, window, cx);
            }
        });
    }

    /// The steer box of `agent` (a worker by name, `None`: the lead), and
    /// what sends its message: to that agent, whichever tab shows when it
    /// is sent.
    fn composer_for(deps: &PaneDeps, session: Option<&Entity<AgentSession>>, agent: Option<Arc<str>>, window: &mut Window, cx: &mut Context<Self>) -> (Entity<Composer>, Subscription) {
        let cwd = session.map_or_else(|| deps.project.read(cx).root().to_path_buf(), |session| session.read(cx).cwd().to_path_buf());
        let agent_name = match (&agent, session) {
            (Some(worker), _) => SharedString::from(worker.to_string()),
            (None, Some(session)) => session.read(cx).title(),
            (None, None) => SharedString::new_static("the agent"),
        };
        let look = SteerBox { lines: 4, scale: 1., framed: true, icon: None };
        let composer = cx.new(|cx| Composer::steer_box(ComposerDeps { cwd, agent_name }, look, window, cx));
        let sends = cx.subscribe_in(&composer, window, move |this, _, event: &ComposerEvent, window, cx| {
            if let ComposerEvent::Submit { text, attachments, .. } = event {
                this.submit(agent.clone(), text.clone(), attachments.clone(), window, cx);
            }
        });
        (composer, sends)
    }

    /// The lead's session watched.
    pub fn session(&self) -> Option<&Entity<AgentSession>> {
        self.session.as_ref()
    }

    /// Show `agent`'s tab: a Flock worker by name, or the lead for `None`.
    /// A worker's transcript loads from the saved session the first time,
    /// when none of it arrived live.
    pub fn select_agent(&mut self, agent: Option<Arc<str>>, window: &mut Window, cx: &mut Context<Self>) {
        if self.shown.is_some() && self.agent == agent {
            return;
        }
        let Some(lead) = self.session.clone() else {
            return;
        };
        let shown = match &agent {
            Some(name) => lead.update(cx, |lead, cx| lead.watch_worker(name, cx)),
            None => lead.clone(),
        };
        // The rows below are the agent's: build them again.
        self.tabs.clear();
        self.active = None;
        self.reads.clear();
        self.activity.clear();
        self.current = None;
        self.task = None;
        self.synced = None;
        self.usage = None;
        self.steering = None;
        self.follow = None;
        // The diff is the shown agent's alone. Its review is not: comments
        // sent from it are followed to their answers without this view.
        self.surface = None;
        self.review = None;
        self._review_subscriptions.clear();
        self._surface_subscriptions.clear();
        if !self.composers.contains_key(&agent) {
            let composer = Self::composer_for(&self.deps, Some(&lead), agent.clone(), window, cx);
            self.composers.insert(agent.clone(), composer);
        }
        self.composer = self.composers[&agent].0.clone();
        self.reveal = None;
        // The lead is observed from the start; a worker while it shows.
        self.shown_subscription = agent
            .is_some()
            .then(|| cx.observe_in(&shown, window, |this, _, window, cx| this.sync(window, cx)));
        let deps = self.deps.clone();
        let transcript = shown.clone();
        self.transcript = Some(cx.new(|cx| AgentPanel::embedded(deps, transcript, window, cx)));
        self.shown = Some(shown);
        self.agent = agent;
        if let Some(ix) = tab_of(&self.agent_tabs(cx), self.agent.as_deref()) {
            self.strip_scroll.scroll_to_item(ix);
        }
        self.sync(window, cx);
        cx.notify();
    }

    /// The strip's tabs, from the lead's subagents.
    fn agent_tabs(&self, cx: &App) -> Vec<AgentTab> {
        let Some(lead) = &self.session else {
            return Vec::new();
        };
        let lead = lead.read(cx);
        let tab = AgentTab {
            agent: None,
            name: SharedString::from(lead.info().name.clone()),
            model: lead.models().0.as_deref().map(|model| SharedString::from(short_model(model))),
            state: if lead.needs_you() { TabState::NeedsYou } else { TabState::of(lead.status()) },
            ix: None,
        };
        let mut tabs = agent_tabs(tab, lead.subagents());
        // A worker asking something waits on you, whatever its status says.
        for tab in &mut tabs {
            if let Some(name) = &tab.agent
                && lead.worker_session(name).is_some_and(|worker| worker.read(cx).approval().is_some())
            {
                tab.state = TabState::NeedsYou;
            }
        }
        tabs
    }

    /// Pop out, for the header.
    pub(crate) fn tools(&self) -> &Tools {
        &self.tools
    }

    /// What a popped-out copy of this view starts from.
    pub fn state(&self) -> WatchState {
        WatchState {
            following: self.following,
            mode: self.mode,
            active: self.active.and_then(|ix| self.tabs.get(ix)).map(|tab| tab.path.clone()),
            agent: self.agent.clone(),
        }
    }

    /// Close the view (the agent keeps working).
    pub(crate) fn remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.home.is_some() {
            // Popped out: the view is the window.
            window.remove_window();
            return;
        }
        let this = cx.entity();
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.remove_panel(this, window, cx));
        });
    }

    /// Run `f` on the workspace, in its window, after this view's update.
    fn with_workspace(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
    ) {
        let workspace = self.deps.workspace.clone();
        match self.home {
            Some(home) => cx.defer(move |cx| {
                let _ = home.update(cx, |_, window, cx| {
                    window.activate_window();
                    let _ = workspace.update(cx, |workspace, cx| f(workspace, window, cx));
                });
            }),
            None => window.defer(cx, move |window, cx| {
                let _ = workspace.update(cx, |workspace, cx| f(workspace, window, cx));
            }),
        }
    }

    fn pop_out(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.home.is_some() {
            return;
        }
        let this = cx.entity();
        self.with_workspace(window, cx, move |workspace, window, cx| workspace.pop_out_watch(this, window, cx));
    }

    fn open_file(&mut self, path: PathBuf, line: u32, window: &mut Window, cx: &mut Context<Self>) {
        self.with_workspace(window, cx, move |workspace, window, cx| {
            workspace.open_file_at(path, line, 0, window, cx)
        });
    }

    /// Stop the lead's turn (a worker can't be stopped on its own).
    fn stop(&mut self, cx: &mut Context<Self>) {
        if self.agent.is_none()
            && let Some(session) = &self.session
        {
            session.update(cx, |session, cx| session.cancel(cx));
        }
    }

    /// Send what `agent`'s composer gave (a worker by name, `None`: the
    /// lead): a steer while a turn runs, else a prompt.
    fn submit(&mut self, agent: Option<Arc<str>>, text: String, attachments: Vec<Attachment>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else {
            self.composer.update(cx, |composer, cx| composer.restore(text, attachments, window, cx));
            return;
        };
        match agent {
            None => session.update(cx, |session, cx| session.steer(text, attachments, cx)),
            // A worker is written to through its lead: on the bus while
            // it runs, else the lead revives it with the message.
            Some(worker) => review::send_to_worker(&session, &worker, text, attachments, review::pass_on_request, cx),
        }
    }

    /// Whether the view goes to the agent's newest edit now: Following,
    /// and nothing of the user's in the diff would be moved out of sight.
    fn follows_now(&self, window: &Window, cx: &App) -> bool {
        let writing = self.review.as_ref().is_some_and(|review| review.read(cx).is_writing(window, cx));
        let selecting = self.surface.as_ref().is_some_and(|surface| surface.read(cx).span().is_some());
        follows(self.following, self.mode == Mode::Diff, writing, selecting)
    }

    fn set_following(&mut self, following: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.following == following {
            return;
        }
        self.following = following;
        if following {
            self.follow_current(window, cx);
        } else {
            self.follow = None;
        }
        cx.notify();
    }

    fn set_mode(&mut self, mode: Mode, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode == mode {
            return;
        }
        self.mode = mode;
        self.follow = None;
        if let Some(ix) = self.active {
            self.prepare_tab(ix, window, cx);
            if self.following {
                self.follow_current(window, cx);
            } else if mode == Mode::Diff {
                self.jump_to_tab(ix, cx);
            }
        }
        cx.notify();
    }

    /// Show tab `ix`. A tab the user picks stops Following.
    fn select_tab(&mut self, ix: usize, by_user: bool, window: &mut Window, cx: &mut Context<Self>) {
        if by_user && self.following {
            self.following = false;
        }
        if self.active != Some(ix) {
            self.active = Some(ix);
            self.follow = None;
        }
        self.prepare_tab(ix, window, cx);
        if by_user && self.mode == Mode::Diff {
            self.jump_to_tab(ix, cx);
        }
        cx.notify();
    }

    /// Diff mode's rows for the shown agent, made the first time they are
    /// shown: its change on the lead's session (a worker's edits arrive
    /// there with their texts), every edit of it, followed live.
    fn ensure_surface(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.surface.is_some() {
            return;
        }
        let Some(lead) = self.session.clone() else {
            return;
        };
        let who = match &self.agent {
            Some(name) => Who::Worker(name.clone()),
            None => Who::Lead,
        };
        let set = cx.new(|cx| ChangeSet::agent(lead.clone(), who.clone(), Span::Session, cx));
        let root = self.deps.project.read(cx).root().to_path_buf();
        let lookups = Lookups { root: root.clone(), workspace: self.deps.workspace.clone() };
        // The agent by its name ("Flock"), as its thread cards have it.
        let asked = self.agent.as_deref().map_or_else(|| SharedString::from(lead.read(cx).info().name.to_string()), |worker| SharedString::from(worker.to_owned()));
        let surface = cx.new(|cx| {
            let mut surface = DiffSurface::new(set.clone(), cx);
            surface.set_lookups(Some(lookups), cx);
            surface.set_asks(Some(asked), cx);
            surface
        });
        // The change's review, where the Changes view keeps it: a thread
        // written here is there, and the other way round.
        let store = review::agent_store(&lead, &who, cx);
        let threads = cx.new(|cx| ReviewThreads::new(set.clone(), &surface, Some(store), root, cx));
        let slots = threads.read(cx).host_slots(threads.downgrade());
        surface.update(cx, |surface, cx| surface.set_host(Some(slots), cx));
        self._review_subscriptions = vec![
            cx.observe(&threads, |_, _, cx| cx.notify()),
            cx.subscribe_in(&threads, window, |this, _, event: &ReviewEvent, window, cx| match event.clone() {
                ReviewEvent::Notice(text) => crate::workspace::notify(window, cx, NoticeLevel::Info, text),
                ReviewEvent::Watch(session) => this.with_workspace(window, cx, move |workspace, window, cx| workspace.open_session(session, window, cx)),
            }),
        ];
        self._surface_subscriptions = vec![
            cx.subscribe_in(&surface, window, Self::on_surface),
            cx.subscribe_in(&set, window, |this, _, _: &ChangeSetEvent, window, cx| {
                if this.follows_now(window, cx) {
                    this.reveal_pending(cx);
                } else {
                    this.reveal = None;
                }
            }),
            // A file edited in the diff is looked at again when another
            // program may have written it.
            cx.subscribe(&self.deps.project, |this, _, event: &ProjectEvent, cx| {
                if matches!(event, ProjectEvent::GitChanged | ProjectEvent::Tick)
                    && let Some(surface) = &this.surface
                    && surface.read(cx).editing_file().is_some()
                {
                    surface.update(cx, |surface, cx| surface.check_edited_file(cx));
                }
            }),
        ];
        self.surface = Some(surface);
        self.review = Some(threads);
    }

    fn on_surface(&mut self, _: &Entity<DiffSurface>, event: &SurfaceEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event.clone() {
            SurfaceEvent::Open { path, line, column } => {
                self.with_workspace(window, cx, move |workspace, window, cx| workspace.open_file_at(path, line, column, window, cx))
            }
            SurfaceEvent::Notice(text) => crate::workspace::notify(window, cx, NoticeLevel::Info, text),
            // What a save in a file pane runs.
            SurfaceEvent::Saved { path, asked } => {
                self.deps.project.update(cx, |project, cx| project.refresh_git(cx));
                if asked {
                    let root = self.deps.project.read(cx).root().to_path_buf();
                    super::build::file_saved(root, cx);
                    super::tests::file_saved(&path, cx);
                }
            }
            SurfaceEvent::InView => self.tab_in_view(cx),
            SurfaceEvent::Comment { file, side, lines } => {
                if let Some(review) = self.review.clone() {
                    review.update(cx, |review, cx| review.comment_on(file, side, lines, window, cx));
                }
            }
            SurfaceEvent::Ask { file, side, lines } => self.ask_about(file, side, lines, window, cx),
            SurfaceEvent::State | SurfaceEvent::Reveal(_) | SurfaceEvent::Selection => {}
        }
    }

    /// Ask the shown agent about `lines` of `side` of `file`: they go into
    /// its composer as a chip, with their file and numbers, and the
    /// composer takes the keys for the question.
    fn ask_about(&mut self, file: FileId, side: Side, lines: Range<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(set) = self.surface.as_ref().map(|surface| surface.read(cx).change_set().clone()) else {
            return;
        };
        let quote = {
            let set = set.read(cx);
            let (Some(changed), Some(texts)) = (set.file(file), set.texts(file)) else {
                return;
            };
            let path = match side {
                Side::Old => changed.old_display.as_ref().unwrap_or(&changed.display),
                Side::New => &changed.display,
            };
            quote_of(path, texts, side, lines, language_for(Path::new(&**path)))
        };
        match quote {
            Some(quote) => self.composer.update(cx, |composer, cx| composer.attach_lines(quote, window, cx)),
            None => crate::workspace::notify(window, cx, NoticeLevel::Info, "These lines are not text the agent can be asked about."),
        }
    }

    /// The change set's file that is `path`.
    fn file_of(&self, path: &Path, cx: &App) -> Option<crate::changes::ChangeFile> {
        let surface = self.surface.as_ref()?.read(cx);
        let set = surface.change_set().read(cx);
        set.files()
            .iter()
            .find(|file| [&file.new_path, &file.old_path].into_iter().flatten().any(|at| same_file(at, path)))
            .cloned()
    }

    /// Scroll the diff to tab `ix`'s file.
    fn jump_to_tab(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(path) = self.tabs.get(ix).map(|tab| tab.path.clone()) else {
            return;
        };
        if let (Some(file), Some(surface)) = (self.file_of(&path, cx), self.surface.clone()) {
            self.reveal = None;
            surface.update(cx, |surface, cx| surface.jump_to_file(file.id, cx));
        }
    }

    /// Open the diff to the line asked for, once its file is in the change.
    fn reveal_pending(&mut self, cx: &mut Context<Self>) {
        let (Some((path, line)), Some(surface)) = (self.reveal.clone(), self.surface.clone()) else {
            return;
        };
        let Some(file) = self.file_of(&path, cx) else {
            return;
        };
        self.reveal = None;
        surface.update(cx, |surface, cx| {
            // A deleted file has no new side to open to.
            if file.new_path.is_some() {
                surface.reveal_line(file.id, Side::New, line.saturating_sub(1) as usize, cx);
            } else {
                surface.jump_to_file(file.id, cx);
            }
        });
    }

    /// The tab follows the file at the top of the diff's scroll.
    fn tab_in_view(&mut self, cx: &mut Context<Self>) {
        let Some(surface) = &self.surface else {
            return;
        };
        let surface = surface.read(cx);
        let (Some(top), _) = surface.in_view_places() else {
            return;
        };
        let Some(file) = surface.change_set().read(cx).files().get(top) else {
            return;
        };
        let ix = self
            .tabs
            .iter()
            .position(|tab| [&file.new_path, &file.old_path].into_iter().flatten().any(|at| same_file(at, &tab.path)));
        if ix.is_some() && ix != self.active {
            self.active = ix;
            cx.notify();
        }
    }

    /// Bring the rows in line with the shown agent's work, when it changed.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.shown.clone() else {
            return;
        };
        // The composer writes to the agent shown.
        if let Some(lead) = self.session.clone() {
            let working = lead.read(cx).is_working();
            if self.steering != Some(working) {
                self.steering = Some(working);
                let placeholder = composer_placeholder(&lead.read(cx).title(), self.agent.as_deref(), working);
                self.composer.update(cx, |composer, cx| {
                    composer.set_placeholder(placeholder, window, cx);
                    composer.set_busy(working, cx);
                });
            }
        }
        self.sync_ticker(cx);
        let revision = session.read(cx).work().revision();
        if self.synced == Some(revision) {
            return;
        }
        self.synced = Some(revision);

        let project = self.deps.project.clone();
        let (current_changed, activity_grew) = {
            let session = session.read(cx);
            let work = session.work();
            let project = project.read(cx);

            // Tabs follow the changed files, in the order first touched.
            let active_path = self.active.and_then(|ix| self.tabs.get(ix)).map(|tab| tab.path.clone());
            let mut tabs = Vec::with_capacity(work.files().len());
            for file in work.files() {
                let mut tab = match self.tabs.iter().position(|tab| tab.path == file.path) {
                    Some(ix) => self.tabs.swap_remove(ix),
                    None => new_tab(file, project),
                };
                update_tab(&mut tab, file);
                tabs.push(tab);
            }
            self.tabs = tabs;
            self.active = active_path
                .and_then(|path| self.tabs.iter().position(|tab| tab.path == path))
                .or_else(|| (!self.tabs.is_empty()).then_some(0));

            let changed = |path: &Path| work.files().iter().any(|file| file.path == path);
            self.reads = work
                .reads()
                .iter()
                .filter(|read| !changed(&read.path))
                .map(|read| {
                    let (name, dir) = name_and_dir(&read.path, project);
                    ReadRow {
                        path: read.path.clone(),
                        name,
                        dir,
                    }
                })
                .collect();

            let grew = work.activity().len() > self.activity.len();
            let now = SystemTime::now();
            let running = session.is_working();
            self.activity = work
                .activity()
                .iter()
                .map(|row| ActivityRow {
                    kind: row.kind,
                    title: row.title.clone(),
                    detail: row.detail.clone(),
                    status: row.status,
                    time: row.time,
                    path: row.path.clone(),
                    ago: row_time(running, now, row.time),
                })
                .collect();
            self.task = work
                .activity()
                .iter()
                .find(|row| row.kind == ActivityKind::Message)
                .map(|row| row.title.clone());

            let (added, removed) = work.totals();
            self.changed_label = files_label(work.files().len());
            self.totals_label = format!("+{added} \u{2212}{removed}").into();
            self.read_label = files_label(self.reads.len());

            let current = work.current().cloned();
            let changed_current = current != self.current;
            self.current = current;
            (changed_current, grew)
        };

        if activity_grew {
            let max = self.activity_scroll.max_offset().y;
            let at_bottom = -self.activity_scroll.offset().y >= max - px(8.);
            if at_bottom {
                self.activity_scroll.scroll_to_bottom();
            }
        }

        let follows = self.follows_now(window, cx);
        if follows
            && let Some(current) = &self.current
            && let Some(ix) = self.tabs.iter().position(|tab| tab.path == current.path)
        {
            self.select_tab(ix, false, window, cx);
        } else if let Some(ix) = self.active {
            self.prepare_tab(ix, window, cx);
        }
        if follows && current_changed {
            self.follow_current(window, cx);
        }
        cx.notify();
    }

    /// Whether the shown agent works, so its clock moves.
    fn clock_runs(&self, cx: &App) -> bool {
        self.shown.as_ref().is_some_and(|session| session.read(cx).is_working())
    }

    /// Tick while the shown agent works; stop once it doesn't, so a view of an
    /// idle or finished agent draws nothing at rest.
    fn sync_ticker(&mut self, cx: &mut Context<Self>) {
        if !self.clock_runs(cx) {
            self.ticker = None;
            return;
        }
        if self.ticker.is_some() {
            return;
        }
        self.ticker = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let Ok(runs) = this.update(cx, |this, cx| {
                    cx.notify();
                    this.clock_runs(cx)
                }) else {
                    return;
                };
                if !runs {
                    let _ = this.update(cx, |this, _| this.ticker = None);
                    return;
                }
            }
        }));
    }

    /// Diff mode: make the rows. File mode: build or refresh tab `ix`'s
    /// gutter marks and editor, and read the file from disk when it
    /// changed.
    fn prepare_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.shown.clone() else {
            return;
        };
        if self.mode == Mode::Diff {
            self.ensure_surface(window, cx);
            return;
        }
        let t = tokens(cx);
        let Some(tab) = self.tabs.get_mut(ix) else {
            return;
        };
        if tab.marks_revision != Some(tab.revision) {
            let session = session.read(cx);
            tab.marks = session
                .work()
                .files()
                .iter()
                .find(|file| file.path == tab.path)
                .and_then(|file| session.file_diff(file))
                .map(|(old, new)| FileMarks::new(old, new))
                .unwrap_or_default();
            tab.marks_revision = Some(tab.revision);
            if let Some(view) = &tab.file {
                decorate_file(view, &tab.marks, tab.offset, &t, cx);
            }
        }
        if tab.file.is_none() {
            let text = match &tab.disk {
                Some((_, Ok(content))) => content.to_string(),
                _ => String::new(),
            };
            let view = CodeView::new(&tab.path, text, window, cx);
            decorate_file(&view, &tab.marks, tab.offset, &t, cx);
            tab.file = Some(view);
        }
        if tab.disk.as_ref().is_none_or(|(revision, _)| *revision != tab.revision) && tab.load.is_none() {
            self.load_file(ix, window, cx);
        }
    }

    /// Read tab `ix`'s file in the background; then show it, with the
    /// agent's lines marked where its edit sits in the file.
    fn load_file(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get_mut(ix) else {
            return;
        };
        let path = tab.path.clone();
        let revision = tab.revision;
        let read = cx.background_executor().spawn({
            let path = path.clone();
            async move { read_text(&path).map(|(text, _)| Arc::<str>::from(text)) }
        });
        tab.load = Some(cx.spawn_in(window, async move |this, cx| {
            let result = read.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let t = tokens(cx);
                let Some(ix) = this.tabs.iter().position(|tab| tab.path == path) else {
                    return;
                };
                let tab = &mut this.tabs[ix];
                tab.load = None;
                // The marks may be behind the file; placing them waits.
                let new_text = this
                    .shown
                    .as_ref()
                    .and_then(|session| {
                        let session = session.read(cx);
                        let file = session.work().files().iter().find(|file| file.path == tab.path)?;
                        session.file_diff(file).map(|(_, new)| new.to_owned())
                    })
                    .unwrap_or_default();
                tab.offset = match &result {
                    Ok(content) => locate(content, &new_text),
                    Err(_) => None,
                };
                if let Some(view) = &tab.file {
                    match &result {
                        Ok(content) => view.set_text(content, window, cx),
                        Err(_) => view.set_text("", window, cx),
                    }
                    decorate_file(view, &tab.marks, tab.offset, &t, cx);
                }
                tab.disk = Some((revision, result));
                // The file changed again while it was read.
                if tab.revision != revision && this.active == Some(ix) {
                    this.load_file(ix, window, cx);
                }
                if this.following && this.active == Some(ix) {
                    this.follow_current(window, cx);
                }
                cx.notify();
            });
        }));
    }

    /// The editor row of the agent's caret in the active tab's file view,
    /// and the editor, when the agent is editing that tab's file.
    fn caret(&self) -> Option<(Entity<EditorState>, u32)> {
        if self.mode != Mode::File {
            return None;
        }
        let current = self.current.as_ref()?;
        let tab = self.tabs.get(self.active?)?;
        if tab.path != current.path {
            return None;
        }
        let line = current.line.or(tab.line)?;
        let offset = tab.offset.unwrap_or(0);
        Some((tab.file.as_ref()?.editor.clone(), line.saturating_sub(1) + offset))
    }

    /// Go to the agent's caret: open the diff to its line, or spring the
    /// file's editor there.
    fn follow_current(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.mode == Mode::Diff {
            let line = self.current.as_ref().and_then(|current| {
                let tab = self.tabs.iter().find(|tab| tab.path == current.path);
                Some((current.path.clone(), current.line.or(tab?.line)?))
            });
            if let Some(line) = line {
                self.reveal = Some(line);
                self.reveal_pending(cx);
            }
            return;
        }
        let Some((editor, row)) = self.caret() else {
            return;
        };
        if self
            .follow
            .as_ref()
            .is_some_and(|follow| follow.row == row && follow.editor.entity_id() == editor.entity_id())
        {
            return;
        }
        let position = -f32::from(editor.read(cx).scroll_offset().y);
        let velocity = self
            .follow
            .as_ref()
            .filter(|follow| follow.editor.entity_id() == editor.entity_id())
            .map_or(0., |follow| follow.state.velocity);
        self.follow = Some(FollowScroll {
            editor: editor.downgrade(),
            row,
            state: SpringState { position, velocity },
            last: Instant::now(),
        });
        cx.notify();
    }

    /// Advance the follow spring one frame.
    fn step_follow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(follow) = &mut self.follow else {
            return;
        };
        let Some(editor) = follow.editor.upgrade() else {
            self.follow = None;
            return;
        };
        let fallback = tokens(cx).editor_line_height;
        let (line_height, viewport, offset) = {
            let editor = editor.read(cx);
            (
                editor.line_height().unwrap_or(fallback),
                editor.input_bounds().size.height,
                editor.scroll_offset(),
            )
        };
        if viewport <= px(0.) {
            // Not laid out yet.
            window.request_animation_frame();
            return;
        }
        let target = (follow.row as f32 * f32::from(line_height) - f32::from(viewport) * FOLLOW_AT).max(0.);
        let spring = motion::spring_move();
        let jump = motion::duration(SELECT_EASE, cx).is_zero();
        let now = Instant::now();
        let dt = now.duration_since(follow.last).as_secs_f32().min(0.05);
        follow.last = now;
        follow.state = if jump {
            SpringState {
                position: target,
                velocity: 0.,
            }
        } else {
            spring.step(follow.state, target, dt)
        };
        let settled = jump || spring.is_settled(follow.state, target, 0.5);
        let y = if settled { target } else { follow.state.position };
        editor.update(cx, |editor, cx| editor.set_scroll_offset(point(offset.x, px(-y)), cx));
        if settled {
            // Keep the target so a repeat of the same caret doesn't restart.
            follow.state.velocity = 0.;
            follow.state.position = target;
            self.follow = None;
        } else {
            window.request_animation_frame();
        }
    }

    fn render_left(&mut self, framed: bool, session: &Entity<AgentSession>, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let now = Instant::now();
        // A worker: its logo, what it runs and who started it.
        let worker = self.agent.as_ref().and_then(|name| {
            let lead = self.session.as_ref()?.read(cx);
            let agent = lead.subagents().iter().find(|agent| agent.name == **name)?;
            let kind = agent
                .model
                .as_deref()
                .map(short_model)
                .or_else(|| agent.agent.as_deref().map(str::to_string))
                .unwrap_or_else(|| "worker".to_string());
            let by = agent.parent.as_deref().map_or_else(|| lead.info().name.to_string(), str::to_string);
            Some((worker_logo(lead.info(), agent, px(34.), &t), format!("{kind} · by {by}")))
        });
        let (header, usage_key, context, working) = {
            let session = session.read(cx);
            let info = session.info();
            let usage = session.usage();
            let cost = usage.cost_usd.unwrap_or(0.);
            // An idle agent's time stands at its last activity.
            let end = if session.is_working() { now } else { session.last_activity() };
            let elapsed = end.saturating_duration_since(session.started_at());
            let tokens = total_tokens(usage);
            let key = ((cost * 100.).round() as i64, elapsed.as_secs(), tokens);
            let (logo, by) = match worker {
                Some(worker) => worker,
                None => (agent_logo(info, px(34.), &t), format!("{} · by you", info.name)),
            };
            let header = h_flex()
                .w_full()
                .gap(px(10.))
                .child(logo)
                .child(
                    v_flex()
                        .min_w_0()
                        .gap(px(2.))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(14.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.text)
                                .child(session.title()),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_size(px(11.5))
                                .text_color(t.text_muted)
                                .child(SharedString::from(by)),
                        ),
                )
                .child(div().flex_1())
                .child(status_pill(activity_label(session), session_color(session, &t), &t));
            (header, key, usage.context_used, session.is_working())
        };
        if self.usage.as_ref().is_none_or(|(key, ..)| *key != usage_key) {
            let (cents, secs, tokens) = usage_key;
            self.usage = Some((
                usage_key,
                format_cost(cents as f64 / 100.),
                format_elapsed(Duration::from_secs(secs)),
                format!("{} tok", format_tokens(tokens)).into(),
            ));
        }
        let (_, cost, elapsed, tokens_label) = self.usage.clone().unwrap_or_default();

        let usage = h_flex()
            .w_full()
            .gap(px(10.))
            .font_family(t.mono_font.clone())
            .text_size(px(12.))
            .child(div().text_color(t.text).child(cost))
            .child(div().text_color(t.text_muted).child(elapsed))
            .child(div().text_color(t.text_muted).child(tokens_label))
            .child(div().flex_1())
            .child(context_bar(("watch-ctx", cx.entity_id().as_u64() as usize), context, 54., &t));

        let section = |label: &'static str, count: SharedString, totals: Option<SharedString>| {
            h_flex()
                .w_full()
                .gap(px(6.))
                .text_size(px(11.5))
                .child(div().font_weight(FontWeight::MEDIUM).text_color(t.text_muted).child(label))
                .child(div().text_color(t.line_number).child(count))
                .child(div().flex_1())
                .children(totals.map(|totals| {
                    div()
                        .font_family(t.mono_font.clone())
                        .text_color(t.text_muted)
                        .child(totals)
                }))
        };

        let live = self.current.as_ref().map(|current| current.path.clone());
        let active = self.active;
        let mut changed = v_flex().w_full().gap(px(2.));
        for (ix, tab) in self.tabs.iter().enumerate() {
            let selected = active == Some(ix);
            let (letter, color) = change_tile(tab.change, &t);
            let is_live = working && live.as_ref() == Some(&tab.path);
            let path = tab.path.clone();
            let line = tab.line.unwrap_or(0);
            changed = changed.child(
                file_row(("watch-changed", ix), letter, color, &tab.path, tab.name.clone(), tab.dir.clone(), selected, &t)
                    .when(is_live, |row| {
                        row.child(div().flex_none().size(px(6.)).rounded_full().bg(t.accent))
                    })
                    .child(
                        h_flex()
                            .flex_none()
                            .gap(px(6.))
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.5))
                            .child(div().text_color(t.git_added).child(tab.added.clone()))
                            .child(div().text_color(t.git_deleted).child(tab.removed.clone())),
                    )
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        if event.click_count() >= 2 {
                            this.open_file(path.clone(), line, window, cx);
                        } else {
                            this.select_tab(ix, true, window, cx);
                        }
                    })),
            );
        }
        let mut read = v_flex().w_full().gap(px(2.));
        for (ix, row) in self.reads.iter().enumerate() {
            let path = row.path.clone();
            read = read.child(
                file_row(("watch-read", ix), "R", t.text_muted, &row.path, row.name.clone(), row.dir.clone(), false, &t)
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.open_file(path.clone(), 0, window, cx)
                    })),
            );
        }

        let following = self.following;
        let hover_bg = t.hover_bg;
        let follow_bg = if following { t.accent_tint } else { t.panel_bg };
        let follow_fg = if following { t.accent } else { t.text_secondary };
        let follow = h_flex()
            .id("watch-following")
            .flex_none()
            .gap(px(6.))
            .px(px(10.))
            .py(px(6.))
            .rounded(px(9.))
            .bg(follow_bg)
            .border_1()
            .border_color(if following { t.accent_tint } else { t.border_strong })
            .cursor_pointer()
            .hover(move |style| style.bg(if following { follow_bg.opacity(0.8) } else { hover_bg }))
            .child(Icon::new(if following { IconName::Eye } else { IconName::EyeOff }).size(px(14.)).text_color(follow_fg))
            .child(
                div()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(follow_fg)
                    .child("Following"),
            )
            .managed_tooltip(move |window, cx| {
                Tooltip::new(if following {
                    "Stop following the agent's edits"
                } else {
                    "Follow the agent's edits"
                })
                .build(window, cx)
            })
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.set_following(!following, window, cx)));
        let pop_out = (!framed).then(|| {
            h_flex()
                .id("watch-pop-out")
                .flex_none()
                .gap(px(6.))
                .px(px(10.))
                .py(px(6.))
                .rounded(px(9.))
                .border_1()
                .border_color(t.border_strong)
                .cursor_pointer()
                .hover(move |style| style.bg(hover_bg))
                .child(Icon::new(IconName::AppWindow).size(px(14.)).text_color(t.text_secondary))
                .child(div().text_size(px(12.5)).text_color(t.text_secondary).child("Pop out"))
                .managed_tooltip(|window, cx| Tooltip::new("Watch in a window of its own").build(window, cx))
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.pop_out(window, cx)))
        });
        let name = session.read(cx).title();
        // Stop ends the lead's turn; workers have no stop of their own.
        let stop = self.agent.is_none().then(|| {
            div()
                .id("watch-stop")
                .flex_none()
                .size(px(26.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(7.))
                .child(Icon::new(IconName::Square).size(px(15.)).text_color(t.text_muted))
                .map(|stop| {
                    if working {
                        stop.cursor_pointer()
                            .hover(move |style| style.bg(hover_bg))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.stop(cx)))
                    } else {
                        stop.opacity(0.45)
                    }
                })
                .managed_tooltip(move |window, cx| Tooltip::new(format!("Stop {name}")).build(window, cx))
        });

        let task = self.task.clone();
        let has_reads = !self.reads.is_empty();
        column(framed, &t)
            .w(LEFT_WIDTH)
            .flex_shrink_1()
            .min_w(LEFT_MIN)
            .gap(px(14.))
            .pt(px(14.))
            .px(px(12.))
            .pb(px(12.))
            .child(header)
            .children(task.map(|task| {
                div()
                    .w_full()
                    .text_size(px(12.5))
                    .text_color(t.text_secondary)
                    .line_clamp(3)
                    .child(task)
            }))
            .child(usage)
            .child(div().w_full().h(px(1.)).flex_none().bg(t.border))
            .child(
                v_flex()
                    .id("watch-files")
                    .w_full()
                    .flex_1()
                    .min_h_0()
                    .gap(px(14.))
                    .overflow_y_scroll()
                    .child(section("Changed", self.changed_label.clone(), Some(self.totals_label.clone())))
                    .child(changed)
                    .when(has_reads, |files| {
                        files
                            .child(section("Read", self.read_label.clone(), None))
                            .child(read)
                    }),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap(px(8.))
                    .child(follow)
                    .children(pop_out)
                    .child(div().flex_1())
                    .children(stop),
            )
            .into_any_element()
    }

    fn render_centre(&mut self, framed: bool, session: &Entity<AgentSession>, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let (name, working) = {
            let session = session.read(cx);
            (session.title(), session.is_working())
        };
        let active = self.active;
        // Measured at the last layout: the controls keep their labels only
        // while the centre has room for them beside the file tabs.
        let narrow = is_narrow(self.centre_width.get());

        let tabs = h_flex()
            .id("watch-tabs")
            .h_full()
            .min_w_0()
            .flex_1()
            .gap(px(10.))
            .overflow_x_scroll()
            .children(self.tabs.iter().enumerate().map(|(ix, tab)| {
                let selected = active == Some(ix);
                h_flex()
                    .id(("watch-tab", ix))
                    .flex_none()
                    .h_full()
                    .gap(px(7.))
                    .px(px(4.))
                    .cursor_pointer()
                    .child(
                        Icon::new(IconName::FileCode)
                            .size(px(14.))
                            .text_color(if selected { t.accent } else { t.text_muted }),
                    )
                    .child(
                        div()
                            .whitespace_nowrap()
                            .text_size(px(12.5))
                            .when(selected, |name| name.font_weight(FontWeight::MEDIUM))
                            .text_color(if selected { t.text } else { t.text_muted })
                            .child(tab.name.clone()),
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.select_tab(ix, true, window, cx)))
            }));

        let live = working.then(|| {
            let following = self.following.then(|| SharedString::from(format!("Live · following {name}")));
            let tip = following.clone().filter(|_| narrow);
            h_flex()
                .id("watch-live")
                .flex_none()
                .gap(px(6.))
                .px(px(8.))
                .py(px(2.))
                .rounded(px(20.))
                .bg(t.accent_tint)
                .child(div().size(px(6.)).rounded_full().bg(t.accent))
                .child(
                    div()
                        .whitespace_nowrap()
                        .text_size(px(11.5))
                        .text_color(t.accent)
                        .child(following.filter(|_| !narrow).unwrap_or(SharedString::new_static("Live"))),
                )
                .when_some(tip, |live, tip| live.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx)))
        });

        let mode = self.mode;
        let shown = ease(
            ease_id("watch-mode", cx.entity_id().as_u64()),
            if mode == Mode::Diff { 0. } else { 1. },
            SELECT_EASE,
            window,
            cx,
        );
        let this = cx.weak_entity();
        let segment = |id: &'static str, icon: IconName, label: &'static str, on: f32, value: Mode| {
            let this = this.clone();
            h_flex()
                .id(id)
                .px(px(if narrow { 6. } else { 9. }))
                .py(px(3.))
                .rounded(px(6.))
                .cursor_pointer()
                .bg(t.panel_bg.opacity(on))
                .text_color(mix(t.text_muted, t.text, on))
                .when(on > 0.5, |segment| segment.shadow_sm().font_weight(FontWeight::MEDIUM))
                .hover(|style| style.text_color(t.text))
                .map(|segment| {
                    if narrow {
                        segment
                            .child(Icon::new(icon).size(px(14.)))
                            .tooltip(move |window, cx| Tooltip::new(label).build(window, cx))
                    } else {
                        segment.child(label)
                    }
                })
                .on_click(move |_, window, cx| {
                    let _ = this.update(cx, |this, cx| this.set_mode(value, window, cx));
                })
        };
        let segments = h_flex()
            .flex_none()
            .p(px(2.))
            .rounded(px(8.))
            .bg(t.raised_bg)
            .text_size(px(12.))
            .child(segment("watch-mode-diff", IconName::FileDiff, "Diff", 1. - shown, Mode::Diff))
            .child(segment("watch-mode-file", IconName::FileCode, "File", shown, Mode::File));

        let tab = active.and_then(|ix| self.tabs.get(ix));
        let menu_target = tab.map(|tab| (tab.path.clone(), tab.line.unwrap_or(0)));
        let weak = cx.weak_entity();
        let more = Button::new("watch-more")
            .ghost()
            .rounded(px(7.))
            .w(px(26.))
            .h(px(26.))
            .p_0()
            .child(Icon::new(IconName::Ellipsis).size(px(15.)).text_color(t.text_muted))
            .dropdown_menu(move |menu, _, _| {
                let Some((path, line)) = menu_target.clone() else {
                    return menu.label("No file yet");
                };
                let open = path.clone();
                let weak = weak.clone();
                menu.item(
                    PopupMenuItem::new("Open in editor")
                        .icon(IconName::FileCode)
                        .on_click(move |_, window, cx| {
                            let open = open.clone();
                            let _ = weak.update(cx, |this, cx| this.open_file(open, line, window, cx));
                        }),
                )
                .item(
                    PopupMenuItem::new("Copy path")
                        .icon(IconName::Link)
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(path.to_string_lossy().into_owned()))
                        }),
                )
            })
            .anchor(Anchor::TopRight);

        let header = h_flex()
            .flex_none()
            .w_full()
            .h(px(40.))
            .pl(px(12.))
            .pr(px(8.))
            .gap(px(10.))
            .overflow_hidden()
            .child(tabs)
            .children(live)
            .child(segments)
            .child(more);

        let body = match tab {
            None => empty_state(
                IconName::FileCode,
                if working {
                    "No changes yet. Files the agent edits open here."
                } else {
                    "The agent changed no files."
                },
                &t,
            ),
            // Every changed file in one scroll, under their own headers.
            Some(_) if mode == Mode::Diff => match &self.surface {
                // The diff, and under it the review of the change: its
                // keys work anywhere over the two.
                Some(surface) => {
                    let diff = v_flex().flex_1().min_h_0().w_full().child(div().flex_1().min_h_0().w_full().child(surface.clone()));
                    match self.review.clone() {
                        Some(threads) => ReviewThreads::keys(&threads, diff)
                            .on_action({
                                let threads = threads.clone();
                                move |_: &review::CommentHere, window, cx| threads.update(cx, |threads, cx| threads.comment_here(window, cx))
                            })
                            .child(threads.update(cx, |threads, cx| threads.bar(is_narrow(self.centre_width.get()), cx)))
                            .into_any_element(),
                        None => diff.into_any_element(),
                    }
                }
                None => empty_state(IconName::FileDiff, "Loading…", &t),
            },
            Some(tab) => {
                let last = tab.crumbs.len().saturating_sub(1);
                let crumbs = h_flex()
                    .flex_none()
                    .w_full()
                    .h(px(28.))
                    .px(px(16.))
                    .gap(px(6.))
                    .overflow_hidden()
                    .text_size(px(12.))
                    .text_color(t.text_muted)
                    .children(tab.crumbs.iter().enumerate().map(|(ix, part)| {
                        h_flex()
                            .flex_none()
                            .gap(px(6.))
                            .when(ix > 0, |crumb| {
                                crumb.child(Icon::new(IconName::ChevronRight).size(px(12.)).text_color(t.line_number))
                            })
                            .child(
                                div()
                                    .when(ix == last, |crumb| crumb.text_color(t.text_secondary))
                                    .child(part.clone()),
                            )
                    }))
                    .child(div().flex_1())
                    .child(
                        div()
                            .flex_none()
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.5))
                            .child(tab.counts.clone()),
                    );
                let code = match &tab.file {
                    Some(_) if matches!(tab.disk, Some((_, Err(_)))) => {
                        let reason = match &tab.disk {
                            Some((_, Err(reason))) => reason.clone(),
                            _ => SharedString::default(),
                        };
                        empty_state(IconName::FileX, reason, &t)
                    }
                    Some(view) => {
                        let caret = self.caret();
                        let editor = view.editor.clone();
                        div()
                            .relative()
                            .size_full()
                            .overflow_hidden()
                            .pl(px(2.))
                            .py(px(4.))
                            .child(
                                Editor::new(&editor)
                                    .bordered(false)
                                    .readonly(true)
                                    .xsmall()
                                    .line_height(t.editor_line_height)
                                    .h_full(),
                            )
                            .children(caret.map(|(editor, row)| agent_caret(editor, row, name.clone(), &t)))
                            .into_any_element()
                    }
                    None => empty_state(IconName::FileCode, "Loading…", &t),
                };
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(crumbs)
                    .child(div().flex_1().min_h_0().w_full().child(code))
                    .into_any_element()
            }
        };

        // Its width, for the header's labels: a layout that crosses
        // [`CENTRE_LABELLED`] draws the header again (once, not every frame).
        let (measured, view) = (self.centre_width.clone(), cx.entity_id());
        let measure = canvas(
            move |bounds, _, cx| {
                let width = bounds.size.width;
                if is_narrow(measured.replace(width)) != is_narrow(width) {
                    cx.notify(view);
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full();
        let mut centre = v_flex()
            .relative()
            .flex_1()
            .min_w(CENTRE_MIN)
            .h_full()
            .child(measure)
            .child(header)
            .child(body);
        if framed {
            let focused = window.is_window_active();
            let width = if focused { t.pane_focus_border } else { px(1.) };
            centre.style().border_widths = EdgesRefinement {
                top: Some(width.into()),
                right: Some(width.into()),
                bottom: Some(width.into()),
                left: Some(width.into()),
            };
            centre = centre
                .rounded(t.radius_pane)
                .bg(t.panel_bg)
                .border_color(if focused { t.accent_border } else { t.border })
                .when(focused, |centre| centre.shadow(vec![t.pane_focus_shadow.clone()]))
                .overflow_hidden();
        }
        centre.into_any_element()
    }

    fn render_right(
        &mut self,
        framed: bool,
        session: &Entity<AgentSession>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let (name, working, empty, approval) = {
            let session = session.read(cx);
            (session.title(), session.is_working(), session.items().is_empty(), session.approval().cloned())
        };
        let right = self.right;
        let now = SystemTime::now();
        for row in &mut self.activity {
            let secs = working.then(|| now.duration_since(row.time).unwrap_or_default().as_secs());
            if row.ago.0 != secs {
                row.ago = row_time(working, now, row.time);
            }
        }

        let filter = self.filter;
        let weak = cx.weak_entity();
        let filter_button = Button::new("watch-filter")
            .ghost()
            .rounded(px(7.))
            .w(px(26.))
            .h(px(26.))
            .p_0()
            .child(
                Icon::new(IconName::ListFilter)
                    .size(px(15.))
                    .text_color(if filter == Filter::All { t.text_muted } else { t.accent }),
            )
            .dropdown_menu(move |mut menu, _, _| {
                for option in Filter::ALL {
                    let weak = weak.clone();
                    menu = menu.item(
                        PopupMenuItem::new(option.label())
                            .checked(option == filter)
                            .on_click(move |_, _, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.filter = option;
                                    cx.notify();
                                });
                            }),
                    );
                }
                menu
            })
            .anchor(Anchor::TopRight);

        let shown = ease(
            ease_id("watch-right", cx.entity_id().as_u64()),
            if right == Right::Transcript { 0. } else { 1. },
            SELECT_EASE,
            window,
            cx,
        );
        let this = cx.weak_entity();
        let segment = |id: &'static str, label: &'static str, on: f32, value: Right| {
            let this = this.clone();
            div()
                .id(id)
                .px(px(9.))
                .py(px(3.))
                .rounded(px(6.))
                .cursor_pointer()
                .bg(t.panel_bg.opacity(on))
                .text_color(mix(t.text_muted, t.text, on))
                .when(on > 0.5, |segment| segment.shadow_sm().font_weight(FontWeight::MEDIUM))
                .hover(|style| style.text_color(t.text))
                .child(label)
                .on_click(move |_, _, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.right = value;
                        cx.notify();
                    });
                })
        };
        let segments = h_flex()
            .flex_none()
            .p(px(2.))
            .rounded(px(8.))
            .bg(t.raised_bg)
            .text_size(px(12.))
            .child(segment("watch-right-transcript", "Transcript", 1. - shown, Right::Transcript))
            .child(segment("watch-right-activity", "Activity", shown, Right::Activity));
        let header = h_flex()
            .flex_none()
            .w_full()
            .h(px(40.))
            .gap(px(8.))
            .child(segments)
            .when(working, |header| {
                header.child(div().text_size(px(12.)).text_color(t.text_muted).child("live"))
            })
            .child(div().flex_1())
            .when(right == Right::Activity, |header| header.child(filter_button));

        let mut rows = v_flex()
            .id("watch-activity")
            .w_full()
            .flex_1()
            .min_h_0()
            .gap(px(6.))
            .overflow_y_scroll()
            .track_scroll(&self.activity_scroll);
        let mut shown = 0;
        for (ix, row) in self.activity.iter().enumerate() {
            if !filter.shows(row.kind) {
                continue;
            }
            shown += 1;
            rows = rows.child(self.render_activity(ix, row, &name, &t, cx));
        }
        if shown == 0 {
            rows = rows.child(
                div()
                    .w_full()
                    .py(px(24.))
                    .text_center()
                    .text_size(px(12.5))
                    .text_color(t.text_muted)
                    .child(if self.activity.is_empty() { "Nothing yet" } else { "Nothing matches the filter" }),
            );
        }

        let composer = self.composer.clone();

        let body = match (right, &self.transcript) {
            (Right::Transcript, Some(_)) if empty => div()
                .flex_1()
                .min_h_0()
                .child(empty_state(
                    IconName::MessageSquare,
                    SharedString::from(format!("Nothing from {name} yet")),
                    &t,
                ))
                .into_any_element(),
            // The transcript runs to the column's edges; its rows pad.
            (Right::Transcript, Some(transcript)) => div()
                .flex_1()
                .min_h_0()
                .mx(px(-12.))
                .child(transcript.clone())
                .into_any_element(),
            _ => rows.into_any_element(),
        };
        let approval = approval.map(|approval| self.render_approval(&approval, &t, cx));
        column(framed, &t)
            .w(if right == Right::Transcript { TRANSCRIPT_WIDTH } else { RIGHT_WIDTH })
            .flex_shrink_1()
            .min_w(RIGHT_MIN)
            .gap(px(6.))
            .px(px(12.))
            .pb(px(12.))
            .child(header)
            .child(body)
            .children(approval)
            .child(composer)
            .into_any_element()
    }

    /// The shown agent's pending question, with its options: answered
    /// through the lead (a worker's request is relayed by it). An `ask`
    /// question's "Other…" needs a field, so it is answered from the chat
    /// or Needs you; here each option is taken alone.
    fn render_approval(&self, approval: &Approval, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let primary = [ApprovalKind::AllowOnce, ApprovalKind::AllowAlways, ApprovalKind::Choice]
            .into_iter()
            .find_map(|kind| approval.options.iter().position(|option| option.kind == kind));
        let danger = t.danger;
        let hover = t.hover_bg;
        let buttons = approval.options.iter().enumerate().filter(|(_, option)| option.kind != ApprovalKind::Typed).map(|(ix, option)| {
            let (id, option_id) = (approval.id.clone(), option.id.clone());
            let button = div()
                .id(("watch-approval-option", ix))
                .flex_none()
                .px(px(10.))
                .py(px(4.))
                .rounded(px(7.))
                .text_size(px(12.))
                .font_weight(FontWeight::MEDIUM)
                .cursor_pointer()
                .child(SharedString::from(option.label.clone()))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    if let Some(lead) = &this.session {
                        let (id, option) = (id.clone(), option_id.clone());
                        lead.update(cx, |lead, cx| lead.respond(id, option, cx));
                    }
                }));
            if Some(ix) == primary {
                button.bg(t.accent).text_color(t.on_primary).hover(|style| style.opacity(0.9))
            } else if matches!(option.kind, ApprovalKind::RejectOnce | ApprovalKind::RejectAlways) {
                button.text_color(t.text_muted).hover(move |style| style.text_color(danger).bg(hover))
            } else {
                button
                    .border_1()
                    .border_color(t.border_strong)
                    .text_color(t.text_secondary)
                    .hover(move |style| style.bg(hover))
            }
        });
        v_flex()
            .flex_none()
            .w_full()
            .gap(px(8.))
            .px(px(12.))
            .py(px(10.))
            .rounded(px(12.))
            .bg(t.warning.opacity(0.08))
            .border_1()
            .border_color(t.warning.opacity(0.35))
            .child(
                h_flex()
                    .gap(px(7.))
                    .child(Icon::new(IconName::ShieldAlert).size(px(14.)).text_color(t.warning))
                    .child(
                        div()
                            .min_w_0()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text)
                            .child(SharedString::from(approval.title.clone())),
                    ),
            )
            .children(approval.detail.as_ref().map(|detail| {
                div()
                    .w_full()
                    .max_h(px(96.))
                    .overflow_hidden()
                    .font_family(t.mono_font.clone())
                    .text_size(px(11.5))
                    .text_color(t.text_secondary)
                    .child(SharedString::from(detail.clone()))
            }))
            .child(h_flex().w_full().gap(px(6.)).flex_wrap().children(buttons))
            .into_any_element()
    }

    fn render_activity(
        &self,
        ix: usize,
        row: &ActivityRow,
        name: &SharedString,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if row.kind == ActivityKind::Message {
            return v_flex()
                .id(("watch-activity-row", ix))
                .w_full()
                .flex_none()
                .gap(px(4.))
                .px(px(10.))
                .py(px(8.))
                .rounded(px(10.))
                .bg(t.raised_bg)
                .child(
                    h_flex()
                        .gap(px(6.))
                        .child(
                            div()
                                .size(px(16.))
                                .flex_none()
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded_full()
                                .bg(t.accent_tint)
                                .child(Icon::new(IconName::User).size(px(10.)).text_color(t.accent)),
                        )
                        .child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child("You"))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(t.text_muted)
                                .child(SharedString::from(format!("to {name}"))),
                        )
                        .child(div().flex_1())
                        .child(time_label(row.ago.1.clone(), t)),
                )
                .child(
                    div()
                        .w_full()
                        .text_size(px(12.5))
                        .text_color(t.text_secondary)
                        .line_clamp(4)
                        .child(row.title.clone()),
                )
                .into_any_element();
        }
        let (icon, color, tinted) = activity_icon(row.kind, t);
        let failed = row.status == Some(ToolStatus::Failed);
        let mono = row.kind == ActivityKind::Command;
        let path = row.path.clone();
        let tab = path
            .as_ref()
            .and_then(|path| self.tabs.iter().position(|tab| tab.path == *path));
        h_flex()
            .id(("watch-activity-row", ix))
            .w_full()
            .flex_none()
            .items_start()
            .gap(px(10.))
            .px(px(4.))
            .py(px(6.))
            .rounded(px(8.))
            .when(path.is_some(), |row| row.cursor_pointer().hover(|style| style.bg(t.hover_bg)))
            .child(
                div()
                    .size(px(22.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(6.))
                    .bg(if tinted { color.opacity(0.12) } else { t.raised_bg })
                    .child(Icon::new(icon).size(px(13.)).text_color(color)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.5))
                            .text_color(t.text)
                            .when(mono, |title| title.font_family(t.mono_font.clone()))
                            .child(row.title.clone()),
                    )
                    .when(!row.detail.is_empty(), |text| {
                        text.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(11.5))
                                .text_color(if failed { t.danger } else { t.text_muted })
                                .child(row.detail.clone()),
                        )
                    }),
            )
            .child(time_label(row.ago.1.clone(), t))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| match (tab, &path) {
                (Some(tab), _) => this.select_tab(tab, true, window, cx),
                (None, Some(path)) => this.open_file(path.clone(), 0, window, cx),
                (None, None) => {}
            }))
            .into_any_element()
    }
}

/// A tab for `file`, before its counts are set.
fn new_tab(file: &ChangedFile, project: &Project) -> Tab {
    let (name, dir) = name_and_dir(&file.path, project);
    Tab {
        path: file.path.clone(),
        name,
        dir,
        crumbs: crumbs_for(project, &file.path),
        change: file.change,
        added: SharedString::default(),
        removed: SharedString::default(),
        counts: SharedString::default(),
        revision: 0,
        line: None,
        marks: FileMarks::default(),
        marks_revision: None,
        file: None,
        disk: None,
        offset: None,
        load: None,
    }
}

fn update_tab(tab: &mut Tab, file: &ChangedFile) {
    if tab.revision == file.revision {
        return;
    }
    tab.change = file.change;
    tab.revision = file.revision;
    tab.line = file.line();
    tab.added = format!("+{}", file.added).into();
    tab.removed = format!("\u{2212}{}", file.removed).into();
    tab.counts = format!("+{} \u{2212}{}", file.added, file.removed).into();
}

/// The file's name, and the folder it is in (the project's name at its root).
fn name_and_dir(path: &Path, project: &Project) -> (SharedString, SharedString) {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let dir = path
        .parent()
        .and_then(|parent| project.relative(parent))
        .filter(|relative| !relative.is_empty())
        .and_then(|relative| relative.rsplit('/').next().map(str::to_owned))
        .map_or_else(|| project.name(), SharedString::from);
    (name.into(), dir)
}

fn files_label(count: usize) -> SharedString {
    if count == 1 {
        SharedString::new_static("1 file")
    } else {
        format!("{count} files").into()
    }
}

/// `now`, `52s`, `2m48`, `1h05`, keyed by the seconds it was made for.
fn ago(now: SystemTime, time: SystemTime) -> (u64, SharedString) {
    let secs = now.duration_since(time).unwrap_or_default().as_secs();
    let label = if secs < 5 {
        SharedString::new_static("now")
    } else if secs < 60 {
        format!("{secs}s").into()
    } else if secs < 3600 {
        format!("{}m{:02}", secs / 60, secs % 60).into()
    } else {
        format!("{}h{:02}", secs / 3600, (secs % 3600) / 60).into()
    };
    (secs, label)
}

/// An activity row's time: how long ago while the agent works (the view
/// ticks then), the time of day while it is idle (nothing ticks).
fn row_time(running: bool, now: SystemTime, time: SystemTime) -> (Option<u64>, SharedString) {
    if running {
        let (secs, label) = ago(now, time);
        (Some(secs), label)
    } else {
        (None, chrono::DateTime::<chrono::Local>::from(time).format("%H:%M").to_string().into())
    }
}

fn time_label(label: SharedString, t: &Tokens) -> Div {
    div()
        .flex_none()
        .font_family(t.mono_font.clone())
        .text_size(px(11.))
        .text_color(t.line_number)
        .child(label)
}

/// The status letter and colour of a changed file.
fn change_tile(change: FileChange, t: &Tokens) -> (&'static str, Hsla) {
    match change {
        FileChange::Modified => ("M", t.git_modified),
        FileChange::Added => ("A", t.git_added),
        FileChange::Deleted => ("D", t.git_deleted),
    }
}

/// An activity row's icon, its colour, and whether its tile is tinted
/// with it (else the raised fill).
fn activity_icon(kind: ActivityKind, t: &Tokens) -> (IconName, Hsla, bool) {
    match kind {
        ActivityKind::Read => (IconName::BookOpen, t.text_secondary, false),
        ActivityKind::Edit => (IconName::Pencil, t.accent, true),
        ActivityKind::Delete => (IconName::Trash, t.git_deleted, true),
        ActivityKind::Move => (IconName::ArrowRightLeft, t.text_secondary, false),
        ActivityKind::Search => (IconName::Search, t.text_secondary, false),
        ActivityKind::Command => (IconName::Terminal, t.warning, true),
        ActivityKind::Fetch => (IconName::Globe, t.text_secondary, false),
        ActivityKind::Task => (IconName::Bot, t.text_secondary, false),
        ActivityKind::Tool => (IconName::Wrench, t.text_secondary, false),
        ActivityKind::Message => (IconName::MessageSquare, t.text_secondary, false),
    }
}

/// A file row of the left column: the status tile, the file's icon, its
/// name and folder (`f-queue-cpp`).
#[allow(clippy::too_many_arguments)]
fn file_row(
    id: impl Into<ElementId>,
    letter: &'static str,
    color: Hsla,
    path: &Path,
    name: SharedString,
    dir: SharedString,
    selected: bool,
    t: &Tokens,
) -> Stateful<Div> {
    let hover = t.hover_bg;
    h_flex()
        .id(id)
        .w_full()
        .h(px(30.))
        .px(px(8.))
        .gap(px(8.))
        .rounded(px(8.))
        .cursor_pointer()
        .map(|row| {
            if selected {
                row.bg(t.accent_tint)
            } else {
                row.hover(move |style| style.bg(hover))
            }
        })
        .child(
            div()
                .size(px(18.))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(5.))
                .bg(color.opacity(0.14))
                .font_family(t.mono_font.clone())
                .text_size(px(10.))
                .font_weight(FontWeight::BOLD)
                .text_color(color)
                .child(letter),
        )
        .child(file_icon(path, t.text_secondary, t).size(px(14.)).flex_none())
        .child(
            div()
                .flex_none()
                .max_w(px(150.))
                .truncate()
                .text_size(px(12.5))
                .text_color(t.text)
                .when(selected, |name| name.font_weight(FontWeight::MEDIUM))
                .child(name),
        )
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_size(px(11.5))
                .text_color(t.text_muted)
                .child(dir),
        )
        .child(div().flex_1())
}

/// Whether a centre `width` wide (0: not laid out yet) shows its header's
/// controls as icons.
fn is_narrow(width: Pixels) -> bool {
    width > px(0.) && width < CENTRE_LABELLED
}

/// A column of the view: an island of its own when popped out, else a
/// region of the block's island.
fn column(framed: bool, t: &Tokens) -> Div {
    let column = v_flex().flex_none().h_full().min_h_0();
    if framed {
        column
            .rounded(t.radius_pane)
            .bg(t.panel_bg)
            .border_1()
            .border_color(t.border)
            .overflow_hidden()
    } else {
        column
    }
}

fn empty_state(icon: IconName, text: impl Into<SharedString>, t: &Tokens) -> AnyElement {
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .gap(px(8.))
        .text_size(px(12.5))
        .text_color(t.text_muted)
        .child(Icon::new(icon).size(px(22.)).text_color(t.line_number))
        .child(text.into())
        .into_any_element()
}

/// Whether a view that is Following goes to the agent's newest edit. Not
/// while the user writes a comment in the diff or has lines of it
/// selected: the diff would scroll what they are on away under them. It
/// follows again from the next edit after that.
fn follows(following: bool, diff: bool, writing: bool, selecting: bool) -> bool {
    following && !(diff && (writing || selecting))
}

/// What the composer says it does: steer the lead while its turn runs,
/// ask it otherwise; a worker gets a message.
fn composer_placeholder(lead: &str, worker: Option<&str>, working: bool) -> String {
    match worker {
        Some(worker) => format!("Message {worker}…"),
        None if working => format!("Steer {lead}…"),
        None => format!("Ask {lead}…"),
    }
}

/// `lines` (0-based) of `side` of a changed file, to ask its agent about:
/// lines of the file as the change left it, or of what it held before
/// (the lines the change removed). `None` when that side is not text.
fn quote_of(path: &str, texts: &FileTexts, side: Side, lines: Range<usize>, language: &str) -> Option<Quote> {
    let (text, before) = match side {
        Side::Old => (&texts.old, true),
        Side::New => (&texts.new, false),
    };
    match text {
        SideText::Text(text) => Quote::of(path, text, lines, before, language),
        SideText::Absent | SideText::Unknown | SideText::Binary { .. } => None,
    }
}

/// Whether `a` and `b` name the same file, when one of them may be relative
/// to the folder the other is in.
fn same_file(a: &Path, b: &Path) -> bool {
    a == b || (a.is_absolute() != b.is_absolute() && (a.ends_with(b) || b.ends_with(a)))
}

/// Mark the lines the agent added (and where it removed some) in the file's
/// gutter, once it is known where the edit's text sits in the file.
fn decorate_file(view: &CodeView, marks: &FileMarks, offset: Option<u32>, t: &Tokens, cx: &mut App) {
    let Some(offset) = offset else {
        view.marks.set(Vec::new(), cx);
        return;
    };
    let rope = view.editor.read(cx).text().clone();
    let lines = rope.lines_len() as u32;
    let total = rope.len();
    let mut gutter = Vec::new();
    for added in &marks.added {
        let (first, last) = (added.start + offset, added.end - 1 + offset);
        if first >= lines {
            continue;
        }
        let begin = rope.line_start_offset(first as usize);
        let mut end = rope.line_end_offset(last.min(lines - 1) as usize);
        if end == begin {
            end = (end + 1).min(total);
        }
        gutter.push(GutterDecoration::new(begin..end).with_color(t.git_added));
    }
    for &before in &marks.removed_at {
        let line = before + offset;
        let at = if line >= lines { total } else { rope.line_start_offset(line as usize) };
        gutter.push(GutterDecoration::new(at..at).with_color(t.git_deleted));
    }
    view.marks.set(gutter, cx);
}

/// The agent's caret at the end of editor row `row`, with its name on a
/// flag (`caret`, `flag`), painted over the editor where the row is laid out.
fn agent_caret(editor: Entity<EditorState>, row: u32, name: SharedString, t: &Tokens) -> AnyElement {
    let ink = t.text;
    let on_ink = t.window_bg;
    let font = Font {
        weight: FontWeight::MEDIUM,
        ..font(t.ui_font.clone())
    };
    canvas(
        |_, _, _| {},
        move |_, _, window, cx| {
            let state = editor.read(cx);
            let rope = state.text();
            let row = row as usize;
            if row >= rope.lines_len() {
                return;
            }
            let end = rope.line_end_offset(row);
            let Some(line) = state.range_to_bounds(&(end..end)) else {
                return;
            };
            let top = line.origin.y + (line.size.height - CARET_HEIGHT) / 2.;
            let caret = Bounds::new(point(line.origin.x + px(2.), top), size(px(2.), CARET_HEIGHT));
            window.paint_quad(fill(caret, ink).corner_radii(Corners::all(px(1.))));

            let run = TextRun {
                len: name.len(),
                font: font.clone(),
                color: on_ink,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let text_size = px(10.5);
            let label = window.text_system().shape_line(name.clone(), text_size, &[run], None);
            let flag_height = px(16.);
            let flag = Bounds::new(
                point(caret.right() + px(4.), line.origin.y + (line.size.height - flag_height) / 2.),
                size(label.width + px(12.), flag_height),
            );
            window.paint_quad(fill(flag, ink).corner_radii(Corners::all(px(5.))));
            let _ = label.paint(
                point(flag.origin.x + px(6.), flag.origin.y),
                flag_height,
                TextAlign::Left,
                None,
                window,
                cx,
            );
        },
    )
    .absolute()
    .inset_0()
    .into_any_element()
}

impl EventEmitter<PanelEvent> for WatchPanel {}

impl Focusable for WatchPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for WatchPanel {
    fn panel_name(&self) -> &'static str {
        PANEL_NAME
    }

    /// A restored view has nothing to show; it is removed when added.
    fn visible(&self, _: &App) -> bool {
        self.session.is_some()
    }

    fn on_added_to(
        &mut self,
        _: WeakEntity<gpui_kit::component::dock::TabGroup>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.session.is_none() {
            self.remove(window, cx);
        }
    }

    fn dump(&self, _: &App) -> PanelState {
        PanelState::new(PANEL_NAME)
    }
}

impl Panel for WatchPanel {
    fn tab_name(&self, cx: &App) -> Option<SharedString> {
        Some(match &self.session {
            Some(session) => format!("Watching {}", session.read(cx).title()).into(),
            None => SharedString::new_static("Watching"),
        })
    }

    /// The agent's logo and the session's title.
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let session = self.session.as_ref().map(|session| session.read(cx));
        h_flex()
            .gap(px(7.))
            .children(session.map(|session| agent_logo(session.info(), px(16.), &t)))
            .child(Icon::new(IconName::Eye).size(px(13.)).text_color(t.text_muted))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .child(session.map_or_else(|| SharedString::new_static("Watching"), |session| session.title())),
            )
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        Some(PanelControl::Menu)
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Render for WatchPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        self.step_follow(window, cx);
        let framed = self.home.is_some();
        let root = v_flex()
            .id("dove-watch")
            .track_focus(&self.focus_handle)
            .size_full()
            .font_family(t.ui_font.clone())
            .text_color(t.text);
        let Some(session) = self.shown.clone() else {
            return root.child(empty_state(IconName::Eye, "This agent's session has ended.", &t));
        };
        let strip = self.render_strip(framed, &t, cx);
        let left = self.render_left(framed, &session, cx);
        let centre = self.render_centre(framed, &session, window, cx);
        let right = self.render_right(framed, &session, window, cx);
        let columns = h_flex().w_full().flex_1().min_h_0().overflow_hidden();
        let columns = if framed {
            columns.gap(t.pane_gap).child(left).child(centre).child(right)
        } else {
            let divider = || div().flex_none().w(px(1.)).h_full().bg(t.border);
            columns
                .child(left)
                .child(divider())
                .child(centre)
                .child(divider())
                .child(right)
        };
        root.when(framed, |root| root.gap(t.pane_gap)).children(strip).child(columns)
    }
}

impl WatchPanel {
    /// The agent strip of a Flock run: "Flock (lead)", then a tab per
    /// worker (running ones first) with its status dot and short model id.
    /// Scrolls sideways when the workers outgrow it.
    fn render_strip(&mut self, framed: bool, t: &Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        let lead = self.session.as_ref()?;
        if lead.read(cx).subagents().is_empty() {
            return None;
        }
        let tabs = self.agent_tabs(cx);
        let glow = motion::duration(GLOW, cx);
        let selected = self.agent.clone();
        let strip = h_flex()
            .id("watch-agents")
            .flex_none()
            .w_full()
            .h(px(40.))
            .px(px(12.))
            .gap(px(14.))
            .overflow_x_scroll()
            .track_scroll(&self.strip_scroll)
            .children(tabs.into_iter().enumerate().map(|(ix, tab)| {
                let is_selected = tab.agent == selected;
                let color = match tab.state {
                    TabState::Working => tab.ix.map_or(t.accent, |ix| agent_color(ix, t)),
                    TabState::NeedsYou => t.warning,
                    TabState::Done => t.status_done,
                    TabState::Failed => t.danger,
                    TabState::Idle => t.text_muted,
                };
                let dot = div().flex_none().size(px(7.)).rounded_full().bg(color);
                let dot = if tab.state == TabState::Working {
                    let dot = dot.shadow(vec![BoxShadow {
                        color: color.opacity(0.6),
                        offset: point(px(0.), px(0.)),
                        blur_radius: px(6.),
                        spread_radius: px(0.),
                        inset: false,
                    }]);
                    if glow.is_zero() {
                        dot.into_any_element()
                    } else {
                        dot.with_animation(("watch-agent-glow", ix), Animation::new(glow).repeat(), |dot, t| {
                            dot.opacity(0.55 + 0.45 * (0.5 + 0.5 * (t * std::f32::consts::TAU).cos()))
                        })
                        .into_any_element()
                    }
                } else {
                    dot.into_any_element()
                };
                let lead = tab.agent.is_none();
                let agent = tab.agent.clone();
                h_flex()
                    .id(("watch-agent", ix))
                    .flex_none()
                    .h_full()
                    .gap(px(7.))
                    .px(px(4.))
                    .cursor_pointer()
                    .child(dot)
                    .child(
                        div()
                            .whitespace_nowrap()
                            .text_size(px(12.5))
                            .when(is_selected, |name| name.font_weight(FontWeight::MEDIUM))
                            .text_color(if is_selected { t.text } else { t.text_muted })
                            .hover(|style| style.text_color(t.text))
                            .child(tab.name.clone()),
                    )
                    .when(lead, |tab| {
                        tab.child(div().whitespace_nowrap().text_size(px(12.5)).text_color(t.text_muted).child("(lead)"))
                    })
                    .children(tab.model.map(|model| {
                        div()
                            .whitespace_nowrap()
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.))
                            .text_color(t.line_number)
                            .child(model)
                    }))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.select_agent(agent.clone(), window, cx)
                    }))
            }));
        Some(if framed {
            strip
                .rounded(t.radius_pane)
                .bg(t.panel_bg)
                .border_1()
                .border_color(t.border)
                .into_any_element()
        } else {
            strip.border_b_1().border_color(t.border).into_any_element()
        })
    }
}

/// The window a popped-out watch view lives in: the top strip and the view.
pub struct WatchWindow {
    project: Entity<Project>,
    panel: Entity<WatchPanel>,
    on_bell: Rc<dyn Fn(&mut App)>,
    on_clear: Rc<dyn Fn(&mut App)>,
    on_crumb: Rc<dyn Fn(usize, Bounds<Pixels>, &mut Window, &mut App)>,
    _subscriptions: Vec<Subscription>,
}

impl Render for WatchWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let project = self.project.read(cx);
        let title = self
            .panel
            .read(cx)
            .session()
            .map(|session| session.read(cx).title())
            .unwrap_or_default();
        let crumb = |label: SharedString, path: &Path| Crumb {
            label,
            path: path.to_path_buf(),
            // Plain labels: no folder popovers out here.
            is_dir: false,
            selected: false,
        };
        let info = TopStripInfo {
            crumbs: vec![crumb(project.name(), project.root()), crumb(title, project.root())],
            notices: project.notices().to_vec(),
            unread: project.unread(),
            on_bell: self.on_bell.clone(),
            on_clear: self.on_clear.clone(),
            on_crumb: self.on_crumb.clone(),
            right: Vec::new(),
            layout_buttons: false,
        };
        v_flex()
            .id("dove-watch-window")
            .size_full()
            .bg(t.window_bg)
            .text_color(t.text)
            .font_family(t.ui_font.clone())
            .line_height(relative(1.21))
            .child(TopStrip::new(info))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .px(t.pane_gap)
                    .pb(t.pane_gap)
                    .child(self.panel.clone()),
            )
    }
}

/// Open `session`'s watch view in a window of its own, titled "Watching
/// <agent>", starting from `state`. `home` is the workspace's window, where
/// files open. Returns the window and the view in it.
pub fn open_window(
    deps: PaneDeps,
    session: Entity<AgentSession>,
    state: WatchState,
    home: AnyWindowHandle,
    material: Material,
    cx: &mut App,
) -> anyhow::Result<(AnyWindowHandle, WeakEntity<WatchPanel>)> {
    let mut window_size = WINDOW_SIZE;
    if let Some(display) = cx.primary_display() {
        let display_size = display.bounds().size;
        window_size.width = window_size.width.min(display_size.width * 0.85);
        window_size.height = window_size.height.min(display_size.height * 0.85);
    }
    let options = window_options(window_size, material, cx);
    let title = format!("Watching {}", session.read(cx).title());
    let light = tokens(cx).id == ThemeId::Ivory;
    let opened: Rc<RefCell<Option<WeakEntity<WatchPanel>>>> = Rc::default();
    let slot = opened.clone();
    let (handle, _) = gpui_kit::open_window(options, cx, move |window, cx| {
        window.set_window_title(&title);
        win_icon::attach(window, light);
        let project = deps.project.clone();
        let panel = cx.new(|cx| WatchPanel::restore(deps, session, state, Some(home), window, cx));
        *slot.borrow_mut() = Some(panel.downgrade());
        cx.new(|cx| {
            let on_bell: Rc<dyn Fn(&mut App)> = {
                let project = project.clone();
                Rc::new(move |cx| project.update(cx, |project, cx| project.mark_read(cx)))
            };
            let on_clear: Rc<dyn Fn(&mut App)> = {
                let project = project.clone();
                Rc::new(move |cx| project.update(cx, |project, cx| project.clear_notices(cx)))
            };
            WatchWindow {
                _subscriptions: vec![
                    cx.observe(&project, |_, _, cx| cx.notify()),
                    cx.observe(&panel, |_, _, cx| cx.notify()),
                ],
                project,
                panel,
                on_bell,
                on_clear,
                on_crumb: Rc::new(|_, _, _, _| {}),
            }
        })
    })?;
    let panel = opened.borrow_mut().take().ok_or_else(|| anyhow::anyhow!("the watch window has no view"))?;
    Ok((handle, panel))
}

#[cfg(test)]
mod tests {
    use super::*;
    // `super::*` brings in `gpui::test` (through `gpui_kit::*`); these are
    // plain tests.
    use std::prelude::rust_2024::test;

    fn prompts(commands: &smol::channel::Receiver<dove_agents::Command>) -> Vec<String> {
        std::iter::from_fn(|| commands.try_recv().ok())
            .filter_map(|command| match command {
                dove_agents::Command::Prompt { text, .. } => Some(text),
                _ => None,
            })
            .collect()
    }

    /// Lines asked about on a worker's tab, and the question typed under
    /// them, are that worker's: with the lead's tab shown, Enter used to
    /// send them to the lead, as its own question.
    #[test]
    fn a_question_for_a_worker_stays_on_its_tab_and_goes_to_it() {
        let cx = gpui_test::TestAppContext::single();
        let (session, commands) = crate::agents::tests::live_session();
        let worker: Arc<str> = "Server".into();
        let window = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(crate::theme::ThemeId::ALL[0], Default::default(), cx);
            crate::agents::tests::install_store(cx);
            let session = cx.new(|_| session);
            let deps = PaneDeps { project: cx.new(crate::project::Project::none), workspace: WeakEntity::new_invalid() };
            let worker = worker.clone();
            cx.open_window(WindowOptions::default(), |window, cx| cx.new(|cx| WatchPanel::new(deps, session, Some(worker), window, cx))).unwrap()
        });
        cx.run_until_parked();
        cx.update(|cx| {
            window
                .update(cx, |panel, window, cx| {
                    let quote = Quote::of("src/net.rs", "let deadline = now + wait;\nloop {\n", 0..2, false, "rust").unwrap();
                    panel.composer.update(cx, |composer, cx| {
                        composer.attach_lines(quote, window, cx);
                        composer.set_text("Is the deadline ever checked?".into(), window, cx);
                    });
                    // The lead's tab: its composer is empty, and Enter there sends nothing.
                    panel.select_agent(None, window, cx);
                    assert!(!panel.composer.read(cx).has_draft());
                    panel.composer.update(cx, |composer, cx| composer.send(window, cx));
                })
                .unwrap()
        });
        cx.run_until_parked();
        assert_eq!(prompts(&commands), [] as [String; 0]);
        cx.update(|cx| {
            window
                .update(cx, |panel, window, cx| {
                    // Back on the worker's tab the question waits, lines and all.
                    panel.select_agent(Some(worker.clone()), window, cx);
                    assert!(panel.composer.read(cx).has_draft());
                    panel.composer.update(cx, |composer, cx| composer.send(window, cx));
                })
                .unwrap()
        });
        cx.run_until_parked();
        // A worker that is not running is written to through its lead.
        let sent = prompts(&commands);
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert!(sent[0].starts_with("The user has a message for @Server"), "{}", sent[0]);
        assert!(sent[0].contains("Is the deadline ever checked?\n\nLines 1-2 of `src/net.rs`:"), "{}", sent[0]);
        assert!(sent[0].contains("let deadline = now + wait;\nloop {"), "{}", sent[0]);
    }

    #[test]
    fn the_file_view_marks_what_the_agent_added_and_removed() {
        let old: String = (1..=20).map(|n| format!("line {n}\n")).collect();
        let new = old.replace("line 2\n", "line two\n").replace("line 18\n", "line 18\nline 18b\n").replace("line 5\n", "");
        let marks = FileMarks::new(Some(&old), &new);
        // Line 2 replaced, line 5 removed (before line 6, now new line 4),
        // line 18b added after line 18 (now new line 16).
        assert_eq!(marks.added, [1..2, 17..18]);
        assert_eq!(marks.removed_at, [1, 4]);
        assert_eq!(FileMarks::new(None, "a\nb\n"), FileMarks { added: std::iter::once(0..2).collect(), removed_at: vec![] });
    }

    #[test]
    fn a_path_may_be_relative_to_the_other() {
        let root = std::env::temp_dir();
        assert!(same_file(&root.join("src").join("a.rs"), &Path::new("src").join("a.rs")));
        assert!(!same_file(&root.join("src").join("a.rs"), &root.join("other").join("a.rs")));
    }

    #[test]
    fn an_edit_is_found_in_its_file() {
        assert_eq!(locate("a\nb\n", "a\nb\n"), Some(0));
        assert_eq!(locate("x\ny\na\nb\n", "a\nb\n"), Some(2));
        assert_eq!(locate("x\n", "a\n"), None);
    }

    #[test]
    fn following_leaves_what_the_user_is_on_in_the_diff_where_it_is() {
        assert!(follows(true, true, false, false));
        assert!(!follows(false, true, false, false));
        // A comment being written, or lines selected, in the diff.
        assert!(!follows(true, true, true, false));
        assert!(!follows(true, true, false, true));
        // The file view has neither: it follows.
        assert!(follows(true, false, true, true));
    }

    #[test]
    fn the_composer_says_whom_it_writes_to() {
        assert_eq!(composer_placeholder("Flock", None, true), "Steer Flock…");
        assert_eq!(composer_placeholder("Flock", None, false), "Ask Flock…");
        assert_eq!(composer_placeholder("Flock", Some("Worker"), true), "Message Worker…");
        assert_eq!(composer_placeholder("Flock", Some("Worker"), false), "Message Worker…");
    }

    #[test]
    fn asked_lines_come_from_the_side_they_were_picked_on() {
        let texts = FileTexts { revision: 3, old: SideText::Text("one\ntwo\nthree\n".into()), new: SideText::Text("one\n2\nthree\nfour\n".into()) };
        // Lines of the change: the file as the agent left it.
        let new = quote_of("src/n.rs", &texts, Side::New, 1..4, "rust").unwrap();
        assert_eq!((new.excerpt.path.as_str(), new.excerpt.first, new.excerpt.last, new.before), ("src/n.rs", 2, 4, false));
        assert_eq!(new.excerpt.code, "2\nthree\nfour");
        // A removed line: what the file held before.
        let old = quote_of("src/n.rs", &texts, Side::Old, 1..2, "rust").unwrap();
        assert_eq!((old.excerpt.first, old.excerpt.last, old.excerpt.code.as_str(), old.before), (2, 2, "two", true));
        // The old side has no fourth line; a side that is no text has none.
        assert_eq!(quote_of("src/n.rs", &texts, Side::Old, 3..4, "rust"), None);
        let added = FileTexts { revision: 1, old: SideText::Absent, new: SideText::Binary { size: 9 } };
        assert_eq!(quote_of("a.png", &added, Side::Old, 0..1, ""), None);
        assert_eq!(quote_of("a.png", &added, Side::New, 0..1, ""), None);
    }

    #[test]
    fn times_read_like_the_design() {
        let now = SystemTime::now();
        let at = |secs| now - Duration::from_secs(secs);
        assert_eq!(ago(now, at(2)).1.as_ref(), "now");
        assert_eq!(ago(now, at(52)).1.as_ref(), "52s");
        assert_eq!(ago(now, at(168)).1.as_ref(), "2m48");
        assert_eq!(ago(now, at(3900)).1.as_ref(), "1h05");
    }

    fn worker(name: &str, status: Status) -> Subagent {
        Subagent {
            id: name.into(),
            name: name.into(),
            task: "t".into(),
            status,
            usage: Default::default(),
            role: None,
            model: Some("anthropic/claude-sonnet-5".into()),
            activity: None,
            parent: None,
            agent: None,
            node: None,
        }
    }

    fn lead() -> AgentTab {
        AgentTab {
            agent: None,
            name: "Flock".into(),
            model: Some("opus-5-5".into()),
            state: TabState::Working,
            ix: None,
        }
    }

    #[test]
    fn the_lead_comes_first_then_running_workers() {
        let workers = [
            worker("Done1", Status::Done),
            worker("Csv", Status::Working),
            worker("Broken", Status::Failed("x".into())),
            worker("Asker", Status::NeedsYou),
            worker("Starter", Status::Starting),
        ];
        let tabs = agent_tabs(lead(), &workers);
        let names: Vec<&str> = tabs.iter().map(|tab| tab.name.as_ref()).collect();
        assert_eq!(names, ["Flock", "Csv", "Asker", "Starter", "Done1", "Broken"]);
        assert_eq!(tabs[0].agent, None);
        assert_eq!(tabs[2].state, TabState::NeedsYou);
        assert_eq!(tabs[5].state, TabState::Failed);
        // Cut off by dove's closing: idle, never failed.
        assert_eq!(TabState::of(&Status::Interrupted), TabState::Idle);
        assert!(!TabState::of(&Status::Interrupted).running());
        assert_eq!(tabs[1].model.as_ref().map(|model| model.as_ref()), Some("sonnet-5"));
        // Each keeps its place among the subagents, for its colour.
        assert_eq!(tabs[1].ix, Some(1));
    }

    #[test]
    fn many_workers_keep_one_tab_each() {
        let workers: Vec<Subagent> = (0..40)
            .map(|n| worker(&format!("W{n}"), if n % 3 == 0 { Status::Working } else { Status::Done }))
            .collect();
        let tabs = agent_tabs(lead(), &workers);
        assert_eq!(tabs.len(), 41);
        let running = tabs[1..].iter().take_while(|tab| tab.state == TabState::Working).count();
        assert_eq!(running, 14, "the running ones lead the strip");
        // W39 is the last running one; W38 the last done one, at the end.
        assert_eq!(tab_of(&tabs, Some("W39")), Some(14));
        assert_eq!(tab_of(&tabs, Some("W38")), Some(40));
        assert_eq!(tab_of(&tabs, None), Some(0));
        assert_eq!(tab_of(&tabs, Some("Nobody")), None);
    }

    #[test]
    fn a_flock_row_click_selects_that_workers_tab() {
        // A row of the Flock card opens the watch view on its agent's name,
        // which picks that agent's tab.
        let mut workers = vec![
            worker("Lead2", Status::Working),
            worker("Child", Status::Working),
            worker("Reviewer", Status::Done),
        ];
        workers[1].parent = Some("Lead2".into());
        let rows = crate::panes::agent::flock::rows(&workers, false);
        let tabs = agent_tabs(lead(), &workers);
        for row in &rows {
            let ix = tab_of(&tabs, Some(&row.name)).expect("every row has a tab");
            assert_eq!(tabs[ix].agent.as_deref(), Some(&*row.name));
        }
        assert_eq!(tab_of(&tabs, Some(&rows[1].name)), Some(2));
    }
}
