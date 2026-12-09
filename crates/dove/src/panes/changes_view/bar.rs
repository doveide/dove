//! The compare bar: what is compared and against what on the left, how it
//! is laid out on the right.
//!
//! The source chip opens the menu of what this project has to compare; an
//! agent's change has a second chip for its range of edits. Every control
//! on the right drives the surface and shows the surface's own state, so
//! the bar and the keys (`L`, `W`, `H`, `Shift X`) never disagree.

use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    tooltip::Tooltip,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    ChangesView, OpenChanges, Source,
    sources::{self, AgentSource, GitSources},
};
use crate::{
    changes::{EditRange, Span, Who},
    panes::diff_surface::{Mode, count_label, icon_button},
    theme::{Tokens, tokens},
};

/// The bar with its hairline.
pub(super) const BAR_HEIGHT: f32 = 40.;
/// A chip or a toggle.
const CONTROL_HEIGHT: f32 = 25.;
/// The longest a commit's summary runs in the menu.
const SUMMARY: usize = 56;
/// The widest a chip's label and icons run.
const CHIP_MAX: f32 = 320.;
/// The narrowest: a few letters and the ellipsis.
const CHIP_MIN: f32 = 64.;
/// What the bar holds beside its chips and its right-hand controls: its
/// padding, the files button, the gaps and the spacer.
const BAR_FIXED: f32 = 74.;
/// The right-hand controls with their labels, and as icons alone.
const CONTROLS_LABELLED: f32 = 476.;
const CONTROLS_ICONS: f32 = 175.;
/// A chip's own padding around what it holds.
const CHIP_PADDING: f32 = 15.;
/// A letter of a chip's label, near enough to tell whether it fits.
const LETTER: f32 = 6.8;

/// How wide a chip wants what it holds to be: icon, `label`, chevron.
fn chip_content(label: &str, icon: bool) -> f32 {
    let text = label.chars().count() as f32 * LETTER;
    (text + 17. + if icon { 19. } else { 0. }).min(CHIP_MAX)
}

/// The two fields that name any two revisions.
pub(super) struct RevisionsForm {
    new: Entity<InputState>,
    old: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
}

/// What the source menu is built from.
struct MenuFacts {
    /// The project's folder: agents working in it are offered.
    root: PathBuf,
    /// Whether there is a repository to compare in.
    repository: bool,
    /// Files with staged and with unstaged changes.
    counts: (usize, usize),
    git: GitSources,
    current: Option<Source>,
    /// The agent's change shown now.
    agent: Option<(EntityId, Who)>,
}

/// "3 files", "1 file".
fn files_label(count: usize) -> String {
    if count == 1 { "1 file".to_string() } else { format!("{} files", count_label(count)) }
}

fn short(id: &str) -> &str {
    &id[..id.len().min(7)]
}

/// A commit as the menu lists it: "a1b2c3d Fix the gutter".
fn commit_label(id: &str, summary: &str) -> String {
    let summary = match summary.char_indices().nth(SUMMARY) {
        Some((cut, _)) => format!("{}\u{2026}", summary[..cut].trim_end()),
        None => summary.to_string(),
    };
    format!("{} {summary}", short(id))
}

/// The icon that stands for a source.
fn source_icon(source: Option<&Source>) -> IconName {
    match source {
        Some(Source::WorkingTree | Source::Local) => IconName::FilePen,
        Some(Source::Staged) => IconName::ListChecks,
        Some(Source::Commit { .. }) => IconName::GitCommitHorizontal,
        Some(Source::Branch { .. }) => IconName::GitBranch,
        Some(Source::Revisions { .. }) => IconName::GitCompareArrows,
        Some(Source::PullRequest { .. }) => IconName::GitPullRequest,
        None => IconName::Bot,
    }
}

/// Whether two names of a commit are the same commit, as far as their
/// letters say: one may be the short form of the other.
fn same_commit(a: &str, b: &str) -> bool {
    !a.is_empty() && !b.is_empty() && (a.starts_with(b) || b.starts_with(a))
}

/// A menu row with a quiet note at its right ("3 files", "6 edits").
fn noted(label: impl Into<SharedString>, note: impl Into<SharedString>) -> PopupMenuItem {
    let (label, note): (SharedString, SharedString) = (label.into(), note.into());
    PopupMenuItem::element(move |_, cx| {
        let t = tokens(cx);
        h_flex()
            .w_full()
            .gap(px(16.))
            .child(div().flex_1().min_w_0().truncate().child(label.clone()))
            .child(div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child(note.clone()))
    })
}

