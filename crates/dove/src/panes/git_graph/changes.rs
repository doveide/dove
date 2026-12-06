//! The changes pane: what the history has selected, on the diff surface.
//! For the working tree, either its changes on disk (staged or discarded a
//! change, a selection of lines or a file at a time; a discard can be put
//! back) or what is staged (unstaged the same way); the pane's switch picks
//! which. For a commit, its message, author and id over everything it
//! changed.

use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    dock::{BasePanel, Panel, PanelControl, PanelEvent, PanelState},
    h_flex,
    menu::{PopupMenu, PopupMenuItem},
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{GitGraph, Selection, Side, age};
use crate::{
    changes::{ChangeSet, GitCompare},
    panes::{
        PaneDeps, SELECT_EASE,
        changes_view::{OpenChanges, Source},
        diff_surface::{DiffSurface, Lookups, SurfaceEvent},
        ease, ease_id, mix,
    },
    project::{NoticeLevel, ProjectEvent},
    theme::tokens,
};

pub const PANEL_NAME: &str = "dove.git.changes";

/// The change on show and its rows.
struct Shown {
    compare: GitCompare,
    set: Entity<ChangeSet>,
    surface: Entity<DiffSurface>,
    _subscriptions: Vec<Subscription>,
}

pub struct ChangesPanel {
    deps: PaneDeps,
    graph: Entity<GitGraph>,
    focus_handle: FocusHandle,
    /// The part of the working tree the user switched to; until then it is
    /// the one that has changes, the unstaged first.
    part: Option<Side>,
    shown: Option<Shown>,
    _subscriptions: Vec<Subscription>,
}

impl ChangesPanel {
    pub fn new(deps: PaneDeps, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let graph = GitGraph::for_project(&deps.project, cx);
        let subscriptions = vec![
            cx.observe_in(&graph, window, |this, _, window, cx| {
                this.sync(window, cx);
                cx.notify();
            }),
            cx.subscribe_in(&deps.project, window, Self::on_project),
        ];
        let mut this = Self {
            deps,
            graph,
            focus_handle: cx.focus_handle(),
            part: None,
            shown: None,
            _subscriptions: subscriptions,
        };
        this.sync(window, cx);
        this
    }

    /// The file at the top of the rows, for the flight bar's chip.
    pub fn file_path(&self, cx: &App) -> Option<PathBuf> {
        let shown = self.shown.as_ref()?;
        let (top, _) = shown.surface.read(cx).in_view_places();
        let file = shown.set.read(cx).files().get(top?)?;
        file.new_path.clone().or_else(|| file.old_path.clone())
    }

    /// How many files have unstaged and staged changes.
    fn part_counts(&self, cx: &App) -> (usize, usize) {
        self.deps.project.read(cx).git().map_or((0, 0), |git| {
            git.files.iter().fold((0, 0), |(unstaged, staged), file| {
                (unstaged + usize::from(file.unstaged.is_some()), staged + usize::from(file.staged.is_some()))
            })
        })
    }

    /// The part of the working tree on show.
    fn part(&self, cx: &App) -> Side {
        self.part.unwrap_or_else(|| match self.part_counts(cx) {
            (0, staged) if staged > 0 => Side::Staged,
            _ => Side::Unstaged,
        })
    }

    fn set_part(&mut self, part: Side, window: &mut Window, cx: &mut Context<Self>) {
        self.part = Some(part);
        self.sync(window, cx);
        cx.notify();
    }

    /// What the selection compares.
    fn wanted(&self, cx: &App) -> GitCompare {
        match &self.graph.read(cx).selection {
            Selection::Worktree => match self.part(cx) {
                Side::Unstaged => GitCompare::WorkingTree,
                Side::Staged => GitCompare::Staged,
            },
            Selection::Commit(id) => GitCompare::Commit(id.to_string()),
        }
    }

