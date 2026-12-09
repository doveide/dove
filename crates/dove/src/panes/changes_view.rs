//! The Changes pane: the complete diff of one change set.
//!
//! The pane hosts a [`DiffSurface`] on a [`ChangeSet`]. Its header says
//! what the change adds up to, the compare bar under it ([`bar`]) says what
//! is compared and how it is laid out, and the files panel at the left
//! ([`tree`]) lists the change's files and follows the scroll. What is
//! compared is the pane's [`Source`]: git sources are named by the
//! [`OpenChanges`] action and come back with a restored layout; an agent's
//! change is picked in the source menu or handed over as a change set by
//! whoever opens it.

mod bar;
mod sources;
mod tree;

use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    dock::{BasePanel, Panel, PanelControl, PanelEvent, PanelState},
    h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde::{Deserialize, Serialize};

use super::{
    PaneDeps,
    diff_surface::{DiffSurface, FilterFiles, Lookups, Mode, SurfaceEvent, count_label},
    panel_state,
    problems::tile,
    pull_requests::review::{PrEvent, PrReview},
    review::{self, ReviewEvent, ReviewThreads, Store},
};
use crate::{
    agents::AgentSession,
    changes::{Actions, ChangeSet, ChangeSetEvent, GitCompare, Span, Who},
    project::{NoticeLevel, ProjectEvent},
    settings::Settings,
    theme::tokens,
};

pub const PANEL_NAME: &str = "dove.changes";

/// What of a repository to compare, as the [`OpenChanges`] action and a
/// saved layout name it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "compare", rename_all = "snake_case")]
pub enum Source {
    /// The files on disk against the index: what is not staged.
    WorkingTree,
    /// The index against `HEAD`: what is staged.
    Staged,
    /// The files on disk against `HEAD`: everything not committed.
    Local,
    /// A commit against its parent.
    Commit { id: String },
    /// A branch against the commit where it left `base`.
    Branch { head: String, base: String },
    /// One revision against another, as they are.
    Revisions { old: String, new: String },
    /// A GitHub pull request: its head against where it left its base,
    /// both fetched into dove's refs, with its review threads.
    PullRequest { number: u64 },
}

impl Source {
    fn compare(&self) -> GitCompare {
        match self.clone() {
            Source::WorkingTree => GitCompare::WorkingTree,
            Source::Staged => GitCompare::Staged,
            Source::Local => GitCompare::Local,
            Source::Commit { id } => GitCompare::Commit(id),
            Source::Branch { head, base } => GitCompare::Branch { head, base },
            Source::Revisions { old, new } => GitCompare::Revisions { old, new },
            Source::PullRequest { number } => {
                let (base, head) = crate::github::pr_refs(number);
                GitCompare::Branch { head, base }
            }
        }
    }

    /// Whether the change moves when the repository does.
    fn is_live(&self) -> bool {
        matches!(self, Source::WorkingTree | Source::Staged | Source::Local)
    }

    /// The name the review of this comparison is kept under.
    fn review_name(&self) -> String {
        match self {
            Source::WorkingTree => "working-tree".to_string(),
            Source::Staged => "staged".to_string(),
            Source::Local => "local".to_string(),
            Source::Commit { id } => format!("commit-{id}"),
            Source::Branch { head, base } => format!("branch-{head}-vs-{base}"),
            Source::Revisions { old, new } => format!("revisions-{old}-vs-{new}"),
            Source::PullRequest { number } => format!("pull-request-{number}"),
        }
    }
}

/// Open the Changes pane on a git change: `{"compare":"working_tree"}`,
/// `{"compare":"commit","id":"a1b2c3d"}`,
/// `{"compare":"branch","head":"feat/x","base":"main"}`,
/// `{"compare":"pull_request","number":142}`. `root` is the repository when
/// it is not the project's.
#[derive(Action, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[action(namespace = dove)]
pub struct OpenChanges {
    #[serde(flatten)]
    pub source: Source,
    #[serde(default)]
    pub root: Option<PathBuf>,
}

impl gpui_kit::private::schemars::JsonSchema for OpenChanges {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "OpenChanges".into()
    }

    fn json_schema(_: &mut gpui_kit::private::schemars::SchemaGenerator) -> gpui_kit::private::schemars::Schema {
        gpui_kit::private::schemars::json_schema!({
            "type": "object",
            "required": ["compare"],
            "properties": {
                "compare": { "enum": ["working_tree", "staged", "local", "commit", "branch", "revisions", "pull_request"] },
                "id": { "type": "string" },
                "head": { "type": "string" },
                "base": { "type": "string" },
                "old": { "type": "string" },
                "new": { "type": "string" },
                "number": { "type": "integer", "minimum": 1 },
                "root": { "type": "string" }
            }
        })
    }
}

