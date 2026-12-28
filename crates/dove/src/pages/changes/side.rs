//! The right column: History (what is not committed yet, the commits with
//! who made them and which agents helped, what waits on the remote with
//! Pull, the pull requests under it, and Fetch), Branches (switch, make,
//! delete) and Pull requests (with a pre-review by AI, posted only when you
//! choose).

use std::{collections::HashMap, sync::Arc, time::SystemTime};

use dove_git::{log::CommitInfo, sync::Branches};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    input::{Input, InputState},
    tooltip::{ManagedTooltipExt as _, Tooltip},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    ChangesPage, Group, Mode,
    ai::{self, Finding, FindingKind},
    files::{empty_note, link},
    menu::{Item, Row},
    model::{self, Mine},
    opened::Opened,
    sight::Sight,
};
use crate::{
    github::{self, GhError, Inbox, PrSummary, ReviewEvent},
    kit::{Btn, Control as _, Role, role_icon, section_label},
    theme::{Tokens, tokens, with_alpha},
};

/// Fixed height of one rail row in History (8px top stem + 10px dot + 30px bottom stem).
const RAIL_ROW_HEIGHT: f32 = 48.;
/// Fixed height of one branch row in Branches.
const BRANCH_ROW_HEIGHT: f32 = 30.;
/// Overscan above and below the viewport for History and Branches lists.
const SIDE_OVERSCAN: f32 = 400.;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    History,
    Branches,
    PullRequests,
}

/// The pull requests, as far as they are read.
#[derive(Clone, Default)]
pub enum Prs {
    #[default]
    NotRead,
    Reading,
    Read(Arc<Inbox>),
    Failed(GhError),
}

/// A pull request's pre-review.
#[derive(Clone)]
pub enum PreReview {
    Running,
    Found(Vec<Finding>),
    Failed(SharedString),
    Posted,
}

pub struct SideState {
    pub tab: Tab,
    /// The history of one file (and line) only.
    pub file: Option<(String, Option<u32>)>,
    pub hovered: Option<SharedString>,
    pub branches: Option<Result<Arc<Branches>, SharedString>>,
    branches_task: Option<Task<()>>,
    pub branch_query: Entity<InputState>,
    /// Making a branch: its name, and the commit it starts from.
    pub new_branch: Option<Option<String>>,
    pub new_branch_name: Entity<InputState>,
    /// Why git refused the name last tried, until it is edited.
    pub new_branch_error: Option<SharedString>,
    pub filter: Entity<InputState>,
    pub filtering: bool,
    /// How many commits History lists: "Show more" adds [`repo::HISTORY`].
    pub history: usize,
    pub prs: Prs,
    prs_task: Option<Task<()>>,
    /// When the pull requests were last asked for.
    prs_asked: Option<std::time::Instant>,
    /// Waiting for the sign-in started in a terminal to finish.
    pub signing_in: bool,
    pub prereview: HashMap<u64, PreReview>,
    /// The size of each pull request pre-reviewed, from the diff it read.
    pub pr_sizes: HashMap<u64, model::DiffSize>,
    pub fetching: bool,
    /// The Pull requests tab's Mine / To review / All.
    pub prs_filter: usize,
    /// Stashes, a comparison, and the question asked before a switch, a
    /// pull or a new pull request.
    pub work: super::branchwork::Work,
    pub history_scroll: ScrollHandle,
    pub branches_scroll: ScrollHandle,
}

impl SideState {
    pub fn new(window: &mut Window, cx: &mut Context<ChangesPage>) -> Self {
        Self {
            tab: Tab::History,
            file: None,
            hovered: None,
            branches: None,
            branches_task: None,
            branch_query: cx.new(|cx| InputState::new(window, cx).placeholder("Find a branch")),
            new_branch: None,
            new_branch_name: cx.new(|cx| InputState::new(window, cx).placeholder("Name the branch")),
            new_branch_error: None,
            filter: cx.new(|cx| InputState::new(window, cx).placeholder("Filter commits")),
            filtering: false,
            history: super::repo::HISTORY,
            prs: Prs::NotRead,
            prs_task: None,
            prs_asked: None,
            signing_in: false,
            prereview: HashMap::new(),
            pr_sizes: HashMap::new(),
            fetching: false,
            prs_filter: 0,
            work: super::branchwork::Work::default(),
            history_scroll: ScrollHandle::new(),
            branches_scroll: ScrollHandle::new(),
        }
    }
}

/// How often, and how many times, a sign-in started from the Pull
/// requests tab is checked for: ten minutes.
const SIGN_IN_EVERY: std::time::Duration = std::time::Duration::from_secs(3);
const SIGN_IN_CHECKS: usize = 200;

/// Pull requests read this recently are not read again when the window
/// comes to the front.
const PRS_FRESH: std::time::Duration = std::time::Duration::from_secs(60);

impl ChangesPage {
    pub(super) fn render_side(&mut self, groups: &[Group], mine: &[Mine], window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        // Settings › Git and GitHub › Show pull requests in Changes.
        let show_prs = self.shows_prs();
        if !show_prs && self.side.tab == Tab::PullRequests {
            self.side.tab = Tab::History;
        }
        if show_prs && matches!(self.side.prs, Prs::NotRead) {
            self.read_prs(cx);
        }
        if self.side.tab == Tab::Branches && self.side.branches.is_none() {
            self.read_branches(cx);
        }
        let body = match self.side.tab {
            Tab::History => self.render_history(groups, mine, &t, window, cx),
            Tab::Branches => self.render_branches(&t, window, cx),
            Tab::PullRequests => self.render_prs_tab(&t, cx),
        };
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(t.chrome_bg)
            .child(self.render_tabs(&t, cx))
            .child(body)
            .when(self.side.tab == Tab::History, |this| this.child(self.render_fetch_footer(&t, cx)))
            .into_any_element()
    }