/// A chip of the bar's left: 25 high, radius 7, on a faint fill. What it
/// holds is at most `max` wide; a longer label ends in an ellipsis.
fn chip(id: &'static str, icon: Option<IconName>, label: SharedString, max: f32, t: &Tokens) -> Button {
    Button::new(id)
        .ghost()
        .tab_stop(false)
        .rounded(px(7.))
        .h(px(CONTROL_HEIGHT))
        .pl(px(8.))
        .pr(px(7.))
        .py_0()
        .bg(t.text.opacity(0.06))
        .child(
            h_flex()
                .gap(px(6.))
                .max_w(px(max))
                .children(icon.map(|icon| Icon::new(icon).size(px(13.)).text_color(t.text_secondary).flex_none()))
                .child(div().min_w_0().truncate().font_weight(FontWeight::MEDIUM).text_size(px(12.)).text_color(t.text).child(label))
                .child(Icon::new(IconName::ChevronDown).size(px(11.)).text_color(t.text_muted).flex_none()),
        )
}

/// A toggle of the bar's right: icon and label (the icon alone where the
/// pane is `narrow`), lit while it is on.
fn toggle(id: &'static str, icon: IconName, label: &'static str, tip: &'static str, on: bool, narrow: bool, t: &Tokens) -> Stateful<Div> {
    let hover = t.text.opacity(if on { 0.11 } else { 0.05 });
    h_flex()
        .id(id)
        .flex_none()
        .h(px(CONTROL_HEIGHT))
        .px(px(8.))
        .gap(px(6.))
        .rounded(px(7.))
        .cursor_pointer()
        .when(on, |this| this.bg(t.text.opacity(0.08)))
        .hover(move |style| style.bg(hover))
        .text_size(px(12.))
        .text_color(if on { t.text } else { t.text_secondary })
        .child(Icon::new(icon).size(px(13.)).text_color(if on { t.text } else { t.text_secondary }))
        .when(!narrow, |this| this.child(label))
        .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
}

impl ChangesView {
    /// The repository a git source of this pane is read from.
    fn repository(&self, cx: &App) -> Option<PathBuf> {
        let project = self.deps.project.read(cx);
        self.source.as_ref().and_then(|open| open.root.clone()).or_else(|| project.git_root().map(PathBuf::from))
    }

    /// Read what the repository offers to compare, off the UI thread.
    pub(super) fn load_sources(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.repository(cx) else {
            self.sources = GitSources::default();
            return;
        };
        let read = cx.background_executor().spawn(async move { sources::read(&root) });
        self.loading_sources = Some(cx.spawn(async move |this, cx| {
            let found = read.await;
            let _ = this.update(cx, |this, cx| {
                if this.sources != found {
                    this.sources = found;
                    cx.notify();
                }
            });
        }));
    }

    /// Show `source` of this pane's repository.
    fn open_source(&mut self, source: Source, window: &mut Window, cx: &mut Context<Self>) {
        let root = self.source.as_ref().and_then(|open| open.root.clone());
        self.form = None;
        self.open(OpenChanges { source, root }, window, cx);
        self.focus_surface(window, cx);
    }

    /// Show an agent's change.
    fn open_agent(&mut self, source: &AgentSource, window: &mut Window, cx: &mut Context<Self>) {
        self.form = None;
        self.show_agent(source.session.clone(), source.who.clone(), Span::Session, window, cx);
        self.focus_surface(window, cx);
    }

    /// Give the keys back to the rows, once whatever took them (a menu, a
    /// field) has let go.
    pub(super) fn focus_surface(&self, window: &mut Window, cx: &mut Context<Self>) {
        let focus = self.surface.focus_handle(cx);
        window.defer(cx, move |window, cx| focus.focus(window, cx));
    }

    /// What the source menu is built from, read before the menu is.
    fn menu_facts(&self, cx: &App) -> MenuFacts {
        let project = self.deps.project.read(cx);
        MenuFacts {
            root: project.root().to_path_buf(),
            repository: self.repository(cx).is_some(),
            counts: project.git().map_or((0, 0), |git| (git.staged().count(), git.unstaged().count())),
            git: self.sources.clone(),
            current: self.source.as_ref().map(|open| open.source.clone()),
            agent: self.agent.as_ref().map(|(session, who)| (session.entity_id(), who.clone())),
        }
    }