pub struct ChangesView {
    deps: PaneDeps,
    focus_handle: FocusHandle,
    /// What a saved layout brings back; `None` for a change that cannot be
    /// named (an agent's).
    source: Option<OpenChanges>,
    set: Entity<ChangeSet>,
    surface: Entity<DiffSurface>,
    /// The layout last picked, as the settings remember it.
    split: bool,
    /// The agent's change shown, when it was picked in the source menu.
    agent: Option<(WeakEntity<AgentSession>, Who)>,
    /// While the pane shows a session's change as its lead's alone: the
    /// session is watched for the first work it hands out.
    _grows: Option<Subscription>,
    /// What the repository offers to compare, as last read.
    sources: sources::GitSources,
    loading_sources: Option<Task<()>>,
    /// The fields that name two revisions, while they are open.
    form: Option<bar::RevisionsForm>,
    /// The files panel at the left.
    tree: tree::FilesTree,
    _tree_filter: Subscription,
    _subscriptions: Vec<Subscription>,
    /// The threads of the change on show.
    review: Entity<ReviewThreads>,
    _review: Vec<Subscription>,
    /// The pull request shown, with GitHub's threads in place of the
    /// review's.
    pr: Option<(Entity<PrReview>, Vec<Subscription>)>,
}

impl ChangesView {
    /// The pane on a git change.
    pub fn git(deps: PaneDeps, open: OpenChanges, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let set = Self::git_set(&deps, &open, cx);
        Self::new(deps, set, Some(open), window, cx)
    }

    fn git_set(deps: &PaneDeps, open: &OpenChanges, cx: &mut Context<Self>) -> Entity<ChangeSet> {
        let project = deps.project.read(cx);
        let root = open.root.clone().unwrap_or_else(|| project.git_root().unwrap_or(project.root()).to_path_buf());
        let compare = open.source.compare();
        cx.new(|cx| ChangeSet::git(root, compare, cx))
    }

    /// The pane on any change set.
    pub fn new(deps: PaneDeps, set: Entity<ChangeSet>, source: Option<OpenChanges>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let split = Settings::load().changes_split;
        let surface = Self::surface(&deps, &set, split, None, cx);
        let subscriptions = Self::follow(&deps, &set, &surface, window, cx);
        let (review, review_subscriptions) = Self::review_for(&deps, &set, source.as_ref(), &surface, window, cx);
        let pr = Self::pr_for(&deps, &set, source.as_ref(), &surface, window, cx);
        let (tree, tree_filter) = tree::FilesTree::new(window, cx);
        let mut this = Self {
            deps,
            focus_handle: cx.focus_handle(),
            source,
            set,
            surface,
            split,
            agent: None,
            _grows: None,
            sources: sources::GitSources::default(),
            loading_sources: None,
            form: None,
            tree,
            _tree_filter: tree_filter,
            _subscriptions: subscriptions,
            review,
            _review: review_subscriptions,
            pr,
        };
        this.load_sources(cx);
        this
    }

    /// The review of `set`, drawn on `surface`, and kept where its source
    /// keeps reviews: beside the repository for a git comparison, beside
    /// the session for an agent's change.
    fn review_for(
        deps: &PaneDeps,
        set: &Entity<ChangeSet>,
        source: Option<&OpenChanges>,
        surface: &Entity<DiffSurface>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<ReviewThreads>, Vec<Subscription>) {
        let store = Self::review_store(deps, set, source, cx);
        let root = deps.project.read(cx).root().to_path_buf();
        let review = cx.new(|cx| ReviewThreads::new(set.clone(), surface, store, root, cx));
        let slots = review.read(cx).host_slots(review.downgrade());
        surface.update(cx, |surface, cx| surface.set_host(Some(slots), cx));
        let subscriptions = vec![
            cx.observe(&review, |_, _, cx| cx.notify()),
            cx.subscribe_in(&review, window, |this, _, event: &ReviewEvent, window, cx| match event {
                ReviewEvent::Notice(text) => crate::workspace::notify(window, cx, NoticeLevel::Info, text.clone()),
                // After this pane's update: the workspace reads its panes.
                ReviewEvent::Watch(session, worker) => {
                    let (workspace, session, worker) = (this.deps.workspace.clone(), session.clone(), worker.clone());
                    window.defer(cx, move |window, cx| {
                        let _ = workspace.update(cx, |workspace, cx| workspace.open_agent_chat(session, worker, window, cx));
                    });
                }
            }),
        ];
        (review, subscriptions)
    }