    fn render_tabs(&self, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let prs = match &self.side.prs {
            Prs::Read(inbox) => Some(inbox.mine.len() + inbox.review_requested.len()).filter(|n| *n > 0),
            _ => None,
        };
        let tab = |id: &'static str, label: &'static str, tab: Tab, count: Option<usize>, cx: &mut Context<Self>| {
            let on = self.side.tab == tab;
            div()
                .id(id)
                .control(accesskit::Role::Tab, label, t)
                .aria_selected(on)
                .flex()
                .items_center()
                .gap(px(5.))
                .h(px(23.))
                .px(px(10.))
                .rounded(px(6.))
                .text_size(px(12.5))
                .cursor_pointer()
                .when(on, |this| this.bg(t.surface_active).font_weight(FontWeight::MEDIUM).text_color(t.text))
                .when(!on, |this| this.text_color(t.text_secondary).hover(|this| this.text_color(t.text)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.side.tab = tab;
                    if tab == Tab::Branches {
                        this.side.branches = None;
                    }
                    // Shown again: read again (new review requests, comments).
                    if tab == Tab::PullRequests && !this.side.signing_in && !matches!(this.side.prs, Prs::Reading) {
                        this.side.prs = Prs::NotRead;
                    }
                    cx.notify();
                }))
                .child(label)
                .when_some(count, |this, count| {
                    this.child(div().text_size(px(11.5)).font_weight(FontWeight::NORMAL).text_color(t.text_muted).child(count.to_string()))
                })
        };
        let filtering = self.side.filtering || self.side.file.is_some();
        // Nothing to filter: no commits yet, or the pull requests asking
        // for a sign-in.
        let unborn = self.snapshot.as_ref().is_some_and(|snapshot| snapshot.unborn);
        let signed_out = self.side.tab == Tab::PullRequests && matches!(self.side.prs, Prs::Failed(GhError::SignedOut | GhError::Missing));
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .h(px(44.))
            .px(px(10.))
            .border_b_1()
            .border_color(t.border_subtle)
            .child(
                div()
                    .flex()
                    .gap(px(2.))
                    .child(tab("changes-tab-history", "History", Tab::History, None, cx))
                    .child(tab("changes-tab-branches", "Branches", Tab::Branches, None, cx))
                    .when(self.shows_prs(), |this| this.child(tab("changes-tab-prs", "Pull requests", Tab::PullRequests, prs, cx))),
            )
            .child(div().flex_1())
            .when(!unborn && !signed_out, |this| {
                this.child(
                    div()
                        .id("changes-filter")
                        .control(accesskit::Role::Button, "Filter commits", t)
                        .aria_toggled(if filtering { accesskit::Toggled::True } else { accesskit::Toggled::False })
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(22.))
                        .rounded(px(5.))
                        .cursor_pointer()
                        .when(filtering, |this| this.bg(t.surface_active))
                        .hover(|this| this.bg(t.surface_hover))
                        .managed_tooltip_at(gpui_kit::component::Placement::Bottom, |window, cx| {
                            Tooltip::new("Filter commits").build(window, cx)
                        })
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.side.tab = Tab::History;
                            if this.side.file.take().is_some() {
                                this.read_repo(cx);
                            }
                            this.side.filtering = !this.side.filtering;
                            if this.side.filtering {
                                this.side.filter.update(cx, |input, cx| input.focus(window, cx));
                            } else {
                                this.side.filter.update(cx, |input, cx| input.set_value("", window, cx));
                            }
                            cx.notify();
                        }))
                        .child(Icon::new(IconName::Funnel).size(px(15.)).text_color(if filtering { t.text } else { t.text_secondary })),
                )
            })
    }

    fn render_history(&mut self, groups: &[Group], mine: &[Mine], t: &Tokens, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(snapshot) = self.snapshot.clone() else {
            return div()
                .flex()
                .flex_col()
                .gap(px(10.))
                .p(px(14.))
                .flex_1()
                .children((0..5usize).map(|ix| {
                    crate::kit::skeleton(("changes-history-skeleton", ix), relative(0.5 + (ix % 3) as f32 * 0.15).into(), 10., t, cx)
                }))
                .into_any_element();
        };
        let mut list =
            div().id("changes-history").flex().flex_col().flex_1().min_h_0().overflow_y_scroll().track_scroll(&self.side.history_scroll);
        if self.side.filtering {
            list = list.child(
                div().pt(px(10.)).pb(px(4.)).px(px(10.)).child(
                    crate::kit::field(t)
                        .h(px(28.))
                        .px(px(10.))
                        .gap(px(7.))
                        .rounded(px(7.))
                        .child(Icon::new(IconName::Search).size(px(14.)).text_color(t.text_muted))
                        .child(div().flex_1().child(Input::new(&self.side.filter).appearance(false).px_0().py_0().text_size(px(12.5)))),
                ),
            );
        }
        if let Some((file, line)) = &self.side.file {
            let what = match line {
                Some(line) => format!("History of {file}, line {line}"),
                None => format!("History of {file}"),
            };
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .py(px(8.))
                    .px(px(14.))
                    .bg(t.surface_subtle)
                    .child(div().flex_1().min_w_0().truncate().text_size(px(12.)).text_color(t.text_secondary).child(what))
                    .child(link(
                        "changes-history-all",
                        "Show all",
                        t.blue,
                        t,
                        cx.listener(|this, _, _, cx| {
                            this.side.file = None;
                            this.read_repo(cx);
                            cx.notify();
                        }),
                    )),
            );
        }
        // What waits on the remote.
        if !snapshot.incoming.is_empty() && self.side.file.is_none() {
            let count = snapshot.incoming_count;
            let remote = if snapshot.github { "GitHub" } else { "the remote" };
            list = list.child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(8.))
                    .py(px(9.))
                    .pl(px(14.))
                    .pr(px(10.))
                    .bg(with_alpha(t.blue, 0x14))
                    .border_b_1()
                    .border_color(t.border_subtle)
                    .child(Icon::new(IconName::ArrowDown).size(px(12.)).text_color(t.blue))
                    .child(div().flex_1().text_size(px(12.5)).text_color(t.text).child(if count == 1 {
                        format!("1 new commit on {remote}")
                    } else {
                        format!("{count} new commits on {remote}")
                    }))
                    .child(
                        div()
                            .id("changes-pull")
                            .control(accesskit::Role::Button, "Pull", t)
                            .flex()
                            .items_center()
                            .h(px(21.))
                            .px(px(9.))
                            .rounded(px(6.))
                            .bg(t.accent)
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.on_accent)
                            .cursor_pointer()
                            .hover(|this| this.opacity(0.9))
                            .on_click(cx.listener(|this, _, window, cx| this.ask_pull(false, window, cx)))
                            .child("Pull"),
                    ),
            );
        }
        let now = Self::now_unix();
        let query = self.side.filter.read(cx).value().to_lowercase();
        let matches = |commit: &CommitInfo| {
            query.is_empty()
                || commit.summary.to_lowercase().contains(&query)
                || commit.author.to_lowercase().contains(&query)
                || commit.id.starts_with(&query)
        };
        let incoming: Vec<&CommitInfo> =
            if self.side.file.is_none() { snapshot.incoming.iter().filter(|commit| matches(commit)).collect() } else { Vec::new() };
        let uncommitted = self.side.file.is_none() && (!mine.is_empty() || !groups.is_empty());
        let commits: Vec<&CommitInfo> = snapshot.log.iter().filter(|commit| matches(commit)).collect();
        let undone_count = self.undone().len();
        let total = incoming.len() + usize::from(uncommitted) + undone_count + commits.len();
        let scrolled = -f32::from(self.side.history_scroll.offset().y);
        let viewport_h = f32::from(window.viewport_size().height);
        let mut sight = Sight::new(scrolled - 8., viewport_h, SIDE_OVERSCAN);
        let seen = sight.rows_in_sight(total, RAIL_ROW_HEIGHT);
        let incoming_end = incoming.len();
        let uncommitted_end = incoming_end + usize::from(uncommitted);
        let undone_end = uncommitted_end + undone_count;
        for at in seen.clone() {
            let first = at == 0;
            let last = at + 1 == total;
            let row = if at < incoming_end {
                self.commit_row(incoming[at], Node::Incoming, first, last, now, &snapshot, t, cx).into_any_element()
            } else if at < uncommitted_end {
                // The files under "From agents · not kept yet"; a task ready to
                // review is counted on its own row.
                let agents: usize = groups
                    .iter()
                    .filter(|group| group.task.column != crate::tasks::Column::ReadyToReview)
                    .map(|group| group.files.len())
                    .sum();
                rail_row(
                    "changes-uncommitted",
                    Node::Uncommitted,
                    first,
                    last,
                    div().text_size(px(12.5)).text_color(t.text_secondary).child("Not committed yet"),
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .text_size(px(11.5))
                        .text_color(t.text_muted)
                        .child(model::uncommitted(mine.len(), agents))
                        .child(dot_sep(t))
                        .child("now"),
                    t,
                )
                .control(accesskit::Role::Button, "Not committed yet: show the changes", t)
                .cursor_pointer()
                .on_click(cx.listener(|this, _, _, cx| {
                    this.mode = Mode::Changes;
                    cx.notify();
                }))
                .into_any_element()
            } else if at < undone_end {
                let ix = at - uncommitted_end;
                let path = self.undone[ix].path.clone();
                let when = SystemTime::now() - self.undone[ix].at.elapsed();
                let (name, _) = model::name_and_folder(&path);
                rail_row(
                    ("changes-undone", ix),
                    Node::Undone,
                    first,
                    last,
                    div().text_size(px(12.5)).text_color(t.text_secondary).child(format!("Undone changes to {name}")),
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .text_size(px(11.5))
                        .text_color(t.text_muted)
                        .child(model::ago(Self::seconds_since(when)))
                        .child(dot_sep(t))
                        .child(link(
                            ("changes-bring-back", ix),
                            "Bring back",
                            t.blue,
                            t,
                            cx.listener(move |this, _, window, cx| this.bring_back(ix, window, cx)),
                        )),
                    t,
                )
                .into_any_element()
            } else {
                let commit = commits[at - undone_end];
                self.commit_row(
                    commit,
                    if commit.parents.len() > 1 { Node::Merge } else { Node::Commit },
                    first,
                    last,
                    now,
                    &snapshot,
                    t,
                    cx,
                )
                .into_any_element()
            };
            sight.push(RAIL_ROW_HEIGHT, row);
        }
        sight.skip((total - seen.end) as f32 * RAIL_ROW_HEIGHT);
        let graph = div().flex().flex_col().py(px(8.)).children(sight.into_rows());
        if snapshot.unborn {
            let staged = mine.iter().filter(|file| file.staged != model::Staged::No).count();
            list = list.child(
                empty_note(
                    IconName::RotateCcwClock,
                    t.surface_subtle,
                    t.text_secondary,
                    "No commits yet",
                    "This is a new repository. Commit your changes to start the history.",
                    240.,
                    t,
                )
                .pt(px(40.))
                .child(
                    Btn::new("changes-first-commit", model::commit_label(staged.max(mine.len()), false)).primary().on_click(cx.listener(
                        |this, _, window, cx| {
                            this.commit.focus(window, cx);
                        },
                    )),
                ),
            );
        } else {
            list = list.child(graph);
            // More of the history, when there is more than is listed.
            if snapshot.log.len() >= self.side.history {
                list = list.child(div().flex().justify_center().pb(px(8.)).child(link(
                    "changes-history-more",
                    "Show more",
                    t.blue,
                    t,
                    cx.listener(|this, _, _, cx| {
                        this.side.history += super::repo::HISTORY;
                        this.read_repo(cx);
                        cx.notify();
                    }),
                )));
            }
        }
        // The pull requests under the history.
        if self.side.file.is_none()
            && let Prs::Read(inbox) = &self.side.prs
        {
            let prs: Vec<(PrSummary, bool)> =
                inbox.mine.iter().map(|pr| (pr.clone(), true)).chain(inbox.review_requested.iter().map(|pr| (pr.clone(), false))).collect();
            if !prs.is_empty() {
                list = list.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .pt(px(10.))
                        .pb(px(4.))
                        .px(px(14.))
                        .border_t_1()
                        .border_color(t.border_subtle)
                        .child(section_label("Pull requests", t.text_muted)),
                );
                for (pr, mine) in prs {
                    list = list.child(self.pr_row(&pr, mine, false, t, cx));
                }
            }
        }
        list.into_any_element()
    }

    #[allow(clippy::too_many_arguments)] // A row is drawn from its commit, its place on the rail and the repository's state.
    fn commit_row(
        &self,
        commit: &CommitInfo,
        node: Node,
        first: bool,
        last: bool,
        now: i64,
        snapshot: &super::repo::Snapshot,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let id: SharedString = commit.id.clone().into();
        let hovered = self.side.hovered.as_ref() == Some(&id);
        let you = snapshot.me.as_deref().is_some_and(|me| me.eq_ignore_ascii_case(&commit.email));
        let helpers: Vec<Role> =
            snapshot.assisted.get(&commit.id).map(|agents| agents.iter().map(|agent| Role::of_agent(agent)).collect()).unwrap_or_default();
        let who = match (you, helpers.first()) {
            (true, Some(role)) => format!("you, with {}", role.label()),
            (false, Some(role)) => format!("{}, with {}", commit.author, role.label()),
            (true, None) => "you".into(),
            (false, None) => commit.author.clone(),
        };
        let when = model::ago(now.saturating_sub(commit.time));
        let labels: Vec<String> = snapshot
            .refs
            .by_commit
            .get(&commit.id)
            .map(|labels| {
                labels
                    .iter()
                    .filter(|label| !label.head && label.kind == dove_git::log::RefKind::Branch && !snapshot.done.contains(&label.name))
                    .map(|label| label.name.clone())
                    .collect()
            })
            .unwrap_or_default();
        let short: SharedString = commit.short_id().to_string().into();
        let title = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .min_w_0()
            .child(div().min_w_0().truncate().text_size(px(12.5)).text_color(t.text).child(commit.summary.clone()))
            .children(labels.into_iter().take(2).map(|label| {
                div()
                    .flex_none()
                    .px(px(6.))
                    .h(px(13.))
                    .flex()
                    .items_center()
                    .rounded(px(4.))
                    .bg(t.surface_active)
                    .text_size(px(11.))
                    .text_color(t.text_secondary)
                    .child(label)
            }));
        let mut meta = div().flex().items_center().gap(px(6.)).text_size(px(11.5)).text_color(t.text_muted);
        if let Some(role) = helpers.first() {
            meta = meta.child(role_icon(*role, 15., t));
        }
        meta = meta.child(who).child(dot_sep(t));
        meta = if node == Node::Incoming {
            meta.child(div().text_color(t.blue).child(format!("{when} · not pulled")))
        } else {
            meta.child(when)
        };
        meta = meta.child(div().font_family(t.mono_font.clone()).text_size(px(11.)).text_color(t.text_faint).child(short.clone()));
        let open = commit.clone();
        let menu_commit = commit.clone();
        let copy = commit.id.clone();
        rail_row(SharedString::from(format!("commit:{}", commit.id)), node, first, last, title, meta, t)
            .control(accesskit::Role::Button, format!("Commit: {}", commit.summary), t)
            .cursor_pointer()
            .hover(|this| this.bg(t.surface_hover))
            .on_hover(cx.listener({
                let id = id.clone();
                move |this, hovered: &bool, _, cx| {
                    let next = if *hovered {
                        Some(id.clone())
                    } else if this.side.hovered.as_ref() == Some(&id) {
                        None
                    } else {
                        return;
                    };
                    if this.side.hovered != next {
                        this.side.hovered = next;
                        cx.notify();
                    }
                }
            }))
            .on_click(cx.listener(move |this, _, _, cx| this.open_commit(&open, cx)))
            .when(hovered, |this| {
                // Under its open ⋯ menu the icons stay, without their tips.
                let tips = self.menu.is_none();
                this.child(
                    div()
                        .flex()
                        .flex_none()
                        .gap(px(2.))
                        .pt(px(6.))
                        .child(small_icon(
                            ("changes-copy-hash", 0usize),
                            IconName::Copy,
                            13.,
                            tips.then_some("Copy hash"),
                            t,
                            move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copy.clone())),
                        ))
                        .child(small_icon(
                            ("changes-commit-more", 0usize),
                            IconName::Ellipsis,
                            15.,
                            tips.then_some("More"),
                            t,
                            cx.listener(move |this, event: &ClickEvent, _, cx| this.open_commit_menu(&menu_commit, event.position(), cx)),
                        )),
                )
            })
    }

    /// ⋯ on a commit.
    fn open_commit_menu(&mut self, commit: &CommitInfo, at: Point<Pixels>, cx: &mut Context<Self>) {
        let short = commit.short_id().to_string();
        let (show, explain, checkout, branch, revert, copy, github) =
            (commit.clone(), commit.clone(), commit.id.clone(), commit.id.clone(), commit.id.clone(), commit.id.clone(), commit.id.clone());
        let rows = vec![
            Row::Item(
                Item::new("Show changes", move |this, _, _, cx| this.open_commit(&show, cx)).icon(IconName::GitCompare, 12.).keys("Enter"),
            ),
            Row::Item(
                Item::new("Explain this commit", move |this, _, window, cx| {
                    this.open_commit(&explain, cx);
                    this.explain_commit(window, cx);
                })
                .icon(IconName::Sparkles, 13.)
                .color(|t| t.purple),
            ),
            Row::Sep,
            Row::Item(
                Item::new("Check out this commit", move |this, _, window, cx| {
                    let id = checkout.clone();
                    this.run_git("Checking out", move |root| dove_git::sync::check_out_commit(&root, &id), report, window, cx)
                })
                .icon(IconName::GitBranch, 14.),
            ),
            Row::Item(
                Item::new("New branch from here", move |this, _, window, cx| {
                    this.side.tab = Tab::Branches;
                    this.side.new_branch = Some(Some(branch.clone()));
                    this.side.new_branch_name.update(cx, |input, cx| input.focus(window, cx));
                    cx.notify();
                })
                .icon(IconName::GitFork, 13.),
            ),
            Row::Item(
                Item::new("Revert\u{2026}", move |this, _, window, cx| {
                    let id = revert.clone();
                    this.run_git("Reverting", move |root| dove_git::sync::revert(&root, &id).map(drop), report, window, cx)
                })
                .icon(IconName::Undo2, 11.)
                .note("adds a new commit"),
            ),
            Row::Sep,
            Row::Item(
                Item::new("Copy hash", move |_, _, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copy.clone())))
                    .icon(IconName::Copy, 13.)
                    .note(short),
            ),
            Row::Item(
                Item::new("Open on GitHub", move |this, _, window, cx| this.open_on_github(github.clone(), window, cx))
                    .icon(IconName::ExternalLink, 13.),
            ),
        ];
        // From a click on the ⋯: 6px under it, its right edge on the menu's.
        self.open_menu(point(at.x - px(249.), at.y + px(17.)), 260., rows, cx);
    }

    /// Show `commit` in the middle.
    pub(super) fn open_commit(&mut self, commit: &CommitInfo, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else { return };
        let opened = Opened::commit(root, commit, cx);
        self.observe_set(&opened.set, cx);
        self.mode = Mode::Opened(opened);
        self.diff.reset();
        cx.notify();
    }

    /// The commit's page on GitHub, through gh.
    fn open_on_github(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else { return };
        let job = cx.background_executor().spawn(async move { github::repo_url(&root) });
        cx.spawn_in(window, async move |_, cx| {
            let repo = job.await;
            let _ = cx.update(|window, cx| match repo {
                Ok(url) => cx.open_url(&format!("{}/commit/{id}", url.trim_end_matches('/'))),
                Err(error) => Self::fail(window, cx, error.to_string()),
            });
        })
        .detach();
    }

    /// Fetched 4 min ago · Fetch. A fetch that failed says so; with no
    /// remote there is nothing to fetch.
    fn render_fetch_footer(&self, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let fetched = self.snapshot.as_ref().and_then(|snapshot| snapshot.fetched);
        let remote = self.snapshot.as_ref().is_none_or(|snapshot| snapshot.remote);
        let words = if self.side.fetching {
            "Fetching\u{2026}".to_string()
        } else if !remote {
            "No remote to fetch from".into()
        } else {
            match fetched {
                Some(fetch) if fetch.ok => format!("Fetched {}", model::ago(Self::seconds_since(fetch.at))),
                Some(fetch) => format!("Fetch failed {}", model::ago(Self::seconds_since(fetch.at))),
                None => "Never fetched".into(),
            }
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .pt(px(8.))
            .pb(px(10.))
            .px(px(14.))
            .border_t_1()
            .border_color(t.border_subtle)
            .child(div().flex_1().text_size(px(11.5)).text_color(t.text_muted).child(words))
            .when(remote, |this| {
                this.child(
                    div()
                        .id("changes-fetch")
                        .control(accesskit::Role::Button, "Fetch", t)
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .cursor_pointer()
                        .hover(|this| this.opacity(0.8))
                        .on_click(cx.listener(|this, _, window, cx| this.fetch(window, cx)))
                        .child(Icon::new(IconName::RefreshCw).size(px(15.)).text_color(t.text_secondary))
                        .child(div().text_size(px(12.)).text_color(t.text_secondary).child("Fetch")),
                )
            })
    }

    pub(super) fn fetch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.side.fetching {
            return;
        }
        self.side.fetching = true;
        self.run_git(
            "Fetching",
            |root| dove_git::stack::fetch(&root),
            |this, result, window, cx| {
                this.side.fetching = false;
                report(this, result, window, cx);
            },
            window,
            cx,
        );
    }

    /// Push; turned away because the remote has commits this branch lacks,
    /// the left column says so and offers Pull, then push (or a push over
    /// them, when they are only commits replaced here). Any other refusal
    /// shows git's own lines.
    pub(super) fn push(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.push_rejected = false;
        self.push_replaces = None;
        self.run_git(
            "Pushing",
            |root| match dove_git::sync::push(&root) {
                Ok(()) => Ok(None),
                Err(error) if dove_git::sync::push_was_rejected(&format!("{error:#}")) => {
                    Ok(Some(dove_git::sync::replaced_upstream(&root)))
                }
                Err(error) => Err(error),
            },
            |this, result, window, cx| {
                this.pushed_hint = false;
                match result {
                    Ok(None) => {}
                    Ok(Some(replaces)) => {
                        this.push_rejected = true;
                        this.push_replaces = replaces;
                        // What waits on the remote, for the message.
                        this.fetch(window, cx);
                    }
                    Err(error) => Self::fail(window, cx, format!("{error:#}")),
                }
            },
            window,
            cx,
        );
    }

    /// Push over the remote's commits that were replaced here (amended,
    /// undone), as long as the remote is still where it was when the push
    /// was turned away.
    pub(super) fn push_replacing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(expected) = self.push_replaces.take() else { return };
        self.push_rejected = false;
        self.run_git(
            "Pushing",
            move |root| dove_git::sync::push_replacing(&root, &expected),
            |this, result, window, cx| {
                this.pushed_hint = false;
                report(this, result, window, cx);
            },
            window,
            cx,
        );
    }

    /// Pull (then push, when `push`). A pull that stops on a conflict shows
    /// the conflict.
    pub(super) fn pull(&mut self, push: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.push_rejected = false;
        self.push_replaces = None;
        // Settings › Git and GitHub › When pulling.
        let mode = self.root.as_deref().map(crate::pages::settings::git::pull_mode).unwrap_or_default();
        self.run_git(
            "Pulling",
            move |root| dove_git::sync::pull(&root, mode),
            move |this, result, window, cx| match result {
                Ok(dove_git::sync::Pulled::Conflicts(_)) => {}
                Ok(_) if push => this.push(window, cx),
                Ok(_) => {}
                Err(error) => Self::fail(window, cx, format!("{error:#}")),
            },
            window,
            cx,
        );
    }

    fn render_branches(&mut self, t: &Tokens, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let making = self.side.new_branch.clone();
        let input = if making.is_some() { &self.side.new_branch_name } else { &self.side.branch_query };
        // Why the name typed can't be made, said under the field as it is
        // typed (or as git said it, once tried).
        let (problem, can_make) = match &making {
            Some(_) => {
                let name = self.side.new_branch_name.read(cx).value().trim().to_string();
                let problem = if name.is_empty() { None } else { self.new_branch_problem(&name) };
                let can_make = !name.is_empty() && problem.is_none();
                (problem.or_else(|| self.side.new_branch_error.clone()), can_make)
            }
            None => (None, false),
        };
        let field = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .pt(px(10.))
            .pb(px(4.))
            .pl(px(14.))
            .pr(px(10.))
            .child(
                crate::kit::field(t)
                    .flex_1()
                    .h(px(28.))
                    .px(px(10.))
                    .gap(px(7.))
                    .rounded(px(7.))
                    .when(problem.is_some(), |this| this.border_color(t.red))
                    .child(
                        Icon::new(if making.is_some() { IconName::GitBranch } else { IconName::Search })
                            .size(px(14.))
                            .text_color(t.text_muted),
                    )
                    .child(div().flex_1().child(Input::new(input).appearance(false).px_0().py_0().text_size(px(12.5)))),
            )
            .child(match making {
                Some(_) => Btn::new("changes-branch-make", "Make")
                    .primary()
                    .disabled(!can_make)
                    .on_click(cx.listener(|this, _, window, cx| this.make_branch(window, cx)))
                    .into_any_element(),
                None => Btn::new("changes-branch-new", "New")
                    .icon(IconName::Plus)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.side.new_branch = Some(None);
                        this.side.new_branch_error = None;
                        this.side.new_branch_name.update(cx, |input, cx| input.focus(window, cx));
                        cx.notify();
                    }))
                    .into_any_element(),
            });
        let has_problem = problem.is_some();
        let top = div().flex().flex_col().flex_none().child(field).when_some(problem, |this, problem| {
            this.child(
                div()
                    .id("changes-branch-problem")
                    .control(accesskit::Role::Label, problem.clone(), t)
                    .pl(px(16.))
                    .pr(px(10.))
                    .pb(px(4.))
                    .text_size(px(11.5))
                    .text_color(t.red)
                    .child(problem),
            )
        });
        let branches = match &self.side.branches {
            None => return div().flex().flex_col().flex_1().child(top).into_any_element(),
            Some(Err(error)) => {
                return div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .child(top)
                    .child(div().p(px(14.)).text_size(px(12.)).text_color(t.text_muted).child(error.clone()))
                    .into_any_element();
            }
            Some(Ok(branches)) => branches.clone(),
        };
        let query = self.side.branch_query.read(cx).value().to_lowercase();
        let matches = |name: &str| query.is_empty() || name.to_lowercase().contains(&query);
        let now = Self::now_unix();
        let mut list = div()
            .id("changes-branches")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.side.branches_scroll)
            .child(top)
            .children(self.render_compare(t, cx))
            .children(self.render_stashes(t, cx));
        let sub = |label: &'static str| {
            div().flex().flex_none().items_center().pt(px(12.)).pb(px(4.)).px(px(14.)).child(section_label(label, t.text_muted))
        };
        let scrolled = -f32::from(self.side.branches_scroll.offset().y);
        let viewport_h = f32::from(window.viewport_size().height);
        let compare_state = self.side.work.compare.as_ref().map(|compare| match &compare.read {
            None => CompareState::Loading,
            Some(Err(_)) => CompareState::Error,
            Some(Ok(comparison)) => CompareState::Files(comparison.files.len()),
        });
        let (mut min_offset, mut max_offset) = branches_header_height_bounds(has_problem, compare_state, self.side.work.stashes.len());
        if let Some(current) = branches.local.iter().find(|branch| branch.current && matches(&branch.name)) {
            let push = self.snapshot.as_ref().map_or(0, |snapshot| snapshot.push);
            list = list.child(sub("Current")).child(branch_row(
                ("changes-branch-current", 0usize),
                IconName::Check,
                &current.name,
                if push > 0 { format!("\u{2191}{push} to push") } else { String::new() },
                true,
                t,
            ));
            min_offset += 30. + BRANCH_ROW_HEIGHT;
            max_offset += 30. + BRANCH_ROW_HEIGHT;
        }
        let local: Vec<_> = branches.local.iter().filter(|branch| !branch.current && matches(&branch.name)).collect();
        if !local.is_empty() {
            list = list.child(sub("Local"));
            min_offset += 30.;
            max_offset += 30.;
            let mut sight = Sight::for_offset_range(scrolled, min_offset, max_offset, viewport_h, SIDE_OVERSCAN);
            let seen = sight.rows_in_sight(local.len(), BRANCH_ROW_HEIGHT);
            for ix in seen.clone() {
                let branch = local[ix];
                // Work left uncommitted in its worktree (a task's) is merged
                // nowhere, whatever its commits say.
                let note = if branch.uncommitted > 0 {
                    format!("not merged · {}", model::files(branch.uncommitted))
                } else if branch.merged {
                    "merged · can delete".to_string()
                } else if branch.behind > 0 {
                    format!(
                        "\u{2193}{} behind {}",
                        branch.behind,
                        branch.upstream.as_deref().and_then(|up| up.split('/').next()).unwrap_or("origin")
                    )
                } else if branch.ahead > 0 {
                    format!("\u{2191}{} to push", branch.ahead)
                } else {
                    model::age(now.saturating_sub(branch.time))
                };
                let id: SharedString = format!("branch:{}", branch.name).into();
                let hovered = self.side.hovered.as_ref() == Some(&id);
                let (name, delete, compare) = (branch.name.clone(), branch.name.clone(), branch.name.clone());
                sight.push(
                    BRANCH_ROW_HEIGHT,
                    // Hovered, its buttons take the note's place, so the name keeps its room.
                    branch_row(
                        ("changes-branch-local", ix),
                        IconName::GitBranch,
                        &branch.name,
                        if hovered { String::new() } else { note },
                        false,
                        t,
                    )
                    .when(hovered, |this| this.bg(t.surface_subtle))
                    .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                        let next = if *hovered {
                            Some(id.clone())
                        } else if this.side.hovered.as_ref() == Some(&id) {
                            None
                        } else {
                            return;
                        };
                        if this.side.hovered != next {
                            this.side.hovered = next;
                            cx.notify();
                        }
                    }))
                    .when(hovered, |this| {
                        this.child(
                            div()
                                .flex()
                                .flex_none()
                                .gap(px(6.))
                                .child(
                                    Btn::new(("changes-branch-compare", ix), "Compare")
                                        .on_click(cx.listener(move |this, _, _, cx| this.compare_with(compare.clone(), cx))),
                                )
                                // A branch whose deleting loses nothing goes at once; otherwise
                                // Delete asks first, naming what goes.
                                .child(Btn::new(("changes-branch-delete", ix), "Delete").on_click(cx.listener(
                                    move |this, event: &ClickEvent, window, cx| {
                                        this.ask_delete_branch(
                                            delete.clone(),
                                            point(event.position().x - px(280.), event.position().y + px(14.)),
                                            window,
                                            cx,
                                        )
                                    },
                                )))
                                .child(
                                    Btn::new(("changes-branch-switch", ix), "Switch").on_click(
                                        cx.listener(move |this, _, window, cx| this.switch_branch(name.clone(), false, window, cx)),
                                    ),
                                ),
                        )
                    })
                    .into_any_element(),
                );
            }
            sight.skip((local.len() - seen.end) as f32 * BRANCH_ROW_HEIGHT);
            list = list.children(sight.into_rows());
            let local_h = local.len() as f32 * BRANCH_ROW_HEIGHT;
            min_offset += local_h;
            max_offset += local_h;
        }
        let remote: Vec<_> = branches.remote.iter().filter(|branch| matches(&branch.name)).collect();
        if !remote.is_empty() {
            list = list.child(sub(if self.snapshot.as_ref().and_then(|snapshot| snapshot.upstream.as_ref()).is_some() {
                "On GitHub"
            } else {
                "On the remote"
            }));
            min_offset += 30.;
            max_offset += 30.;
            let me = self.snapshot.as_ref().and_then(|snapshot| snapshot.me.clone());
            let mut sight = Sight::for_offset_range(scrolled, min_offset, max_offset, viewport_h, SIDE_OVERSCAN);
            let seen = sight.rows_in_sight(remote.len(), BRANCH_ROW_HEIGHT);
            for ix in seen.clone() {
                let branch = remote[ix];
                let author = if me.is_some() { branch.author.clone() } else { String::new() };
                let name = branch.name.clone();
                let mine_branch = branches.local.iter().any(|local| local.upstream.as_deref() == Some(branch.name.as_str()));
                let author =
                    if mine_branch || branch.name.ends_with("/main") || branch.name.ends_with("/master") { String::new() } else { author };
                sight.push(
                    BRANCH_ROW_HEIGHT,
                    branch_row(("changes-branch-remote", ix), IconName::GitBranch, &branch.name, author, false, t)
                        .hover(|this| this.bg(t.surface_hover))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, window, cx| this.switch_branch(name.clone(), true, window, cx)))
                        .into_any_element(),
                );
            }
            sight.skip((remote.len() - seen.end) as f32 * BRANCH_ROW_HEIGHT);
            list = list.children(sight.into_rows());
        }
        list.into_any_element()
    }

    /// Drop the branches read (and any read under way), so Branches reads
    /// them again: after a switch the read before it is stale.
    pub(super) fn forget_branches(&mut self) {
        self.side.branches_task = None;
        self.side.branches = None;
    }

    /// Git's state moved: read the branches again, the list shown keeping
    /// its place until then (or on the next look at Branches).
    pub(super) fn refresh_branches(&mut self, cx: &mut Context<Self>) {
        self.side.branches_task = None;
        if self.side.tab == Tab::Branches {
            self.read_branches(cx);
        } else {
            self.side.branches = None;
        }
    }

    pub(super) fn read_branches(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else { return };
        if self.side.branches_task.is_some() {
            return;
        }
        self.read_stashes(cx);
        let job = cx.background_executor().spawn(async move { dove_git::sync::branches(&root) });
        self.side.branches_task = Some(cx.spawn(async move |this, cx| {
            let branches = job.await;
            let _ = this.update(cx, |this, cx| {
                this.side.branches_task = None;
                this.side.branches = Some(branches.map(Arc::new).map_err(|error| format!("{error:#}").into()));
                cx.notify();
            });
        }));
    }

    fn switch_branch(&mut self, name: String, remote: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.ask_switch(name, remote, false, window, cx);
    }

    /// Why `name` can't be made into a branch: its form, or a branch has it.
    fn new_branch_problem(&self, name: &str) -> Option<SharedString> {
        if matches!(&self.side.branches, Some(Ok(branches)) if branches.local.iter().any(|branch| branch.name == name)) {
            return Some(format!("There's already a branch named {name}.").into());
        }
        dove_git::sync::branch_name_problem(name).map(SharedString::from)
    }

    /// Make the branch named in the field (from the commit asked for). A
    /// name that can't be made keeps the field open with it and says why.
    pub(super) fn make_branch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(start) = self.side.new_branch.clone() else { return };
        let name = self.side.new_branch_name.read(cx).value().trim().to_string();
        if name.is_empty() || self.new_branch_problem(&name).is_some() {
            return;
        }
        self.run_git(
            "Making the branch",
            move |root| dove_git::sync::create_branch(&root, &name, start.as_deref()),
            |this, result, window, cx| match result {
                Ok(()) => {
                    this.side.new_branch = None;
                    this.side.new_branch_error = None;
                    this.side.new_branch_name.update(cx, |input, cx| input.set_value("", window, cx));
                }
                Err(error) => {
                    this.side.new_branch_error = Some(format!("{error:#}").into());
                    this.side.new_branch_name.update(cx, |input, cx| input.focus(window, cx));
                }
            },
            window,
            cx,
        );
    }

    fn render_prs_tab(&mut self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        match self.side.prs.clone() {
            Prs::NotRead | Prs::Reading => div()
                .flex()
                .flex_col()
                .gap(px(10.))
                .p(px(14.))
                .children((0..3usize).map(|ix| crate::kit::skeleton(("changes-pr-skeleton", ix), relative(0.7).into(), 10., t, cx)))
                .into_any_element(),
            Prs::Failed(GhError::SignedOut | GhError::Missing) => div()
                .flex()
                .flex_col()
                .flex_1()
                .child(
                    empty_note(
                        IconName::GitPullRequest,
                        t.surface_subtle,
                        t.text_secondary,
                        "Sign in to see pull requests",
                        "Dove signs in through GitHub CLI (gh), which asks GitHub for access to all your repositories.",
                        250.,
                        t,
                    )
                    .pt(px(40.))
                    .child(div().flex().pt(px(4.)).child(if self.side.signing_in {
                        div()
                            .text_size(px(12.))
                            .text_color(t.text_secondary)
                            .child("Waiting for the sign-in in the terminal\u{2026}")
                            .into_any_element()
                    } else {
                        Btn::new("changes-gh-sign-in", "Sign in with GitHub")
                            .primary()
                            .on_click(cx.listener(|this, _, window, cx| this.sign_in(window, cx)))
                            .into_any_element()
                    }))
                    .child(div().text_size(px(11.5)).text_color(t.text_faint).child("You can still commit and push without it.")),
                )
                .into_any_element(),
            Prs::Failed(error) => div()
                .flex()
                .flex_1()
                .items_center()
                .justify_center()
                .child(
                    empty_note(
                        IconName::GitPullRequest,
                        t.surface_subtle,
                        t.text_secondary,
                        "No pull requests here",
                        &error.to_string(),
                        240.,
                        t,
                    )
                    .child(
                        div()
                            .flex()
                            .pt(px(4.))
                            .child(Btn::new("changes-prs-refresh", "Refresh").on_click(cx.listener(|this, _, _, cx| this.read_prs(cx)))),
                    ),
                )
                .into_any_element(),
            Prs::Read(inbox) => {
                // Mine: open and merged; To review: waiting for you; All.
                let filter = self.side.prs_filter;
                let mut prs: Vec<(PrSummary, bool)> = Vec::new();
                let mut push = |pr: &PrSummary, mine: bool| {
                    if !prs.iter().any(|(seen, _)| seen.number == pr.number) {
                        prs.push((pr.clone(), mine));
                    }
                };
                if filter != 1 {
                    inbox.mine.iter().for_each(|pr| push(pr, true));
                }
                if filter != 0 {
                    inbox.review_requested.iter().for_each(|pr| push(pr, false));
                }
                inbox
                    .merged
                    .iter()
                    .filter(|pr| match filter {
                        0 => pr.author.eq_ignore_ascii_case(&inbox.login),
                        1 => false,
                        _ => true,
                    })
                    .for_each(|pr| push(pr, pr.author.eq_ignore_ascii_case(&inbox.login)));
                let labels: [SharedString; 3] = ["Mine".into(), "To review".into(), "All".into()];
                let bar = div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(8.))
                    .pt(px(10.))
                    .pb(px(8.))
                    .px(px(12.))
                    .child(super::gitkit::seg("changes-prs-filter", &labels, filter, t, {
                        let page = cx.entity().downgrade();
                        move |ix, _, cx| {
                            let _ = page.update(cx, |this, cx| {
                                this.side.prs_filter = ix;
                                cx.notify();
                            });
                        }
                    }))
                    .child(div().flex_1())
                    .child(link("changes-prs-reload", "Refresh", t.text_secondary, t, cx.listener(|this, _, _, cx| this.read_prs(cx))))
                    .child(link("changes-pr-new", "New", t.blue, t, cx.listener(|this, _, window, cx| this.ask_open_pr(window, cx))));
                let body = if prs.is_empty() {
                    let (title, detail) = match filter {
                        0 => ("No pull requests of yours", "Open one from a branch with New."),
                        1 => ("Nothing to review", "Pull requests waiting for your review show here."),
                        _ => ("No pull requests", "Open ones and those merged lately show here."),
                    };
                    div()
                        .flex()
                        .flex_1()
                        .items_center()
                        .justify_center()
                        .child(empty_note(IconName::GitPullRequest, t.surface_subtle, t.text_secondary, title, detail, 240., t))
                        .into_any_element()
                } else {
                    let mut list = div().id("changes-prs").flex().flex_col().flex_1().min_h_0().overflow_y_scroll();
                    for (pr, mine) in prs {
                        list = list.child(self.pr_row(&pr, mine, true, t, cx));
                    }
                    list.into_any_element()
                };
                let foot = div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(8.))
                    .py(px(10.))
                    .px(px(12.))
                    .border_t_1()
                    .border_color(t.border_subtle)
                    .child(Icon::new(IconName::Github).size(px(14.)).text_color(t.text_muted))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(11.5))
                            .text_color(t.text_muted)
                            .child(format!("Uses gh on this computer \u{b7} signed in as {}", inbox.login)),
                    );
                div().flex().flex_col().flex_1().min_h_0().child(bar).child(body).child(foot).into_any_element()
            }
        }
    }

    /// One pull request. `full`: the Pull requests tab's row, opened by a
    /// click, with its pre-review under it.
    fn pr_row(&self, pr: &PrSummary, mine: bool, full: bool, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let merged = pr.merged.is_some();
        let state = if merged { "Merged" } else { model::review_words(pr.review, mine) };
        let state_color = match pr.review {
            _ if merged => t.purple,
            github::ReviewState::ChangesRequested => t.yellow,
            github::ReviewState::Approved => t.green,
            _ => t.text_secondary,
        };
        let icon_color = if merged {
            t.purple
        } else if full {
            t.green
        } else if pr.review == github::ReviewState::ChangesRequested {
            t.yellow
        } else {
            t.text_secondary
        };
        let number = pr.number;
        let review = self.side.prereview.get(&number).cloned();
        let open = number;
        let title = pr.title.clone();
        let prereview_link = || {
            div()
                .id(("changes-prereview", number as usize))
                .control(accesskit::Role::Button, "Pre-review with AI", t)
                .flex()
                .items_center()
                .gap(px(4.))
                .cursor_pointer()
                .hover(|this| this.opacity(0.8))
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.prereview(number, title.clone(), window, cx)
                }))
                .child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(t.purple))
                .child(div().text_size(px(11.5)).text_color(t.purple).child("Pre-review with AI"))
                .into_any_element()
        };
        // The tab's rows open with a click; History's say Open.
        let action: Option<AnyElement> = if !mine && !merged && review.is_none() {
            Some(prereview_link())
        } else if !full {
            Some(
                link(("changes-pr-open", number as usize), "Open", t.blue, t, cx.listener(move |this, _, _, cx| this.open_pull(open, cx)))
                    .into_any_element(),
            )
        } else {
            None
        };
        // The one open in the middle is picked.
        let picked = full && matches!(&self.mode, Mode::Pull(view) if view.number == number);
        let expanded = full && review.is_some();
        let head = div()
            .flex()
            .items_center()
            .gap(px(7.))
            .child(Icon::new(IconName::GitPullRequest).size(px(12.)).text_color(icon_color))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.5))
                    .when(expanded || picked, |this| this.font_weight(FontWeight::MEDIUM))
                    .text_color(t.text)
                    .child(pr.title.clone()),
            )
            .child(div().flex_1())
            .child(div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child(format!("#{}", pr.number)));
        // Pre-reviewed, it says who made it and how big it is.
        let size = self.side.pr_sizes.get(&number).filter(|_| expanded);
        let after = match pr.merged {
            Some(when) => super::branchwork::merged_when(when, chrono::Utc::now(), &chrono::Local),
            None if pr.comments == 1 => "1 comment".to_owned(),
            None => format!("{} comments", pr.comments),
        };
        let second = match size {
            Some(size) => div().text_size(px(11.5)).text_color(t.text_muted).child(format!(
                "{} · {} · +{} \u{2212}{}",
                pr.author,
                model::files(size.files),
                size.added,
                size.removed
            )),
            None => div()
                .flex()
                .gap(px(6.))
                .text_size(px(11.5))
                .child(div().text_color(state_color).child(state))
                .when(full, |this| this.child(div().text_color(t.text_muted).child(format!("\u{b7} {after}")))),
        };
        let line2 = div().flex().items_center().gap(px(6.)).pl(px(21.)).child(second).child(div().flex_1()).children(action);
        let row = div().flex().flex_col().px(px(14.)).child(head).child(line2);
        if !full {
            return row.gap(px(4.)).py(px(8.)).into_any_element();
        }
        let row = row
            .id(("changes-pr-row", number as usize))
            .control(accesskit::Role::Button, format!("Pull request #{number}: {}", pr.title), t)
            .aria_selected(picked)
            .pt(px(10.))
            .border_b_1()
            .border_color(t.border_subtle)
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| this.open_pull(open, cx)));
        match review {
            Some(review) => {
                // Clicks in the pre-review (Post as comments) don't open the pull request.
                let card = div()
                    .id(("changes-prereview-card", number as usize))
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(self.render_prereview(number, &review, t, cx));
                row.gap(px(10.)).pb(px(12.)).bg(t.surface_subtle).child(card).into_any_element()
            }
            None => row
                .gap(px(3.))
                .pb(px(10.))
                .when(picked, |this| this.bg(with_alpha(t.blue, 0x24)))
                .when(!picked, |this| this.hover(|this| this.bg(t.surface_subtle)))
                .into_any_element(),
        }
    }

    fn render_prereview(&self, number: u64, review: &PreReview, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let card = div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .py(px(10.))
            .px(px(12.))
            .rounded(px(9.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(with_alpha(t.purple, 0x4d));
        let heading = |words: String| {
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .pb(px(4.))
                .child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(t.purple))
                .child(div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(words))
        };
        match review {
            PreReview::Running => card.child(heading("Reading the pull request\u{2026}".into())),
            PreReview::Failed(error) => card
                .child(heading("The pre-review didn't finish".into()))
                .child(div().text_size(px(12.)).text_color(t.text_muted).child(error.clone())),
            PreReview::Posted => card.child(heading("Posted as comments".into())),
            PreReview::Found(findings) => {
                let mut card = card.child(heading(match findings.len() {
                    0 => "Nothing stands out".into(),
                    1 => "1 thing worth a look".into(),
                    n => format!("{n} things worth a look"),
                }));
                for finding in findings {
                    let (icon, color, size) = match finding.kind {
                        FindingKind::Risk => (IconName::TriangleAlert, t.yellow, 12.),
                        FindingKind::Idea => (IconName::Lightbulb, t.text_secondary, 14.),
                        FindingKind::Nit => (IconName::CircleCheck, t.text_secondary, 12.),
                    };
                    card = card.child(
                        div()
                            .flex()
                            .gap(px(8.))
                            .py(px(6.))
                            .child(div().pt(px(2.)).child(Icon::new(icon).size(px(size)).text_color(color)))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.))
                                    .child(div().text_size(px(12.5)).line_height(px(17.)).text_color(t.text).child(finding.title.clone()))
                                    .child(
                                        div()
                                            .font_family(t.mono_font.clone())
                                            .text_size(px(11.))
                                            .line_height(px(15.))
                                            .text_color(t.blue)
                                            .child(format!("{}:{}", finding.path, finding.line)),
                                    ),
                            ),
                    );
                }
                let post = findings.clone();
                card.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .pt(px(8.))
                        .child(div().flex_1().text_size(px(11.5)).text_color(t.text_muted).child("Only you see this"))
                        .when(!findings.is_empty(), |this| {
                            this.child(
                                Btn::new(("changes-post-review", number as usize), "Post as comments").on_click(
                                    cx.listener(move |this, _, window, cx| this.post_prereview(number, post.clone(), window, cx)),
                                ),
                            )
                        }),
                )
            }
        }
    }

    /// Whether the pull requests show here (Settings › Git and GitHub).
    pub(super) fn shows_prs(&self) -> bool {
        self.root.as_deref().is_none_or(crate::pages::settings::git::show_pull_requests)
    }

    pub(super) fn read_prs(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else { return };
        self.side.prs = Prs::Reading;
        self.side.signing_in = false;
        self.side.prs_asked = Some(std::time::Instant::now());
        let job = cx.background_executor().spawn(async move { github::inbox(&root) });
        self.side.prs_task = Some(cx.spawn(async move |this, cx| {
            let inbox = job.await;
            let _ = this.update(cx, |this, cx| {
                this.side.prs = match inbox {
                    Ok(inbox) => Prs::Read(Arc::new(inbox)),
                    Err(error) => Prs::Failed(error),
                };
                cx.notify();
            });
        }));
    }

    /// Sign gh in, in a terminal (it opens the browser).
    fn sign_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((program, args)) = github::login_command() else {
            Self::fail(window, cx, GhError::Missing.to_string());
            return;
        };
        let cwd = self.root.clone().unwrap_or_default();
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace
                .update(cx, |workspace, cx| workspace.type_in_new_terminal(&dove_build::RunCommand { program, args, cwd }, window, cx));
        });
        // The sign-in goes on in the browser: ask again until gh is signed
        // in, for as long as a sign-in takes.
        let Some(root) = self.root.clone() else { return };
        self.side.signing_in = true;
        self.side.prs_task = Some(cx.spawn(async move |this, cx| {
            for _ in 0..SIGN_IN_CHECKS {
                cx.background_executor().timer(SIGN_IN_EVERY).await;
                let root = root.clone();
                let inbox = cx.background_executor().spawn(async move { github::inbox(&root) }).await;
                if matches!(inbox, Err(GhError::SignedOut)) {
                    continue;
                }
                let _ = this.update(cx, |this, cx| {
                    this.side.signing_in = false;
                    this.side.prs_asked = Some(std::time::Instant::now());
                    this.side.prs = match inbox {
                        Ok(inbox) => Prs::Read(Arc::new(inbox)),
                        Err(error) => Prs::Failed(error),
                    };
                    cx.notify();
                });
                return;
            }
            let _ = this.update(cx, |this, cx| {
                this.side.signing_in = false;
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// The window came to the front: pull requests asked for over a minute
    /// ago are read again.
    pub(super) fn prs_on_focus(&mut self, cx: &mut Context<Self>) {
        let stale = self.side.prs_asked.is_none_or(|asked| asked.elapsed() >= PRS_FRESH);
        if stale && !self.side.signing_in && matches!(self.side.prs, Prs::Read(_) | Prs::Failed(_)) && self.shows_prs() {
            self.side.prs = Prs::NotRead;
            cx.notify();
        }
    }

    /// A pull request's diff in the middle (its Files' "Open the diff").
    pub(super) fn open_pr_diff(&mut self, number: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else { return };
        let job = cx.background_executor().spawn(async move {
            let detail = github::pr(&root, number).map_err(|error| error.to_string())?;
            let refs = github::fetch(&root, &detail).map_err(|error| format!("{error:#}"))?;
            Ok::<_, String>((root, detail.summary.title.clone(), refs))
        });
        let label: SharedString = "Reading the pull request\u{2026}".into();
        self.start_busy(label.clone());
        cx.spawn_in(window, async move |this, cx| {
            let fetched = job.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.end_busy(&label);
                match fetched {
                    Ok((root, title, (base, head))) => {
                        let opened = Opened::pull_request(root, number, title, base, head, cx);
                        this.observe_set(&opened.set, cx);
                        this.mode = Mode::Opened(opened);
                        this.diff.reset();
                    }
                    Err(error) => Self::fail(window, cx, error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Pre-review with AI: what in the pull request is worth a look.
    pub(super) fn prereview(&mut self, number: u64, title: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else { return };
        self.side.prereview.insert(number, PreReview::Running);
        self.side.tab = Tab::PullRequests;
        let job = cx.background_executor().spawn(async move {
            let diff = github::pr_diff(&root, number).map_err(|error| error.to_string())?;
            let answer = dove_agents::native::complete(ai::ROLE, ai::PREREVIEW_SYSTEM, &ai::prereview_prompt(&title, &diff))
                .map_err(|error| format!("{error:#}"))?;
            Ok::<_, String>((ai::findings(&answer), model::diff_size(&diff)))
        });
        cx.spawn_in(window, async move |this, cx| {
            let found = job.await;
            let _ = this.update(cx, |this, cx| {
                this.side.prereview.insert(
                    number,
                    match found {
                        Ok((findings, size)) => {
                            this.side.pr_sizes.insert(number, size);
                            PreReview::Found(findings)
                        }
                        Err(error) => PreReview::Failed(error.into()),
                    },
                );
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Post the pre-review's findings as one review of line comments.
    fn post_prereview(&mut self, number: u64, findings: Vec<Finding>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else { return };
        let drafts: Vec<github::Draft> = findings
            .iter()
            .map(|finding| github::Draft {
                path: finding.path.clone(),
                line: finding.line,
                side: github::Side::Right,
                body: finding.title.clone(),
            })
            .collect();
        let job = cx.background_executor().spawn(async move { github::submit_review(&root, number, ReviewEvent::Comment, "", &drafts) });
        cx.spawn_in(window, async move |this, cx| {
            let posted = job.await;
            let _ = this.update_in(cx, |this, window, cx| {
                match posted {
                    Ok(()) => {
                        this.side.prereview.insert(number, PreReview::Posted);
                    }
                    Err(error) => Self::fail(window, cx, error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Put back what "Undo changes…", "Undo hunk" or "Undo line" threw away:
    /// into each file as it is now, never over edits made since.
    pub(super) fn bring_back(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.root.is_none() || ix >= self.undone.len() {
            return;
        }
        let undone = self.undone.remove(ix);
        let files = undone.files.clone();
        self.run_git(
            "Bringing it back",
            move |_| Ok(bring_back_files(files)),
            move |this, result, window, cx| match result {
                Ok(None) => {}
                // Still there to bring back once the file is sorted out.
                Ok(Some((left, why))) => {
                    this.undone.insert(ix.min(this.undone.len()), super::Undone { files: left, ..undone });
                    Self::fail(window, cx, why);
                }
                Err(error) => Self::fail(window, cx, format!("{error:#}")),
            },
            window,
            cx,
        );
    }
}

/// Put `files` back as an undo found them ([`crate::changes::put_back`]):
/// whole while nothing touched them since, else the lines thrown away go
/// into the file as it is now. A file whose lines around them changed is
/// left alone: what is left to bring back then, and why.
fn bring_back_files(files: Vec<crate::changes::Snapshot>) -> Option<(Vec<crate::changes::Snapshot>, String)> {
    let mut files = files.into_iter();
    while let Some(file) = files.next() {
        let why = match crate::changes::put_back(&file) {
            Ok(_) => continue,
            Err(crate::changes::PutBackError::Changed) => {
                let name =
                    file.path.file_name().map_or_else(|| file.path.display().to_string(), |name| name.to_string_lossy().into_owned());
                format!("{name} changed since, where its lines were undone, so they weren't brought back. Your edits are untouched.")
            }
            Err(crate::changes::PutBackError::Failed(message)) => message,
        };
        return Some((std::iter::once(file).chain(files).collect(), why));
    }
    None
}

/// Say what went wrong, if anything did.
pub(super) fn report<T>(_: &mut ChangesPage, result: anyhow::Result<T>, window: &mut Window, cx: &mut Context<ChangesPage>) {
    if let Err(error) = result {
        ChangesPage::fail(window, cx, format!("{error:#}"));
    }
}

/// What a row's node on the rail is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Node {
    Commit,
    /// A merge: blue.
    Merge,
    /// On the remote, not pulled: a blue ring.
    Incoming,
    /// The working tree: a grey ring.
    Uncommitted,
    /// Work undone a moment ago.
    Undone,
}

/// A history row: the rail with its node, a title line and a meta line.
fn rail_row(
    id: impl Into<ElementId>,
    node: Node,
    first: bool,
    last: bool,
    title: impl IntoElement,
    meta: impl IntoElement,
    t: &Tokens,
) -> Stateful<Div> {
    let line = t.border_strong;
    let dot = div().size(px(10.)).rounded(px(5.)).map(|this| match node {
        Node::Commit => this.bg(t.text_secondary),
        Node::Merge => this.bg(t.blue),
        Node::Incoming => this.border(px(1.5)).border_color(t.blue),
        Node::Uncommitted => this.border(px(1.5)).border_color(t.text_muted),
        Node::Undone => this.border(px(1.5)).border_color(t.red),
    });
    div()
        .id(id)
        .flex()
        .flex_none()
        .h(px(RAIL_ROW_HEIGHT))
        .gap(px(10.))
        .pl(px(14.))
        .pr(px(10.))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_none()
                .items_center()
                .w(px(12.))
                .child(div().w(px(2.)).h(px(8.)).when(!first, |this| this.bg(line)))
                .child(dot)
                .child(div().w(px(2.)).h(px(30.)).when(!last, |this| this.bg(line))),
        )
        .child(div().flex().flex_col().flex_1().min_w_0().gap(px(2.)).pt(px(5.)).pb(px(6.)).child(title).child(meta))
}

fn dot_sep(t: &Tokens) -> Div {
    div().text_color(t.text_faint).child("·")
}

fn branch_row(id: impl Into<ElementId>, icon: IconName, name: &str, note: String, current: bool, t: &Tokens) -> Stateful<Div> {
    div()
        .id(id)
        .control(accesskit::Role::ListItem, if current { format!("{name}, current branch") } else { name.to_string() }, t)
        .flex()
        .flex_none()
        .items_center()
        .gap(px(8.))
        .h(px(30.))
        .pl(px(14.))
        .pr(px(10.))
        .child(Icon::new(icon).size(px(14.)).text_color(if current { t.blue } else { t.text_secondary }))
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_size(px(12.5))
                .when(current, |this| this.font_weight(FontWeight::MEDIUM))
                .text_color(t.text)
                .child(name.to_string()),
        )
        .child(div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child(note))
        .child(div().flex_1())
}

fn small_icon(
    id: impl Into<ElementId>,
    icon: IconName,
    size: f32,
    tip: Option<&'static str>,
    t: &Tokens,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .size(px(22.))
        .rounded(px(5.))
        .hover(|this| this.bg(t.surface_hover))
        .when_some(tip, |this, tip| {
            this.managed_tooltip(move |window, cx| Tooltip::new(tip).build(window, cx)).control(accesskit::Role::Button, tip, t)
        })
        .on_click(move |event, window, cx| {
            cx.stop_propagation();
            on_click(event, window, cx)
        })
        .child(Icon::new(icon).size(px(size)).text_color(t.text_secondary))
}

#[derive(Clone, Copy)]
enum CompareState {
    Loading,
    Error,
    Files(usize),
}

/// Estimated `[min, max]` pixel height of the sections rendered above
/// `Current` / `Local` / `Remote` in the Branches tab (`top`,
/// `render_compare`, and `render_stashes`).
fn branches_header_height_bounds(has_problem: bool, compare: Option<CompareState>, stash_count: usize) -> (f32, f32) {
    // Field row: pt(10) + h(28) + pb(4) = 42px; optional error line ~18..40px.
    let mut min_h = 42.;
    let mut max_h = 42.;
    if has_problem {
        min_h += 18.;
        max_h += 40.;
    }
    if let Some(compare) = compare {
        // Card: mt(8) + border(2) + head(38 + 1) = 49px.
        min_h += 49.;
        max_h += 49.;
        match compare {
            CompareState::Loading => {
                // p(12)*2 + skeleton(10) = 34px.
                min_h += 34.;
                max_h += 34.;
            }
            CompareState::Error => {
                // p(12)*2 + 1..3 lines of error text.
                min_h += 40.;
                max_h += 80.;
            }
            CompareState::Files(files) => {
                // Summary bar: py(10)*2 + line(~18) + border(1) = ~39px.
                // Each file row: py(7)*2 + line(~16..19) = 30..33px.
                min_h += 37. + files as f32 * 30.;
                max_h += 41. + files as f32 * 33.;
            }
        }
    }
    if stash_count > 0 {
        // Section header: pt(12) + pb(4) + label(~14) = 30px.
        // Each stash row: py(9)*2 + border(1) + gap(2) + subtitle(~15..17) + name(1..2 lines @ 17px) = 53..72px.
        min_h += 30. + stash_count as f32 * 53.;
        max_h += 30. + stash_count as f32 * 72.;
    }
    (min_h, max_h)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::changes::Snapshot;
    use core::prelude::v1::test;

    fn lines(numbers: impl IntoIterator<Item = usize>) -> String {
        numbers.into_iter().map(|n| format!("line {n}\n")).collect()
    }

    #[test]
    fn bringing_back_keeps_edits_made_since_the_undo() {
        let dir = std::env::temp_dir().join(format!("dove-bring-back-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.rs");
        let (before, after) = (lines(1..=12), lines((1..=12).filter(|n| *n != 4)));
        let undone =
            || vec![Snapshot { path: path.clone(), before: Some(before.clone().into_bytes()), after: Some(after.clone().into_bytes()) }];

        // Edited elsewhere since: the undone line comes back, the edit stays.
        let edited = after.replace("line 10\n", "line ten\n");
        std::fs::write(&path, &edited).unwrap();
        assert_eq!(bring_back_files(undone()), None);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before.replace("line 10\n", "line ten\n"));

        // The lines around it edited since: nothing is written, and it can
        // still be brought back later.
        let edited = after.replace("line 3\n", "line three\n").replace("line 5\n", "line five\n");
        std::fs::write(&path, &edited).unwrap();
        let (left, why) = bring_back_files(undone()).unwrap();
        assert_eq!(left, undone());
        assert!(why.starts_with("a.rs changed since"), "{why}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), edited);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bringing_back_an_undone_rename_moves_the_file_again() {
        let dir = std::env::temp_dir().join(format!("dove-bring-back-rename-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (old, new) = (dir.join("old_name.rs"), dir.join("new_name.rs"));
        // What undoing the rename left: the old name back, the new one gone.
        std::fs::write(&old, "committed\n").unwrap();
        let undone = vec![
            Snapshot { path: new.clone(), before: Some(b"committed\nedited\n".to_vec()), after: None },
            Snapshot { path: old.clone(), before: None, after: Some(b"committed\n".to_vec()) },
        ];
        assert_eq!(bring_back_files(undone), None);
        assert_eq!(std::fs::read_to_string(&new).unwrap(), "committed\nedited\n");
        assert!(!old.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn branches_header_height_includes_compare_and_stashes() {
        let (min_plain, max_plain) = branches_header_height_bounds(false, None, 0);
        assert_eq!((min_plain, max_plain), (42., 42.));

        // 25 stashes push Local branches well past SIDE_OVERSCAN (400px); scrolling down
        // to the top of Local branches must still include row 0.
        let (min_stash, max_stash) = branches_header_height_bounds(false, None, 25);
        assert!(min_stash > 1000. && max_stash > min_stash);
        let scrolled = max_stash;
        let mut sight = Sight::for_offset_range(scrolled, min_stash + 30., max_stash + 30., 600., SIDE_OVERSCAN);
        let seen = sight.rows_in_sight(500, BRANCH_ROW_HEIGHT);
        assert_eq!(seen.start, 0, "top visible branch rows must not be blanked under a tall stash list");
        assert!(seen.end < 500, "offscreen tail branches should still be skipped");

        // Compare card with 40 files also pushes branches > 1200px down.
        let (min_cmp, max_cmp) = branches_header_height_bounds(false, Some(CompareState::Files(40)), 0);
        assert!(min_cmp > 1200. && max_cmp >= min_cmp);
        let mut sight = Sight::for_offset_range(max_cmp, min_cmp + 30., max_cmp + 30., 600., SIDE_OVERSCAN);
        let seen = sight.rows_in_sight(500, BRANCH_ROW_HEIGHT);
        assert_eq!(seen.start, 0, "top visible branch rows must not be blanked under a tall compare card");
    }
}
