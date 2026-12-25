//! The Pull requests block (frame pr-1): the project's pull requests worth
//! your attention, through `gh` ([`crate::github`]). Waiting for your
//! review first, then yours, then the recently merged (folded). Each row
//! has the PR's review state, its checks and its comments, with a dot when
//! some came in since you last looked. Enter or a click opens the PR in the
//! Changes view ([`review`]), R opens it with the Submit review popover up,
//! F asks Flock to address its review (when Flock handles that).
//!
//! The inbox is read when the block opens, on Refresh, and every minute
//! while the block is drawn: a minute's timer only marks it stale, and the
//! next frame that draws it reads it again, so a hidden block asks GitHub
//! nothing.

pub(crate) mod review;

use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use chrono::{DateTime, Utc};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _,
    dock::{BasePanel, Panel, PanelEvent, PanelState, panel_handle, register_panel},
    h_flex,
    input::{Input, InputEvent, InputState},
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    github::{self, AskFlock, Checks, GhError, Inbox, NewPullRequest, OpenPullRequest, PrSummary, ReviewState, board::GhStatus},
    panes::{PaneDeps, problems::tile},
    theme::{Tokens, tokens},
};

/// Repair offered when the inbox cannot read gh.
fn repair_for(error: Option<&GhError>) -> Option<(&'static str, GhStatus)> {
    match error {
        Some(GhError::Missing) => Some(("Install GitHub CLI", GhStatus::Missing)),
        Some(GhError::SignedOut) => Some(("Connect GitHub", GhStatus::SignedOut)),
        _ => None,
    }
}

pub const PANEL_NAME: &str = "dove.pull_requests";
/// The block's keys.
const CONTEXT: &str = "DovePullRequests";
/// How often the inbox is read again while the block is drawn.
const POLL: Duration = Duration::from_secs(60);

actions!(
    dove_pull_requests,
    [
        /// The row above.
        SelectPrevious,
        /// The row below.
        SelectNext,
        /// Open the selected PR in the Changes view.
        OpenSelected,
        /// Open the selected PR with the Submit review popover up.
        ReviewSelected,
        /// Ask Flock to address the selected PR's review.
        AskFlockSelected,
        /// Type in the filter.
        FocusFilter,
    ]
);

/// The builder for a saved layout, and the block's keys.
pub fn register(cx: &mut App) {
    register_panel(cx, PANEL_NAME, |_, window, cx| {
        let deps = cx.global::<PaneDeps>().clone();
        panel_handle(cx.new(|cx| PullRequestsPanel::new(deps, window, cx)))
    });
    let context = Some(CONTEXT);
    cx.bind_keys([
        KeyBinding::new("up", SelectPrevious, context),
        KeyBinding::new("k", SelectPrevious, context),
        KeyBinding::new("down", SelectNext, context),
        KeyBinding::new("j", SelectNext, context),
        KeyBinding::new("enter", OpenSelected, context),
        KeyBinding::new("r", ReviewSelected, context),
        KeyBinding::new("f", AskFlockSelected, context),
        KeyBinding::new("/", FocusFilter, context),
    ]);
    // In the filter these are characters.
    cx.bind_keys(["k", "j", "r", "f", "/"].map(|key| KeyBinding::new(key, NoAction, Some("DovePullRequests > Input"))));
    review::register(cx);
}

/// "now", "12 min ago", "2 h ago", "yesterday", "3 d ago", "5 wk ago".
pub(crate) fn ago(at: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let seconds = (now - at).num_seconds().max(0);
    match seconds {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", seconds / 60),
        3600..86_400 => format!("{} h ago", seconds / 3600),
        86_400..172_800 => "yesterday".into(),
        172_800..1_209_600 => format!("{} d ago", seconds / 86_400),
        _ => format!("{} wk ago", seconds / 604_800),
    }
}

/// A colour for `login`, the same every time.
fn person_color(login: &str, t: &Tokens) -> Hsla {
    let palette = [t.link, t.status_done, t.accent, t.warning, t.git_modified, t.danger];
    let hash = login.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3));
    palette[(hash % palette.len() as u64) as usize]
}