    /// A pull request's threads and drafts in the surface, in place of the
    /// local review: `None` for any other source.
    fn pr_for(
        deps: &PaneDeps,
        set: &Entity<ChangeSet>,
        source: Option<&OpenChanges>,
        surface: &Entity<DiffSurface>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<(Entity<PrReview>, Vec<Subscription>)> {
        let open = source?;
        let Source::PullRequest { number } = open.source else {
            return None;
        };
        let project = deps.project.read(cx);
        let root = open.root.clone().unwrap_or_else(|| project.git_root().unwrap_or(project.root()).to_path_buf());
        let pr = cx.new(|cx| PrReview::new(root, number, set.clone(), surface, cx));
        let slots = pr.read(cx).host_slots(pr.downgrade());
        surface.update(cx, |surface, cx| surface.set_host(Some(slots), cx));
        let subscriptions = vec![
            cx.observe(&pr, |_, _, cx| cx.notify()),
            cx.subscribe_in(&pr, window, |this, _, event: &PrEvent, window, cx| match event {
                PrEvent::Notice(text) => crate::workspace::notify(window, cx, NoticeLevel::Info, text.clone()),
                PrEvent::OpenSubmit => this.open_pr_submit(window, cx),
            }),
        ];
        Some((pr, subscriptions))
    }

    /// The pull request's Submit review popover (once it is read).
    pub fn open_pr_submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((pr, _)) = &self.pr {
            pr.update(cx, |pr, cx| pr.open_submit(window, cx));
        }
    }

    fn review_store(deps: &PaneDeps, set: &Entity<ChangeSet>, source: Option<&OpenChanges>, cx: &mut App) -> Option<Store> {
        if let Some(open) = source {
            // A pull request's review is GitHub's ([`PrReview`]).
            if matches!(open.source, Source::PullRequest { .. }) {
                return None;
            }
            let project = deps.project.read(cx);
            let root = open.root.clone().unwrap_or_else(|| project.git_root().unwrap_or(project.root()).to_path_buf());
            return Store::beside_repository(&root, &open.source.review_name());
        }
        let (session, who) = set.read(cx).agent_session().map(|(session, who)| (session.clone(), who.clone()))?;
        Some(review::agent_store(&session, &who, cx))
    }

    /// The rows of `set` in the layout last picked, with names looked up
    /// through the project's language servers. `before`: the surface it
    /// takes the place of, whose wrapping and whitespace choices carry over.
    fn surface(
        deps: &PaneDeps,
        set: &Entity<ChangeSet>,
        split: bool,
        before: Option<(bool, bool)>,
        cx: &mut Context<Self>,
    ) -> Entity<DiffSurface> {
        let lookups = Lookups { root: deps.project.read(cx).root().to_path_buf(), workspace: deps.workspace.clone() };
        let view = cx.weak_entity();
        cx.new(|cx| {
            let mut surface = DiffSurface::new(set.clone(), cx);
            surface.set_lookups(Some(lookups), cx);
            surface.set_empty_slot(Some(std::rc::Rc::new(move |_, cx| Self::compare_else(view.clone(), cx))));
            if split {
                surface.set_mode(Mode::Split, cx);
            }
            if let Some((wraps, hides_whitespace)) = before {
                surface.set_wrap(wraps, cx);
                surface.set_hide_whitespace(hides_whitespace, cx);
            }
            surface
        })
    }

    /// The layout was switched: the next change opens the same way, in this
    /// run and the next.
    fn remember_layout(&mut self, cx: &mut Context<Self>) {
        let split = self.surface.read(cx).mode() == Mode::Split;
        if split == self.split {
            return;
        }
        self.split = split;
        let mut stored = Settings::load();
        stored.changes_split = split;
        if let Err(err) = stored.save() {
            log::warn!("could not save the diff layout: {err:#}");
        }
    }