    /// Put the rows of what the selection compares on show.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.deps.project.read(cx).git_root().map(PathBuf::from) else {
            self.shown = None;
            return;
        };
        let compare = self.wanted(cx);
        if self.shown.as_ref().is_some_and(|shown| shown.compare == compare) {
            return;
        }
        let focused = self.shown.as_ref().is_some_and(|shown| shown.surface.focus_handle(cx).contains_focused(window, cx));
        // Wrapping and whitespace carry over to the next change.
        let before = self.shown.as_ref().map(|shown| {
            let surface = shown.surface.read(cx);
            (surface.wraps(), surface.hides_whitespace())
        });
        let set = cx.new(|cx| ChangeSet::git(root, compare.clone(), cx));
        let lookups = Lookups { root: self.deps.project.read(cx).root().to_path_buf(), workspace: self.deps.workspace.clone() };
        let surface = cx.new(|cx| {
            let mut surface = DiffSurface::new(set.clone(), cx);
            surface.set_lookups(Some(lookups), cx);
            if let Some((wraps, hides_whitespace)) = before {
                surface.set_wrap(wraps, cx);
                surface.set_hide_whitespace(hides_whitespace, cx);
            }
            surface
        });
        let subscriptions = vec![cx.subscribe_in(&surface, window, Self::on_surface), cx.observe(&set, |_, _, cx| cx.notify())];
        if focused {
            surface.focus_handle(cx).focus(window, cx);
        }
        self.shown = Some(Shown { compare, set, surface, _subscriptions: subscriptions });
    }

    /// The working tree and the index move: their change is read again
    /// (after a file edited in the rows is written), and the part on show
    /// may be another.
    fn on_project(&mut self, _: &Entity<crate::project::Project>, event: &ProjectEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(shown) = &self.shown else {
            return;
        };
        let editing = shown.surface.read(cx).editing_file().is_some();
        if editing && matches!(event, ProjectEvent::GitChanged | ProjectEvent::Tick) {
            shown.surface.update(cx, |surface, cx| surface.check_edited_file(cx));
        }
        if !matches!(event, ProjectEvent::GitChanged) {
            return;
        }
        if !editing && matches!(shown.compare, GitCompare::WorkingTree | GitCompare::Staged) {
            shown.set.update(cx, |set, cx| set.refresh(cx));
        }
        self.sync(window, cx);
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
            SurfaceEvent::Saved { path, asked } => {
                self.deps.project.update(cx, |project, cx| project.refresh_git(cx));
                if asked {
                    let root = self.deps.project.read(cx).root().to_path_buf();
                    crate::panes::build::file_saved(root, cx);
                    crate::panes::tests::file_saved(&path, cx);
                }
            }
            // The flight bar's chip names the file at the top.
            SurfaceEvent::InView | SurfaceEvent::State => cx.notify(),
            // Comments are written in the Changes view, which keeps reviews.
            SurfaceEvent::Selection | SurfaceEvent::Comment { .. } | SurfaceEvent::Ask { .. } => {}
        }
    }

    /// The Changes view on what this pane shows, with its files panel and
    /// review.
    fn open_in_changes_view(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(shown) = &self.shown else {
            return;
        };
        let source = match &shown.compare {
            GitCompare::WorkingTree => Source::WorkingTree,
            GitCompare::Staged => Source::Staged,
            GitCompare::Commit(id) => Source::Commit { id: id.clone() },
            _ => return,
        };
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.open_changes(OpenChanges { source, root: None }, window, cx));
        });
    }

    fn render_commit_header(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let t = tokens(cx);
        let graph = self.graph.read(cx);
        if !matches!(graph.selection, Selection::Commit(_)) {
            return None;
        }
        let Some(detail) = graph.commit() else {
            let note = graph.commit_error().cloned().unwrap_or_else(|| "Reading the commit…".into());
            return Some(div().px(px(14.)).py(px(12.)).text_size(px(12.5)).text_color(t.text_muted).child(note).into_any_element());
        };
        let (subject, body) = match detail.message.split_once('\n') {
            Some((subject, body)) => (subject.to_string(), body.trim().to_string()),
            None => (detail.message.clone(), String::new()),
        };
        let date = chrono::DateTime::from_timestamp(detail.time, 0)
            .map(|time| time.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string())
            .unwrap_or_default();
        let short: SharedString = detail.id[..detail.id.len().min(7)].to_string().into();
        let id = detail.id.clone();
        let mut meta = vec![format!("{} <{}>", detail.author, detail.email), format!("{date} ({})", age(detail.time))];
        if detail.committer != detail.author {
            meta.push(format!("committed by {}", detail.committer));
        }
        if detail.parents.len() > 1 {
            meta.push(format!("merge of {} parents, diff against the first", detail.parents.len()));
        }
        Some(
            v_flex()
                .flex_none()
                .px(px(14.))
                .pt(px(10.))
                .pb(px(12.))
                .gap(px(6.))
                .border_b_1()
                .border_color(t.border)
                .child(
                    h_flex()
                        .gap(px(8.))
                        .child(div().flex_1().min_w_0().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(subject))
                        .child(
                            div()
                                .id("git-commit-id")
                                .flex_none()
                                .px(px(7.))
                                .py(px(1.))
                                .rounded(px(6.))
                                .bg(t.raised_bg)
                                .font_family(t.mono_font.clone())
                                .text_size(px(11.))
                                .text_color(t.text_secondary)
                                .cursor_pointer()
                                .hover(|style| style.bg(t.hover_bg))
                                .tooltip(|window, cx| Tooltip::new("Copy the commit id").build(window, cx))
                                .child(short)
                                .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(id.clone()))),
                        ),
                )
                .when(!body.is_empty(), |this| this.child(div().text_size(px(12.5)).text_color(t.text_secondary).child(body)))
                .child(div().text_size(px(12.)).text_color(t.text_muted).child(meta.join("  ·  ")))
                .into_any_element(),
        )
    }
}