/// A person's round avatar: their initial on their colour.
pub(crate) fn avatar(login: &str, size: f32, t: &Tokens) -> Div {
    let color = person_color(login, t);
    let initial = login.chars().find(|c| c.is_alphanumeric()).map(|c| c.to_uppercase().to_string()).unwrap_or_default();
    div()
        .flex_none()
        .size(px(size))
        .rounded_full()
        .bg(color.opacity(0.85))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(size * 0.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(t.on_primary)
        .child(initial)
}

/// A pill: a word on its colour at 14 %, an icon before it when given.
pub(crate) fn pill(icon: Option<IconName>, label: impl Into<SharedString>, color: Hsla, t: &Tokens) -> Div {
    let quiet = color == t.text_muted;
    h_flex()
        .flex_none()
        .h(px(24.))
        .px(px(10.))
        .gap(px(5.))
        .rounded(px(12.))
        .bg(if quiet { t.text.opacity(0.06) } else { color.opacity(0.14) })
        .text_size(px(12.5))
        .text_color(color)
        .children(icon.map(|icon| Icon::new(icon).size(px(13.))))
        .child(label.into())
}

/// The review pill of a row: its state, or Draft.
pub(crate) fn review_pill(review: ReviewState, draft: bool, t: &Tokens) -> Option<Div> {
    if draft {
        return Some(pill(None, "Draft", t.text_muted, t));
    }
    let color = match review {
        ReviewState::None => return None,
        ReviewState::Required => t.text_muted,
        ReviewState::Requested => t.warning,
        ReviewState::Approved => t.status_done,
        ReviewState::ChangesRequested => t.danger,
    };
    Some(pill(None, review.label()?, color, t))
}

/// The checks pill: "✓ 12/12", "running 4/9", "✗ 1 failing"; `suffix`
/// adds "checks" to the passing count (the PR header).
pub(crate) fn checks_pill(checks: Checks, suffix: bool, t: &Tokens) -> Option<Div> {
    if checks.total == 0 {
        return None;
    }
    let done = checks.total - checks.pending;
    Some(if checks.failed > 0 {
        pill(Some(IconName::X), format!("{} failing", checks.failed), t.danger, t)
    } else if checks.pending > 0 {
        pill(Some(IconName::CircleDashed), format!("running {done}/{}", checks.total), t.link, t)
    } else {
        let label = if suffix { format!("{done}/{} checks", checks.total) } else { format!("{done}/{}", checks.total) };
        pill(Some(IconName::Check), label, t.status_done, t)
    })
}

/// Which list a row is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Section {
    Waiting,
    Yours,
    Merged,
}

impl Section {
    fn title(self) -> &'static str {
        match self {
            Section::Waiting => "Waiting for your review",
            Section::Yours => "Yours",
            Section::Merged => "Recently merged",
        }
    }
}

/// Whether `pr` is one the filter's words all find.
fn matches(pr: &PrSummary, words: &[String]) -> bool {
    words.iter().all(|word| {
        let number = format!("#{}", pr.number);
        [pr.title.as_str(), pr.author.as_str(), pr.head.as_str(), number.as_str()]
            .iter()
            .any(|field| field.to_lowercase().contains(word.as_str()))
    })
}

pub struct PullRequestsPanel {
    deps: PaneDeps,
    focus_handle: FocusHandle,
    root: PathBuf,
    inbox: Option<Inbox>,
    error: Option<GhError>,
    loading: Option<Task<()>>,
    /// When the inbox was last read.
    updated: Option<Instant>,
    /// The minute is up: the next frame that draws the block reads again.
    stale: bool,
    poll: Option<Task<()>>,
    filter: Entity<InputState>,
    merged_open: bool,
    selected: Option<u64>,
    scroll: ScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl PullRequestsPanel {
    pub fn new(deps: PaneDeps, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let project = deps.project.read(cx);
        let root = project.git_root().unwrap_or(project.root()).to_path_buf();
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter pull requests"));
        let subscriptions = vec![cx.subscribe_in(&filter, window, |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::Change => cx.notify(),
            InputEvent::PressEnter { .. } => {
                this.focus_handle.focus(window, cx);
                this.open_selected(false, window, cx);
            }
            _ => {}
        })];
        let mut this = Self {
            deps,
            focus_handle: cx.focus_handle(),
            root,
            inbox: None,
            error: None,
            loading: None,
            updated: None,
            stale: false,
            poll: None,
            filter,
            merged_open: false,
            selected: None,
            scroll: ScrollHandle::new(),
            _subscriptions: subscriptions,
        };
        this.refresh(cx);
        this
    }