    /// The menu of what there is to compare.
    fn source_menu(
        facts: MenuFacts,
        mut menu: PopupMenu,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
        weak: WeakEntity<Self>,
    ) -> PopupMenu {
        let MenuFacts { root, repository, counts: (staged, unstaged), git, current, agent } = facts;
        let is = |source: &Source| current.as_ref() == Some(source);
        let open = |source: Source| {
            let weak = weak.clone();
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                let _ = weak.update(cx, |this, cx| this.open_source(source.clone(), window, cx));
            }
        };
        // Every row has an icon, so the mark of what is shown goes at the right.
        menu = menu.min_w(px(280.)).max_w(px(440.)).check_side(gpui_kit::component::Side::Right);
        if repository {
            menu = menu.label("Not committed").item(
                noted("Working tree", files_label(unstaged))
                    .icon(source_icon(Some(&Source::WorkingTree)))
                    .checked(is(&Source::WorkingTree))
                    .on_click(open(Source::WorkingTree)),
            );
            if staged > 0 || is(&Source::Staged) {
                menu = menu.item(
                    noted("Staged", files_label(staged))
                        .icon(source_icon(Some(&Source::Staged)))
                        .checked(is(&Source::Staged))
                        .on_click(open(Source::Staged)),
                );
            }
            let branches: Vec<String> = git.against_trunk().into_iter().map(str::to_owned).collect();
            if !(branches.is_empty() && git.commits.is_empty()) {
                menu = menu.separator().label("Committed");
            }
            if let Some(trunk) = git.trunk.clone() {
                let on_branch = git.head.as_ref().filter(|head| **head != trunk).cloned();
                if let Some(head) = &on_branch {
                    let source = Source::Branch { head: head.clone(), base: trunk.clone() };
                    menu = menu.item(
                        noted(head.clone(), format!("against {trunk}"))
                            .icon(IconName::GitBranch)
                            .checked(is(&source))
                            .on_click(open(source.clone())),
                    );
                }
                let others: Vec<String> = branches.into_iter().filter(|branch| Some(branch) != on_branch.as_ref()).collect();
                if !others.is_empty() {
                    let (weak, current, trunk) = (weak.clone(), current.clone(), trunk.clone());
                    let label = if on_branch.is_some() { "Another branch" } else { "A branch" };
                    menu = menu.submenu_with_icon(Some(Icon::new(IconName::GitBranch)), label, window, cx, move |mut menu, _, _| {
                        menu = menu.min_w(px(240.)).max_h(px(360.)).scrollable(true).label(format!("Against {trunk}"));
                        for branch in &others {
                            let source = Source::Branch { head: branch.clone(), base: trunk.clone() };
                            let weak = weak.clone();
                            menu = menu.item(PopupMenuItem::new(branch.clone()).checked(current.as_ref() == Some(&source)).on_click(
                                move |_, window, cx| {
                                    let _ = weak.update(cx, |this, cx| this.open_source(source.clone(), window, cx));
                                },
                            ));
                        }
                        menu
                    });
                }
            }
            if !git.commits.is_empty() {
                let (weak, current, commits) = (weak.clone(), current.clone(), git.commits.clone());
                menu = menu.submenu_with_icon(
                    Some(Icon::new(IconName::GitCommitHorizontal)),
                    "A commit",
                    window,
                    cx,
                    move |mut menu, _, _| {
                        menu = menu.min_w(px(320.)).max_w(px(480.)).max_h(px(420.)).scrollable(true);
                        for commit in &commits {
                            let shown = matches!(&current, Some(Source::Commit { id }) if same_commit(id, &commit.id));
                            let source = Source::Commit { id: commit.id.clone() };
                            let weak = weak.clone();
                            menu = menu.item(PopupMenuItem::new(commit_label(&commit.id, &commit.summary)).checked(shown).on_click(
                                move |_, window, cx| {
                                    let _ = weak.update(cx, |this, cx| this.open_source(source.clone(), window, cx));
                                },
                            ));
                        }
                        menu
                    },
                );
            }
            let form = weak.clone();
            menu = menu.item(
                PopupMenuItem::new("Any two revisions\u{2026}")
                    .icon(IconName::GitCompareArrows)
                    .checked(matches!(current, Some(Source::Revisions { .. })))
                    .on_click(move |_, window, cx| {
                        let _ = form.update(cx, |this, cx| this.open_form(window, cx));
                    }),
            );
        }
        let agents = sources::agent_sources(&root, cx);
        if !agents.is_empty() {
            menu = menu.separator().label("Agents");
            for source in agents {
                let shown = agent.as_ref().is_some_and(|(session, who)| *session == source.session.entity_id() && *who == source.who);
                let edits = if source.edits == 1 { "1 edit".to_string() } else { format!("{} edits", count_label(source.edits)) };
                let weak = weak.clone();
                // "Flock and its workers’ change", "Worker1’s change".
                let mark = if source.label.ends_with('s') { "\u{2019}" } else { "\u{2019}s" };
                menu = menu.item(noted(format!("{}{mark} change", source.label), edits).icon(IconName::Bot).checked(shown).on_click(
                    move |_, window, cx| {
                        let _ = weak.update(cx, |this, cx| this.open_agent(&source, window, cx));
                    },
                ));
            }
        }
        menu
    }

    /// The menu of an agent's edits: all of them, or from one to another.
    fn range_menu(
        mut menu: PopupMenu,
        range: EditRange,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
        weak: WeakEntity<Self>,
    ) -> PopupMenu {
        let pick = move |weak: &WeakEntity<Self>, first: usize, last: usize| {
            let weak = weak.clone();
            move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                let _ = weak.update(cx, |this, cx| {
                    let span = Span::Edits { first: first.min(last), last: last.max(first) };
                    this.set.update(cx, |set, cx| set.set_span(span, cx));
                });
            }
        };
        let whole = range.first == 1 && range.last == range.total;
        menu = menu.min_w(px(200.)).item(
            PopupMenuItem::new(if range.total == 1 {
                "The one edit".to_string()
            } else {
                format!("All {} edits", count_label(range.total))
            })
            .checked(whole)
            .on_click(pick(&weak, 1, range.total)),
        );
        if range.total < 2 {
            return menu;
        }
        let end = |from: bool| {
            let weak = weak.clone();
            move |mut menu: PopupMenu, _: &mut Window, _: &mut Context<PopupMenu>| {
                menu = menu.min_w(px(140.)).max_h(px(360.)).scrollable(true);
                for edit in 1..=range.total {
                    let (first, last) = if from { (edit, range.last.max(edit)) } else { (range.first.min(edit), edit) };
                    let checked = if from { range.first == edit } else { range.last == edit };
                    menu = menu.item(PopupMenuItem::new(format!("Edit {edit}")).checked(checked).on_click(pick(&weak, first, last)));
                }
                menu
            }
        };
        menu.separator().submenu("From", window, cx, end(true)).submenu("Up to", window, cx, end(false))
    }

    /// Show the two fields that name any two revisions, starting from what
    /// is compared now.
    fn open_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (new, old) = match self.source.as_ref().map(|open| &open.source) {
            Some(Source::Revisions { old, new }) => (new.clone(), old.clone()),
            Some(Source::Branch { head, base }) => (head.clone(), base.clone()),
            Some(Source::Commit { id }) => (short(id).to_string(), String::new()),
            _ => (self.sources.head.clone().unwrap_or_else(|| "HEAD".into()), self.sources.trunk.clone().unwrap_or_default()),
        };
        let field = |placeholder: &'static str, value: String, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| {
                let mut input = InputState::new(window, cx).placeholder(placeholder);
                input.set_value(value, window, cx);
                input
            })
        };
        let new = field("Branch, tag or commit", new, window, cx);
        let old = field("Its parent", old, window, cx);
        let submit = |this: &mut Self, _: &Entity<InputState>, event: &InputEvent, window: &mut Window, cx: &mut Context<Self>| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.submit_form(window, cx);
            }
        };
        let subscriptions = vec![cx.subscribe_in(&new, window, submit), cx.subscribe_in(&old, window, submit)];
        new.update(cx, |input, cx| input.focus(window, cx));
        self.form = Some(RevisionsForm { new, old, _subscriptions: subscriptions });
        cx.notify();
    }

    /// Compare what the two fields name: one revision against another, or
    /// a commit against its parent when the second field is empty.
    fn submit_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &self.form else {
            return;
        };
        let new = form.new.read(cx).value().trim().to_string();
        let old = form.old.read(cx).value().trim().to_string();
        if new.is_empty() {
            return;
        }
        let source = if old.is_empty() { Source::Commit { id: new } } else { Source::Revisions { old, new } };
        self.open_source(source, window, cx);
    }

    fn close_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.form.take().is_some() {
            self.focus_surface(window, cx);
            cx.notify();
        }
    }

    /// The two fields in place of the chips.
    fn form_row(&self, form: &RevisionsForm, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let field = |input: &Entity<InputState>, width: f32| {
            div()
                .flex_none()
                .w(px(width))
                .h(px(CONTROL_HEIGHT))
                .px(px(8.))
                .flex()
                .items_center()
                .rounded(px(7.))
                .bg(t.shadow.opacity(0.4))
                .border_1()
                .border_color(t.border)
                .child(Input::new(input).small().appearance(false).px_0().text_size(px(12.)))
        };
        let quiet = |text: &'static str| div().flex_none().text_size(px(12.)).text_color(t.text_muted).child(text);
        let (hover, on_primary) = (t.primary.opacity(0.85), t.on_primary);
        h_flex()
            .min_w_0()
            .gap(px(8.))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    this.close_form(window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(Icon::new(IconName::GitCompareArrows).size(px(13.)).text_color(t.text_secondary).flex_none())
            .child(field(&form.new, 190.))
            .child(quiet("against"))
            .child(field(&form.old, 190.))
            .child(
                div()
                    .id("changes-revisions-go")
                    .flex_none()
                    .h(px(CONTROL_HEIGHT))
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .rounded(px(7.))
                    .cursor_pointer()
                    .bg(t.primary)
                    .hover(move |style| style.bg(hover))
                    .font_weight(FontWeight::MEDIUM)
                    .text_size(px(12.))
                    .text_color(on_primary)
                    .child("Compare")
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.submit_form(window, cx))),
            )
            .child(
                icon_button("changes-revisions-cancel", IconName::X, "Cancel (Esc)", t)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.close_form(window, cx))),
            )
    }

    /// What builds the source menu when it opens, from the pane as it is
    /// then.
    fn source_menu_builder(weak: WeakEntity<Self>) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
        move |popup, window, cx| match weak.upgrade() {
            Some(view) => {
                let facts = view.read(cx).menu_facts(cx);
                Self::source_menu(facts, popup, window, cx, weak.clone())
            }
            None => popup,
        }
    }

    /// The button under "No changes": the source menu again.
    pub(super) fn compare_else(weak: WeakEntity<Self>, cx: &App) -> AnyElement {
        let t = tokens(cx);
        chip("changes-compare-else", Some(IconName::GitCompare), "Compare something else".into(), CHIP_MAX, &t)
            .dropdown_menu(Self::source_menu_builder(weak))
            .anchor(Anchor::TopLeft)
            .into_any_element()
    }

    /// The row under the pane's header.
    pub(super) fn compare_bar(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let weak = cx.weak_entity();
        let set = self.set.read(cx);
        let (title, against, range) = (set.title().clone(), set.against().clone(), set.range());
        let surface = self.surface.read(cx);
        let (mode, wraps, hides, all_open) = (surface.mode(), surface.wraps(), surface.hides_whitespace(), surface.all_open());
        // The chips come first: the controls on the right keep their labels
        // only while the chips fit beside them in full, and where even the
        // icons leave too little room the source's name is cut short. The
        // bar is as wide as the rows under it.
        let range_label = range.map(|range| {
            if range.first == range.last { format!("Edit {}", range.first) } else { format!("Edits {}\u{2013}{}", range.first, range.last) }
        });
        let range_width = range_label.as_ref().map_or(0., |label| chip_content(label, false) + CHIP_PADDING + 8.);
        let wanted = chip_content(&title, true) + CHIP_PADDING + range_width;
        let room = surface.width() - BAR_FIXED;
        // Before the rows were first drawn their width is not known.
        let narrow = surface.width() > 0. && room - CONTROLS_LABELLED < wanted;
        let controls = if narrow { CONTROLS_ICONS } else { CONTROLS_LABELLED };
        let source_max =
            if surface.width() > 0. { (room - controls - range_width - CHIP_PADDING).clamp(CHIP_MIN, CHIP_MAX) } else { CHIP_MAX };

        let left = match &self.form {
            Some(form) => self.form_row(form, &t, cx),
            None => {
                let source = self.source.as_ref().map(|open| &open.source);
                // A name cut short is said in full in the tooltip.
                let tip: SharedString = if chip_content(&title, true) > source_max {
                    format!("{title} \u{b7} Compare something else").into()
                } else {
                    "Compare something else".into()
                };
                let source_chip = chip("changes-source", Some(source_icon(source)), title, source_max, &t)
                    .tooltip(tip)
                    .dropdown_menu(Self::source_menu_builder(weak.clone()))
                    .anchor(Anchor::TopLeft);
                let range_chip = range.zip(range_label).map(|(range, label)| {
                    let menu = weak.clone();
                    chip("changes-range", None, label.into(), CHIP_MAX, &t)
                        .tooltip(format!(
                            "Of {}",
                            if range.total == 1 { "1 edit".to_string() } else { format!("{} edits", count_label(range.total)) }
                        ))
                        .dropdown_menu(move |popup, window, cx| Self::range_menu(popup, range, window, cx, menu.clone()))
                        .anchor(Anchor::TopLeft)
                });
                h_flex()
                    .min_w_0()
                    .gap(px(8.))
                    .child(source_chip)
                    .children(range_chip)
                    .child(div().min_w_0().truncate().text_size(px(12.)).text_color(t.text_muted).child(format!("against {against}")))
            }
        };

        let segment = |id: &'static str, icon: IconName, label: &'static str, this_mode: Mode, cx: &mut Context<Self>| {
            let active = mode == this_mode;
            let surface = self.surface.clone();
            h_flex()
                .id(id)
                .h(px(CONTROL_HEIGHT - 4.))
                .px(px(8.))
                .gap(px(6.))
                .rounded(px(6.))
                .cursor_pointer()
                .text_size(px(12.))
                .text_color(if active { t.text } else { t.text_muted })
                .when(active, |this| this.bg(t.hover_bg).font_weight(FontWeight::MEDIUM))
                .child(Icon::new(icon).size(px(13.)))
                .when(!narrow, |this| this.child(label))
                .tooltip(move |window, cx| Tooltip::new("Unified or side by side (L)").build(window, cx))
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| surface.update(cx, |surface, cx| surface.set_mode(this_mode, cx))))
        };
        let layout = h_flex()
            .flex_none()
            .p(px(2.))
            .gap(px(2.))
            .rounded(px(8.))
            .bg(t.shadow.opacity(0.4))
            .child(segment("changes-unified", IconName::Rows2, "Unified", Mode::Unified, cx))
            .child(segment("changes-split", IconName::Columns2, "Split", Mode::Split, cx));
        let surface = self.surface.clone();
        let wrap = toggle("changes-wrap", IconName::TextWrap, "Wrap", "Wrap long lines (W)", wraps, narrow, &t)
            .on_click(move |_, _, cx| surface.update(cx, |surface, cx| surface.set_wrap(!wraps, cx)));
        let surface = self.surface.clone();
        let whitespace =
            toggle("changes-whitespace", IconName::Space, "Hide whitespace", "Leave out changes of spaces alone (H)", hides, narrow, &t)
                .on_click(move |_, _, cx| surface.update(cx, |surface, cx| surface.set_hide_whitespace(!hides, cx)));
        let surface = self.surface.clone();
        let folds = if all_open {
            toggle("changes-folds", IconName::FoldVertical, "Fold all", "Fold the unchanged lines again (Shift X)", false, narrow, &t)
        } else {
            toggle("changes-folds", IconName::UnfoldVertical, "Expand all", "Show every unchanged line (Shift X)", false, narrow, &t)
        }
        .on_click(move |_, _, cx| surface.update(cx, |surface, cx| surface.set_all_open(!all_open, cx)));

        let hidden = self.tree.hidden;
        let files = icon_button(
            "changes-tree-toggle",
            if hidden { IconName::PanelLeft } else { IconName::PanelLeftClose },
            if hidden { "Show the files" } else { "Hide the files" },
            &t,
        )
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_tree_hidden(!hidden, cx)));

        h_flex()
            .id("changes-compare-bar")
            .flex_none()
            .overflow_hidden()
            .h(px(BAR_HEIGHT))
            .pl(px(8.))
            .pr(px(10.))
            .gap(px(8.))
            .border_b_1()
            .border_color(t.border)
            .child(files)
            .child(left)
            .child(div().flex_1().min_w(px(8.)))
            .child(layout)
            .child(wrap)
            .child(whitespace)
            .child(folds)
            .into_any_element()
    }
}