impl EventEmitter<PanelEvent> for ChangesPanel {}

impl Focusable for ChangesPanel {
    /// The rows take the keys.
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match &self.shown {
            Some(shown) => shown.surface.focus_handle(cx),
            None => self.focus_handle.clone(),
        }
    }
}

impl BasePanel for ChangesPanel {
    fn panel_name(&self) -> &'static str {
        PANEL_NAME
    }

    fn dump(&self, _: &App) -> PanelState {
        PanelState::new(PANEL_NAME)
    }
}

impl Panel for ChangesPanel {
    fn tab_name(&self, cx: &App) -> Option<SharedString> {
        Some(self.shown.as_ref().map_or(SharedString::new_static("Changes"), |shown| shown.set.read(cx).title().clone()))
    }

    /// What is compared, and against what.
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let (title, against) = match &self.shown {
            Some(shown) => {
                let set = shown.set.read(cx);
                (set.title().clone(), Some(set.against().clone()))
            }
            None => (SharedString::new_static("Changes"), None),
        };
        h_flex()
            .gap(px(8.))
            .child(Icon::new(IconName::FileDiff).size(px(15.)).text_color(t.text_muted))
            .child(div().flex_none().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(title))
            .children(against.map(|against| {
                div().min_w_0().truncate().text_size(px(12.)).font_weight(FontWeight::NORMAL).text_color(t.text_muted).child(format!("against {against}"))
            }))
    }

    /// For the working tree, the switch between its unstaged and staged
    /// changes, with how many files each has.
    fn title_suffix(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        if self.graph.read(cx).selection != Selection::Worktree {
            return None;
        }
        let t = tokens(cx);
        let (unstaged, staged) = self.part_counts(cx);
        let part = self.part(cx);
        let shown = ease(ease_id("git-changes-part", cx.entity_id().as_u64()), if part == Side::Unstaged { 0. } else { 1. }, SELECT_EASE, window, cx);
        let this = cx.weak_entity();
        let segment = |id: &'static str, label: &'static str, count: usize, on: f32, value: Side| {
            let this = this.clone();
            h_flex()
                .id(id)
                .gap(px(6.))
                .px(px(9.))
                .py(px(3.))
                .rounded(px(6.))
                .cursor_pointer()
                .bg(t.panel_bg.opacity(on))
                .text_color(mix(t.text_muted, t.text, on))
                .when(on > 0.5, |segment| segment.shadow_sm().font_weight(FontWeight::MEDIUM))
                .hover(|style| style.text_color(t.text))
                .child(label)
                .child(div().font_family(t.mono_font.clone()).text_size(px(11.)).text_color(t.text_muted).child(count.to_string()))
                .on_click(move |_, window, cx| {
                    let _ = this.update(cx, |this, cx| this.set_part(value, window, cx));
                })
        };
        Some(
            h_flex()
                .flex_none()
                .p(px(2.))
                .rounded(px(8.))
                .bg(t.raised_bg)
                .text_size(px(12.))
                .child(segment("git-changes-unstaged", "Unstaged", unstaged, 1. - shown, Side::Unstaged))
                .child(segment("git-changes-staged", "Staged", staged, shown, Side::Staged)),
        )
    }

    /// Stepping between files, and the Changes view on the same change.
    fn dropdown_menu(&mut self, menu: PopupMenu, _: &mut Window, cx: &mut Context<Self>) -> PopupMenu {
        let Some(shown) = &self.shown else {
            return menu;
        };
        let (previous, next) = (shown.surface.downgrade(), shown.surface.downgrade());
        let this = cx.weak_entity();
        menu.item(PopupMenuItem::new("Previous file  [").icon(IconName::ChevronUp).on_click(move |_, _, cx| {
            let _ = previous.update(cx, |surface, cx| surface.step_file(false, cx));
        }))
        .item(PopupMenuItem::new("Next file  ]").icon(IconName::ChevronDown).on_click(move |_, _, cx| {
            let _ = next.update(cx, |surface, cx| surface.step_file(true, cx));
        }))
        .separator()
        .item(PopupMenuItem::new("Open in the Changes view").icon(IconName::GitCompare).on_click(move |_, window, cx| {
            let _ = this.update(cx, |this, cx| this.open_in_changes_view(window, cx));
        }))
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        Some(PanelControl::Menu)
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Render for ChangesPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let header = self.render_commit_header(cx);
        let t = tokens(cx);
        let body = match &self.shown {
            Some(shown) => div().flex_1().min_h_0().w_full().child(shown.surface.clone()).into_any_element(),
            None => div().px(px(14.)).py(px(12.)).text_size(px(12.5)).text_color(t.text_muted).child("Not a git repository.").into_any_element(),
        };
        v_flex().id("git-changes").track_focus(&self.focus_handle).size_full().children(header).child(body)
    }
}