    /// Read the inbox again (off the UI thread).
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.stale = false;
        self.poll = None;
        let root = self.root.clone();
        let read = cx.background_executor().spawn(async move { github::inbox(&root) });
        self.loading = Some(cx.spawn(async move |this, cx| {
            let result = read.await;
            let _ = this.update(cx, |this, cx| this.loaded(result, cx));
        }));
        cx.notify();
    }

    fn loaded(&mut self, result: Result<Inbox, GhError>, cx: &mut Context<Self>) {
        self.loading = None;
        self.updated = Some(Instant::now());
        match result {
            Ok(inbox) => {
                self.inbox = Some(inbox);
                self.error = None;
            }
            Err(error) => self.error = Some(error),
        }
        // In a minute the inbox is stale; it is read again only once the
        // block is drawn.
        self.poll = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(POLL).await;
            let _ = this.update(cx, |this, cx| {
                this.stale = true;
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// The rows shown: each section's PRs the filter finds (the merged ones
    /// only while unfolded), with their section.
    fn shown(&self, cx: &App) -> Vec<(Section, &PrSummary)> {
        let Some(inbox) = &self.inbox else {
            return Vec::new();
        };
        let filter = self.filter.read(cx).value().to_lowercase();
        let words: Vec<String> = filter.split_whitespace().map(str::to_owned).collect();
        let mut rows = Vec::new();
        for (section, prs) in [(Section::Waiting, &inbox.review_requested), (Section::Yours, &inbox.mine), (Section::Merged, &inbox.merged)]
        {
            if section == Section::Merged && !self.merged_open && words.is_empty() {
                continue;
            }
            rows.extend(prs.iter().filter(|pr| matches(pr, &words)).map(|pr| (section, pr)));
        }
        rows
    }

    fn selected_pr<'a>(&'a self, cx: &'a App) -> Option<&'a PrSummary> {
        let shown = self.shown(cx);
        let found = self.selected.and_then(|number| shown.iter().find(|(_, pr)| pr.number == number));
        found.or(shown.first()).map(|(_, pr)| *pr)
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let shown: Vec<u64> = self.shown(cx).iter().map(|(_, pr)| pr.number).collect();
        if shown.is_empty() {
            return;
        }
        let at = self.selected.and_then(|number| shown.iter().position(|shown| *shown == number));
        let next = match at {
            None => 0,
            Some(at) if forward => (at + 1).min(shown.len() - 1),
            Some(at) => at.saturating_sub(1),
        };
        self.selected = Some(shown[next]);
        self.scroll.scroll_to_item(self.row_index(shown[next], cx));
        cx.notify();
    }

    /// The child index of PR `number`'s row in the list (section headers
    /// count).
    fn row_index(&self, number: u64, cx: &App) -> usize {
        let mut index = 0;
        let mut section = None;
        for (in_section, pr) in self.shown(cx) {
            if section != Some(in_section) {
                section = Some(in_section);
                index += 1;
            }
            if pr.number == number {
                return index;
            }
            index += 1;
        }
        index
    }

    /// Open the selected PR in the Changes view, with the Submit review
    /// popover when `review`.
    fn open_selected(&mut self, review: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(number) = self.selected_pr(cx).map(|pr| pr.number) {
            self.open(number, review, window, cx);
        }
    }

    fn open(&mut self, number: u64, review: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.selected = Some(number);
        // Opened is seen: its comments are read.
        if let Some(inbox) = &mut self.inbox {
            for pr in inbox.review_requested.iter_mut().chain(&mut inbox.mine).chain(&mut inbox.merged) {
                if pr.number == number {
                    pr.unread = 0;
                }
            }
        }
        cx.notify();
        window.dispatch_action(Box::new(OpenPullRequest { number, review }), cx);
    }

    fn ask_flock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(number) = self.selected_pr(cx).map(|pr| pr.number) else {
            return;
        };
        let action = AskFlock { number };
        if window.is_action_available(&action, cx) {
            window.dispatch_action(Box::new(action), cx);
        }
    }

    fn focus_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter.update(cx, |input, cx| input.focus(window, cx));
    }

    fn section_header(&self, section: Section, count: usize, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let folded = section == Section::Merged && !self.merged_open;
        h_flex()
            .id(("pr-section", section as usize))
            .flex_none()
            .h(px(34.))
            .pt(px(8.))
            .px(px(12.))
            .gap(px(10.))
            .text_size(px(13.))
            .text_color(t.text_muted)
            .child(div().text_color(t.text_secondary).child(section.title()))
            .child(div().text_size(px(12.)).child(count.to_string()))
            .when(section == Section::Merged, |this| {
                this.cursor_pointer()
                    .child(Icon::new(if folded { IconName::ChevronRight } else { IconName::ChevronDown }).size(px(13.)))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.merged_open = !this.merged_open;
                        cx.notify();
                    }))
            })
            .into_any_element()
    }

    fn row(&self, section: Section, pr: &PrSummary, selected: bool, now: DateTime<Utc>, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let number = pr.number;
        let (icon, icon_color) = match section {
            Section::Merged => (IconName::GitMerge, t.link),
            _ if pr.draft => (IconName::GitPullRequestDraft, t.text_muted),
            _ => (IconName::GitPullRequest, t.status_done),
        };
        let when = if section == Section::Merged { pr.merged.unwrap_or(pr.updated) } else { pr.updated };
        let unread = pr.unread > 0 && section != Section::Merged;
        let meta = h_flex()
            .min_w_0()
            .gap(px(8.))
            .text_size(px(13.))
            .text_color(t.text_muted)
            .child(avatar(&pr.author, 18., t))
            .child(div().flex_none().child(pr.author.clone()))
            .child(div().flex_none().child("\u{b7}"))
            .child(div().min_w_0().truncate().child(format!("{} \u{2192} {}", pr.head, pr.base)))
            .child(div().flex_none().child("\u{b7}"))
            .child(div().flex_none().child(ago(when, now)));
        let review = if section == Section::Merged { None } else { review_pill(pr.review, pr.draft, t) };
        let comments = (pr.comments > 0).then(|| {
            h_flex()
                .flex_none()
                .gap(px(5.))
                .text_size(px(13.))
                .text_color(if unread { t.accent } else { t.text_muted })
                .child(Icon::new(IconName::MessageSquare).size(px(15.)))
                .child(pr.comments.to_string())
        });
        let tip: SharedString = if pr.unread == 1 {
            "1 new comment since you last looked".into()
        } else {
            format!("{} new comments since you last looked", pr.unread).into()
        };
        h_flex()
            .id(("pr-row", number))
            .relative()
            .flex_none()
            .mx(px(6.))
            .h(px(60.))
            .pl(px(14.))
            .pr(px(14.))
            .gap(px(12.))
            .rounded(px(10.))
            .cursor_pointer()
            .when(selected, |this| this.bg(t.accent_tint))
            .when(!selected, |this| {
                let hover = t.text.opacity(0.04);
                this.hover(move |style| style.bg(hover))
            })
            .when(unread, |this| {
                this.child(
                    div()
                        .id(("pr-unread", number))
                        .absolute()
                        .left(px(3.))
                        .top(px(27.))
                        .size(px(6.))
                        .rounded_full()
                        .bg(t.accent)
                        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx)),
                )
            })
            .child(Icon::new(icon).size(px(16.)).text_color(icon_color).flex_none())
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(4.))
                    .child(
                        h_flex()
                            .min_w_0()
                            .gap(px(10.))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(14.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(t.text)
                                    .child(pr.title.clone()),
                            )
                            .child(div().flex_none().text_size(px(13.)).text_color(t.text_muted).child(format!("#{number}"))),
                    )
                    .child(meta),
            )
            .children(review)
            .children(if section == Section::Merged { None } else { checks_pill(pr.checks, false, t) })
            .child(div().flex_none().w(px(40.)).flex().justify_end().children(comments))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.focus_handle.focus(window, cx);
                this.open(number, false, window, cx);
            }))
            .into_any_element()
    }

    /// What stands in for the list: why GitHub could not be asked, with the
    /// way to fix it, or that nothing is open.
    fn empty_state(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let fix = repair_for(self.error.as_ref());
        let (icon, title, detail): (IconName, SharedString, Option<SharedString>) = match &self.error {
            Some(GhError::Missing) => {
                (IconName::Download, "The GitHub CLI is not installed".into(), Some("dove reads pull requests through gh, as you.".into()))
            }
            Some(GhError::SignedOut) => {
                (IconName::LogIn, "gh is not signed in".into(), Some("Sign in once; dove asks GitHub as you.".into()))
            }
            Some(GhError::NoRemote) => {
                (IconName::CloudOff, "No GitHub remote".into(), Some("This project's repository has no remote on github.com.".into()))
            }
            Some(GhError::RateLimited) => {
                (IconName::Clock, "GitHub's rate limit is used up".into(), Some("dove tries again in a minute.".into()))
            }
            Some(GhError::Other(message)) => (IconName::TriangleAlert, "GitHub could not be read".into(), Some(message.clone().into())),
            None if self.inbox.is_none() => (IconName::LoaderCircle, "Reading pull requests\u{2026}".into(), None),
            None if self.filter.read(cx).value().is_empty() => (
                IconName::GitPullRequest,
                "Nothing waits for you".into(),
                Some("No open pull requests of yours or for your review.".into()),
            ),
            None => (IconName::Search, "No pull request matches the filter".into(), None),
        };
        let deps = self.deps.clone();
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap(px(8.))
            .child(crate::kit::icon_or_spinner(icon, 22., t.text_muted))
            .child(div().text_size(px(14.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(title))
            .children(detail.map(|detail| div().max_w(px(420.)).text_center().text_size(px(12.5)).text_color(t.text_muted).child(detail)))
            .children(fix.map(|(label, status)| {
                h_flex()
                    .id("pr-fix")
                    .mt(px(4.))
                    .h(px(28.))
                    .px(px(12.))
                    .rounded(px(8.))
                    .cursor_pointer()
                    .bg(t.primary)
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.on_primary)
                    .hover(|style| style.opacity(0.9))
                    .child(label)
                    .on_click(move |_, window, cx| github::connect_github(&deps, &status, window, cx))
            }))
            .into_any_element()
    }

    fn footer(&self, window: &mut Window, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let login = self.inbox.as_ref().map(|inbox| inbox.login.clone());
        let updated = self.updated.map(|at| {
            let seconds = at.elapsed().as_secs();
            match seconds {
                0..10 => "updated just now".to_string(),
                10..60 => format!("updated {seconds} s ago"),
                _ => format!("updated {} min ago", seconds / 60),
            }
        });
        let status = match (&login, self.loading.is_some()) {
            (_, true) if self.inbox.is_none() => "Reading through gh\u{2026}".to_string(),
            (Some(login), loading) => format!(
                "Through gh as {login} \u{b7} {}",
                if loading { "updating\u{2026}".to_string() } else { updated.unwrap_or_default() }
            ),
            (None, _) => "Through gh".to_string(),
        };
        let flock = window.is_action_available(&AskFlock { number: 0 }, cx);
        let hint =
            |key: &'static str, label: &'static str| h_flex().gap(px(5.)).child(div().text_color(t.text_muted).child(key)).child(label);
        let dot = || div().child("\u{b7}");
        h_flex()
            .flex_none()
            .h(px(44.))
            .px(px(16.))
            .gap(px(8.))
            .border_t_1()
            .border_color(t.border)
            .text_size(px(12.5))
            .text_color(t.text_muted)
            .child(Icon::new(IconName::Github).size(px(14.)).flex_none())
            .child(div().min_w_0().truncate().child(status))
            .child(div().flex_1())
            .child(
                h_flex()
                    .flex_none()
                    .gap(px(8.))
                    .text_color(t.text_muted.opacity(0.75))
                    .child(hint("\u{21b5}", "open"))
                    .child(dot())
                    .child(hint("R", "review"))
                    .when(flock, |this| this.child(dot()).child(hint("F", "ask Flock"))),
            )
            .into_any_element()
    }
}