    /// The session whose change this pane was opened on handed work to a
    /// worker: its change is everyone's now. The pane shows that, unless
    /// comments were written here: those stay in sight, and the user is
    /// told where everyone's change is.
    fn session_grew(&mut self, session: &Entity<AgentSession>, added: std::ops::Range<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let handed_out = session.read(cx).items().get(added).is_some_and(|items| crate::changes::session_who(items) == Who::Everyone);
        if !handed_out {
            return;
        }
        self._grows = None;
        let commented = {
            let review = self.review.read(cx);
            !review.review().threads().is_empty() || review.is_writing(window, cx)
        };
        match sources::grown(commented) {
            sources::Grown::ShowEveryone => self.show_agent(session.clone(), Who::Everyone, Span::Session, window, cx),
            sources::Grown::Tell => {
                let lead = session.read(cx).info().name.clone();
                let text = format!(
                    "{lead} handed work to a worker. This is still {lead}'s own change, where your comments are; {lead} and its workers' change is in the menu above the diff."
                );
                crate::workspace::notify(window, cx, NoticeLevel::Info, text);
            }
        }
    }

    fn follow(
        deps: &PaneDeps,
        set: &Entity<ChangeSet>,
        surface: &Entity<DiffSurface>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Subscription> {
        vec![
            cx.observe(set, |_, _, cx| cx.notify()),
            cx.subscribe(set, |this, _, event: &ChangeSetEvent, cx| this.on_set(event, cx)),
            cx.subscribe_in(surface, window, Self::on_surface),
            // A change of the working tree or the index is read again when
            // the repository moves; history does not move.
            cx.subscribe(&deps.project, |this, _, event: &ProjectEvent, cx| {
                // While a file is edited in the diff its own writes move the
                // repository; the change is read again when that ends. Until
                // then that file is what is looked at, whenever the
                // repository moved or the poll ran: another program may have
                // written it.
                let editing = this.surface.read(cx).editing_file().is_some();
                if editing && matches!(event, ProjectEvent::GitChanged | ProjectEvent::Tick) {
                    this.surface.update(cx, |surface, cx| surface.check_edited_file(cx));
                }
                if !matches!(event, ProjectEvent::GitChanged) {
                    return;
                }
                if !editing && this.source.as_ref().is_some_and(|open| open.source.is_live()) {
                    this.set.update(cx, |set, cx| set.refresh(cx));
                }
                // Another branch, another commit: the menu offers other things.
                this.load_sources(cx);
            }),
        ]
    }

    /// Show another git change in this pane.
    pub fn open(&mut self, open: OpenChanges, window: &mut Window, cx: &mut Context<Self>) {
        let set = Self::git_set(&self.deps, &open, cx);
        self.show(set, Some(open), window, cx);
    }

    /// The pane on the edits `span` of `who`'s change in `session` (every
    /// edit: [`Span::Session`]), where its review is written and sent.
    pub fn agent(deps: PaneDeps, session: Entity<AgentSession>, who: Who, span: Span, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let set = cx.new(|cx| ChangeSet::agent(session.clone(), who.clone(), span, cx));
        let mut this = Self::new(deps, set, None, window, cx);
        this.agent = Some((session.downgrade(), who));
        this
    }

    /// The pane on everything `session` did: its lead's change, or
    /// everyone's once it has handed work out ([`crate::changes::session_who`]).
    pub fn session(deps: PaneDeps, session: Entity<AgentSession>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let who = crate::changes::session_who(session.read(cx).items());
        let mut this = Self::agent(deps, session.clone(), who, Span::Session, window, cx);
        this.grows_with(&session, window, cx);
        this
    }

    /// Show everything `session` did in this pane ([`Self::session`]).
    pub fn show_session(&mut self, session: Entity<AgentSession>, window: &mut Window, cx: &mut Context<Self>) {
        let who = crate::changes::session_who(session.read(cx).items());
        self.show_agent(session.clone(), who, Span::Session, window, cx);
        self.grows_with(&session, window, cx);
    }

    fn grows_with(&mut self, session: &Entity<AgentSession>, window: &mut Window, cx: &mut Context<Self>) {
        if self.agent.as_ref().is_some_and(|(_, who)| *who == Who::Lead) {
            self._grows = Some(cx.subscribe_in(session, window, |this, session, event: &crate::agents::AgentSessionEvent, window, cx| {
                if let crate::agents::AgentSessionEvent::ItemsAdded(added) = event {
                    this.session_grew(session, added.clone(), window, cx);
                }
            }));
        }
    }

    /// Show the edits `span` of `who`'s change in `session` in this pane.
    pub fn show_agent(&mut self, session: Entity<AgentSession>, who: Who, span: Span, window: &mut Window, cx: &mut Context<Self>) {
        let set = cx.new(|cx| ChangeSet::agent(session.clone(), who.clone(), span, cx));
        self.show(set, None, window, cx);
        self.agent = Some((session.downgrade(), who));
    }

    /// Show another change set in this pane.
    pub fn show(&mut self, set: Entity<ChangeSet>, source: Option<OpenChanges>, window: &mut Window, cx: &mut Context<Self>) {
        let focused = self.surface.focus_handle(cx).contains_focused(window, cx);
        let before = {
            let surface = self.surface.read(cx);
            (surface.wraps(), surface.hides_whitespace())
        };
        self.surface = Self::surface(&self.deps, &set, self.split, Some(before), cx);
        self._subscriptions = Self::follow(&self.deps, &set, &self.surface, window, cx);
        (self.review, self._review) = Self::review_for(&self.deps, &set, source.as_ref(), &self.surface, window, cx);
        self.pr = Self::pr_for(&self.deps, &set, source.as_ref(), &self.surface, window, cx);
        self.set = set;
        self.source = source;
        self.agent = None;
        self._grows = None;
        self.tree.files_changed();
        if focused {
            self.surface.focus_handle(cx).focus(window, cx);
        }
        cx.notify();
    }

    fn on_surface(&mut self, _: &Entity<DiffSurface>, event: &SurfaceEvent, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.deps.workspace.clone();
        match event.clone() {
            // After this pane's update: the workspace reads its panes.
            SurfaceEvent::Open { path, line, column } => window.defer(cx, move |window, cx| {
                let _ = workspace.update(cx, |workspace, cx| workspace.open_file_at(path, line, column, window, cx));
            }),
            SurfaceEvent::Reveal(path) => window.defer(cx, move |window, cx| {
                let _ = workspace.update(cx, |workspace, cx| workspace.pin_files(&path, window, cx));
            }),
            SurfaceEvent::Notice(text) => crate::workspace::notify(window, cx, NoticeLevel::Info, text),
            SurfaceEvent::State => {
                self.remember_layout(cx);
                cx.notify();
            }
            SurfaceEvent::InView => cx.notify(),
            // Nothing in the pane's own chrome shows the selection yet.
            SurfaceEvent::Selection => {}
            // What a save in a file pane runs: the repository is looked at
            // again, and a save that was asked for builds and tests.
            SurfaceEvent::Saved { path, asked } => {
                self.deps.project.update(cx, |project, cx| project.refresh_git(cx));
                if asked {
                    let root = self.deps.project.read(cx).root().to_path_buf();
                    super::build::file_saved(root, cx);
                    super::tests::file_saved(&path, cx);
                }
            }
            SurfaceEvent::Comment { file, side, lines } => self.comment_on(file, side, lines, window, cx),
        }
    }

    /// Comment on lines: a draft of the pull request's review, else a
    /// thread of the local review.
    fn comment_on(
        &mut self,
        file: crate::changes::FileId,
        side: dove_diff::Side,
        lines: std::ops::Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match &self.pr {
            Some((pr, _)) => pr.update(cx, |pr, cx| pr.comment_on(file, side, lines, window, cx)),
            None => self.review.update(cx, |review, cx| review.comment_on(file, side, lines, window, cx)),
        }
    }

    /// `C`: comment on the selected lines, the line under the pointer, or
    /// the change the keys are on.
    fn comment_here(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((file, side, lines)) = self.surface.read(cx).comment_target() else {
            return;
        };
        self.surface.update(cx, |surface, cx| surface.set_selection(None, cx));
        self.comment_on(file, side, lines, window, cx);
    }
}

impl EventEmitter<PanelEvent> for ChangesView {}

impl Focusable for ChangesView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.surface.focus_handle(cx)
    }
}