impl EventEmitter<PanelEvent> for PullRequestsPanel {}

impl Focusable for PullRequestsPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for PullRequestsPanel {
    fn panel_name(&self) -> &'static str {
        PANEL_NAME
    }

    fn dump(&self, _: &App) -> PanelState {
        PanelState::new(PANEL_NAME)
    }
}

impl Panel for PullRequestsPanel {
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        Some("Pull requests".into())
    }

    /// The tile, "Pull requests" and the repository.
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let repo = self.inbox.as_ref().map(|inbox| inbox.repo.clone());
        h_flex()
            .gap(px(8.))
            .child(tile(IconName::GitPullRequest, t.status_done))
            .child(div().text_size(px(13.)).font_weight(FontWeight::MEDIUM).child("Pull requests"))
            .children(repo.map(|repo| {
                div()
                    .ml(px(8.))
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::NORMAL)
                    .text_color(t.text_muted)
                    .child(repo)
            }))
    }

    /// The filter, Refresh and New.
    fn title_suffix(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let t = tokens(cx);
        let typing = self.filter.focus_handle(cx).is_focused(window);
        let new = window.is_action_available(&NewPullRequest, cx);
        let loading = self.loading.is_some();
        Some(
            h_flex()
                .gap(px(8.))
                .child(
                    h_flex()
                        .w(px(220.))
                        .h(px(28.))
                        .px(px(9.))
                        .gap(px(7.))
                        .rounded(px(8.))
                        .bg(t.shadow.opacity(0.4))
                        .border_1()
                        .border_color(if typing { t.accent_border } else { t.border })
                        .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                            if event.keystroke.key == "escape" {
                                this.filter.update(cx, |input, cx| input.set_value("", window, cx));
                                this.focus_handle.focus(window, cx);
                                cx.stop_propagation();
                            }
                        }))
                        .child(Icon::new(IconName::Search).size(px(13.)).text_color(t.text_muted).flex_none())
                        .child(
                            div().flex_1().min_w_0().child(Input::new(&self.filter).small().appearance(false).px_0().text_size(px(12.5))),
                        ),
                )
                .child(
                    div()
                        .id("pr-refresh")
                        .flex_none()
                        .size(px(28.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(7.))
                        .cursor_pointer()
                        .hover(|style| style.bg(t.text.opacity(0.07)))
                        .child(Icon::new(IconName::RefreshCw).size(px(14.)).text_color(if loading {
                            t.text_muted.opacity(0.5)
                        } else {
                            t.text_secondary
                        }))
                        .tooltip(|window, cx| Tooltip::new("Refresh").build(window, cx))
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.refresh(cx))),
                )
                .when(new, |this| {
                    this.child(
                        div()
                            .id("pr-new")
                            .flex_none()
                            .h(px(28.))
                            .px(px(10.))
                            .flex()
                            .items_center()
                            .rounded(px(7.))
                            .border_1()
                            .border_color(t.border_strong)
                            .cursor_pointer()
                            .hover(|style| style.bg(t.text.opacity(0.06)))
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text)
                            .child("New")
                            .on_click(|_, window, cx| window.dispatch_action(Box::new(NewPullRequest), cx)),
                    )
                }),
        )
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Render for PullRequestsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Drawn while stale: the minute is up and the block is on screen.
        if self.stale && self.loading.is_none() {
            self.refresh(cx);
        }
        let t = tokens(cx);
        let now = Utc::now();
        let shown: Vec<(Section, PrSummary)> = self.shown(cx).into_iter().map(|(section, pr)| (section, pr.clone())).collect();
        let selected = self.selected_pr(cx).map(|pr| pr.number);
        let filtering = !self.filter.read(cx).value().is_empty();
        let inbox = self.inbox.clone();

        let body = match &inbox {
            Some(inbox) if self.error.is_none() || !shown.is_empty() || !inbox.merged.is_empty() => {
                let mut list = v_flex().id("pr-list").size_full().pb(px(12.)).overflow_y_scroll().track_scroll(&self.scroll);
                let mut index = 0;
                for (section, prs) in
                    [(Section::Waiting, &inbox.review_requested), (Section::Yours, &inbox.mine), (Section::Merged, &inbox.merged)]
                {
                    let rows: Vec<&PrSummary> = shown.iter().filter(|(in_section, _)| *in_section == section).map(|(_, pr)| pr).collect();
                    let total = if filtering { rows.len() } else { prs.len() };
                    if total == 0 && (filtering || section != Section::Yours) {
                        continue;
                    }
                    if index > 0 {
                        list = list.child(div().flex_none().mx(px(18.)).mt(px(6.)).h(px(1.)).bg(t.border));
                    }
                    list = list.child(self.section_header(section, total, &t, cx));
                    if section == Section::Merged && !self.merged_open && !filtering {
                        list = list.child(
                            div()
                                .id("pr-merged-folded")
                                .flex_none()
                                .px(px(12.))
                                .py(px(4.))
                                .text_size(px(12.5))
                                .text_color(t.text_muted.opacity(0.75))
                                .cursor_pointer()
                                .child("Collapsed. Click to show.")
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.merged_open = true;
                                    cx.notify();
                                })),
                        );
                    }
                    if section == Section::Yours && prs.is_empty() {
                        list = list.child(
                            div()
                                .flex_none()
                                .px(px(12.))
                                .py(px(4.))
                                .text_size(px(12.5))
                                .text_color(t.text_muted)
                                .child("No open pull requests of yours."),
                        );
                    }
                    for pr in rows {
                        list = list.child(self.row(section, pr, selected == Some(pr.number), now, &t, cx));
                    }
                    index += 1;
                }
                if shown.is_empty() && filtering { self.empty_state(&t, cx) } else { list.into_any_element() }
            }
            _ => self.empty_state(&t, cx),
        };

        v_flex()
            .id("dove-pull-requests")
            .key_context(CONTEXT)
            .track_focus(&self.focus_handle)
            .size_full()
            .font_family(t.ui_font.clone())
            .text_color(t.text)
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.step(false, cx)))
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.step(true, cx)))
            .on_action(cx.listener(|this, _: &OpenSelected, window, cx| this.open_selected(false, window, cx)))
            .on_action(cx.listener(|this, _: &ReviewSelected, window, cx| this.open_selected(true, window, cx)))
            .on_action(cx.listener(|this, _: &AskFlockSelected, window, cx| this.ask_flock(window, cx)))
            .on_action(cx.listener(|this, _: &FocusFilter, window, cx| this.focus_filter(window, cx)))
            .child(div().flex_1().min_h_0().pt(px(4.)).child(body))
            .child(self.footer(window, &t, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text).unwrap().with_timezone(&Utc)
    }

    #[test]
    fn ages_read_like_the_inbox() {
        let now = at("2026-11-12T12:00:00Z");
        assert_eq!(ago(at("2026-11-12T11:59:30Z"), now), "just now");
        assert_eq!(ago(at("2026-11-12T11:48:00Z"), now), "12 min ago");
        assert_eq!(ago(at("2026-11-12T10:00:00Z"), now), "2 h ago");
        assert_eq!(ago(at("2026-11-11T09:00:00Z"), now), "yesterday");
        assert_eq!(ago(at("2026-11-09T12:00:00Z"), now), "3 d ago");
        assert_eq!(ago(at("2026-10-01T12:00:00Z"), now), "6 wk ago");
        // A clock a little behind GitHub's says "just now".
        assert_eq!(ago(at("2026-11-12T12:00:05Z"), now), "just now");
    }

    #[test]
    fn missing_and_revoked_gh_offer_the_right_repair_in_pull_requests() {
        assert_eq!(repair_for(Some(&GhError::Missing)), Some(("Install GitHub CLI", GhStatus::Missing)));
        assert_eq!(repair_for(Some(&GhError::classify("not logged in: gh auth login"))), Some(("Connect GitHub", GhStatus::SignedOut)));
        assert_eq!(repair_for(Some(&GhError::RateLimited)), None);
    }

    #[test]
    fn the_filter_finds_title_author_branch_and_number() {
        let pr = PrSummary {
            number: 142,
            title: "Discount codes at checkout".into(),
            author: "mira".into(),
            head: "feat/discounts".into(),
            base: "main".into(),
            updated: at("2026-11-12T12:00:00Z"),
            merged: None,
            draft: false,
            review: ReviewState::Requested,
            checks: Checks::default(),
            comments: 0,
            unread: 0,
            url: String::new(),
        };
        let words = |text: &str| text.split_whitespace().map(str::to_lowercase).collect::<Vec<_>>();
        assert!(matches(&pr, &words("discount")));
        assert!(matches(&pr, &words("mira feat/")));
        assert!(matches(&pr, &words("#142")));
        assert!(!matches(&pr, &words("mira jonas")));
    }
}