impl BasePanel for ChangesView {
    fn panel_name(&self) -> &'static str {
        PANEL_NAME
    }

    /// Closing the view keeps its file tree's width for the next one.
    fn on_removed(&mut self, _: &mut Window, _: &mut Context<Self>) {
        self.remember_tree();
    }

    fn dump(&self, _: &App) -> PanelState {
        match &self.source {
            Some(open) => panel_state(PANEL_NAME, open),
            None => PanelState::new(PANEL_NAME),
        }
    }
}

impl Panel for ChangesView {
    fn tab_name(&self, cx: &App) -> Option<SharedString> {
        if let Some((pr, _)) = &self.pr {
            return Some(format!("PR {}", pr.read(cx).label()).into());
        }
        Some(format!("Changes: {}", self.set.read(cx).title()).into())
    }

    /// "Changes" (or "Pull request"), how many files, and what they add
    /// and remove.
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let set = self.set.read(cx);
        let files = set.files().len();
        let counts = set.counts();
        let (icon, color, name) = if self.pr.is_some() {
            (IconName::GitPullRequest, t.status_done, "Pull request")
        } else {
            (IconName::GitCompare, t.accent, "Changes")
        };
        h_flex()
            .gap(px(8.))
            .child(tile(icon, color))
            .child(div().font_weight(FontWeight::MEDIUM).child(name))
            // A change without files has nothing to count.
            .when(files > 0, |this| {
                this.child(div().text_size(px(12.)).text_color(t.text_muted).child(if files == 1 {
                    "1 file".to_string()
                } else {
                    format!("{} files", count_label(files))
                }))
                .child(super::diff_surface::counts(counts.added, counts.removed, 11.5, &t))
            })
    }

    /// How far through the change the reader is: the changes kept of an
    /// agent's change, and the files viewed.
    fn title_suffix(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let t = tokens(cx);
        let set = self.set.read(cx);
        let files = set.files().len();
        if files == 0 {
            return None;
        }
        let keeps = set.actions() == Actions::KeepUndo;
        let surface = self.surface.read(cx);
        let viewed = surface.viewed_count().min(files);
        let (kept, changes) = surface.kept_counts();
        let done = super::ease(
            super::ease_id("changes-viewed", cx.entity_id().as_u64()),
            viewed as f32 / files as f32,
            std::time::Duration::from_millis(200),
            window,
            cx,
        );
        let quiet = |text: String| div().flex_none().text_size(px(12.)).text_color(t.text_secondary).child(text);
        Some(
            h_flex()
                .flex_none()
                .gap(px(9.))
                .when(keeps && changes > 0, |this| {
                    this.child(Icon::new(IconName::CheckCheck).size(px(13.)).text_color(t.status_done).flex_none())
                        .child(quiet(format!(
                            "{} of {} kept",
                            count_label(kept),
                            if changes == 1 { "1 change".to_string() } else { format!("{} changes", count_label(changes)) }
                        )))
                        .child(div().flex_none().w(px(1.)).h(px(14.)).bg(t.text.opacity(0.1)))
                })
                .child(
                    div()
                        .flex_none()
                        .w(px(64.))
                        .h(px(4.))
                        .rounded(px(2.))
                        .bg(t.text.opacity(0.08))
                        .child(div().h_full().w(px(64. * done.clamp(0., 1.))).rounded(px(2.)).bg(t.status_done)),
                )
                .child(quiet(format!(
                    "{} of {} viewed",
                    count_label(viewed),
                    if files == 1 { "1 file".to_string() } else { format!("{} files", count_label(files)) }
                ))),
        )
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        Some(PanelControl::Menu)
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Render for ChangesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let files = (!self.tree.hidden).then(|| self.files_panel(window, cx));
        let bar = if self.pr.is_some() {
            div().into_any_element()
        } else {
            self.review.update(cx, |review, cx| review.bar(cx)).into_any_element()
        };
        h_flex()
            .id("dove-changes")
            .map(|pane| ReviewThreads::keys(&self.review, pane))
            .track_focus(&self.focus_handle)
            .size_full()
            .items_start()
            .font_family(t.ui_font.clone())
            .text_color(t.text)
            .on_action(cx.listener(|this, _: &FilterFiles, window, cx| this.focus_filter(window, cx)))
            .on_action(cx.listener(|this, _: &review::CommentHere, window, cx| this.comment_here(window, cx)))
            // The files panel's edge is dragged across the whole pane.
            .on_drag_move::<tree::ResizeTree>(cx.listener(|this, event: &DragMoveEvent<tree::ResizeTree>, _, cx| {
                this.resize_tree(event.event.position.x - event.bounds.origin.x, cx);
            }))
            .on_drop(cx.listener(|this, _: &tree::ResizeTree, _, _| this.remember_tree()))
            .children(files)
            .child(match self.pr.as_ref().map(|(pr, _)| pr.clone()) {
                // A pull request: its header over the diff, the Submit
                // review popover under the header's button.
                Some(pr) => {
                    let header = pr.update(cx, |pr, cx| pr.header(window, cx));
                    let popover = pr.update(cx, |pr, cx| pr.popover(cx));
                    v_flex()
                        .relative()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .child(header)
                        .child(div().flex_1().min_h_0().child(self.surface.clone()))
                        .children(popover)
                }
                None => v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(self.compare_bar(cx))
                    .child(div().flex_1().min_h_0().child(self.surface.clone()))
                    .child(bar),
            })
    }
}
