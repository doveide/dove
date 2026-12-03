//! The git panel: branch, staged and unstaged files with per-file stage and
//! unstage, and a commit box.

use std::{path::PathBuf, rc::Rc};

use dove_git::{ChangeKind, FileStatus, LineStat};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Disableable as _, Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    dock::{BasePanel, Panel, PanelControl, PanelEvent, PanelState},
    h_flex,
    input::{Enter, Textarea, TextareaState},
    scroll::ScrollableElement as _,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    actions::{COMMIT_CONTEXT, CommitStaged, OpenGitGraph},
    panes::{HOVER_EASE, PaneDeps, Tool, Tools, ease, ease_id, git_color},
    project::NoticeLevel,
    theme::tokens,
    workspace::notify,
};

pub const PANEL_NAME: &str = "dove.git";

/// Height of a file row.
const ROW_HEIGHT: Pixels = px(30.);
/// Height of the first section header ("Staged"): 6px above and below the
/// 15px label line.
const HEADER_HEIGHT: Pixels = px(27.);
/// Extra space above a later section header ("Changes").
const HEADER_GAP: Pixels = px(4.);

pub struct GitPanel {
    deps: PaneDeps,
    focus_handle: FocusHandle,
    message: Entity<TextareaState>,
    amend: bool,
    busy: bool,
    /// The file row under the pointer (staged side, index), for the eased hover.
    hovered: Option<(bool, usize)>,
    /// The section header under the pointer, which shows its bulk action.
    hovered_header: Option<&'static str>,
    task: Option<Task<()>>,
    tools: Tools,
    _subscriptions: Vec<Subscription>,
}

impl GitPanel {
    /// The git graph and Refresh, for the header.
    pub(crate) fn tools(&self) -> &Tools {
        &self.tools
    }

    pub fn new(deps: PaneDeps, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let message = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(3, 8)
                .placeholder("Commit message")
        });
        let subscriptions = vec![cx.observe(&deps.project, |_, _, cx| cx.notify())];
        let project = deps.project.clone();
        let tools: Tools = Rc::new([
            Tool {
                id: "git-graph",
                icon: IconName::GitCommitHorizontal,
                label: concat!("Git graph & stacks (", crate::actions::secondary_name!(), "+Alt+G)"),
                run: Box::new(|window, cx| window.dispatch_action(Box::new(OpenGitGraph), cx)),
            },
            Tool {
                id: "git-open-pr",
                icon: IconName::GitPullRequest,
                label: "Open pull request",
                run: Box::new(|window, cx| window.dispatch_action(Box::new(crate::github::NewPullRequest), cx)),
            },
            Tool {
                id: "git-refresh",
                icon: IconName::RefreshCw,
                label: "Refresh",
                run: Box::new(move |_, cx| project.update(cx, |project, cx| project.refresh_git(cx))),
            },
        ]);
        Self {
            deps,
            focus_handle: cx.focus_handle(),
            message,
            amend: false,
            busy: false,
            hovered: None,
            hovered_header: None,
            task: None,
            tools,
            _subscriptions: subscriptions,
        }
    }

    fn git_root(&self, cx: &App) -> Option<PathBuf> {
        self.deps.project.read(cx).git_root().map(Into::into)
    }

    /// Run a git operation in the background, then refresh the status.
    fn run(
        &mut self,
        label: &'static str,
        op: impl FnOnce(PathBuf) -> anyhow::Result<Option<String>> + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.git_root(cx) else {
            return;
        };
        self.busy = true;
        cx.notify();
        let work = cx.background_executor().spawn(async move { op(root) });
        self.task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                this.task = None;
                match result {
                    Ok(Some(message)) => notify(window, cx, NoticeLevel::Success, message),
                    Ok(None) => {}
                    Err(err) => notify(window, cx, NoticeLevel::Error, format!("{label}: {err:#}")),
                }
                this.deps.project.update(cx, |project, cx| project.refresh_git(cx));
                cx.notify();
            });
        }));
    }

    fn stage(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        self.run(
            "Stage failed",
            move |root| dove_git::stage(&root, &[path]).map(|_| None),
            window,
            cx,
        );
    }

    fn unstage(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        self.run(
            "Unstage failed",
            move |root| dove_git::unstage(&root, &[path]).map(|_| None),
            window,
            cx,
        );
    }

    fn stage_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run(
            "Stage failed",
            |root| dove_git::stage_all(&root).map(|_| None),
            window,
            cx,
        );
    }

    fn unstage_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run(
            "Unstage failed",
            |root| dove_git::unstage_all(&root).map(|_| None),
            window,
            cx,
        );
    }

    fn set_amend(&mut self, amend: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.amend = amend;
        // Amending starts from the message being replaced.
        if amend
            && self.message.read(cx).value().trim().is_empty()
            && let Some(root) = self.git_root(cx)
            && let Ok(Some(previous)) = dove_git::head_message(&root)
        {
            self.message.update(cx, |message, cx| {
                message.set_value(previous.trim_end().to_string(), window, cx)
            });
        }
        cx.notify();
    }

    pub fn commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let message = self.message.read(cx).value().to_string();
        if message.trim().is_empty() {
            notify(window, cx, NoticeLevel::Error, "Write a commit message first");
            self.message.update(cx, |message, cx| message.focus(window, cx));
            return;
        }
        let amend = self.amend;
        let Some(root) = self.git_root(cx) else {
            return;
        };
        self.busy = true;
        cx.notify();
        let work = cx
            .background_executor()
            .spawn(async move { dove_git::commit(&root, &message, amend) });
        self.task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                this.task = None;
                match result {
                    Ok(id) => {
                        let verb = if this.amend { "Amended" } else { "Committed" };
                        notify(window, cx, NoticeLevel::Success, format!("{verb} {id}"));
                        this.amend = false;
                        this.message
                            .update(cx, |message, cx| message.set_value("", window, cx));
                    }
                    Err(err) => notify(window, cx, NoticeLevel::Error, format!("Commit failed: {err:#}")),
                }
                this.deps.project.update(cx, |project, cx| project.refresh_git(cx));
                cx.notify();
            });
        }));
    }

    fn open(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.git_root(cx) else {
            return;
        };
        let path = root.join(path.replace('/', std::path::MAIN_SEPARATOR_STR));
        if !path.is_file() {
            return;
        }
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.open_file(path, window, cx));
        });
    }

    /// A section title and count. `first` is the top section; later ones get
    /// a little more space above. `action` (button id, label) shows on hover.
    fn render_section_header(
        &self,
        label: &'static str,
        count: usize,
        first: bool,
        action: (&'static str, &'static str),
        on_action: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let t = tokens(cx);
        let hovered = self.hovered_header == Some(label);
        let (action_id, action_label) = action;
        h_flex()
            .id(label)
            .flex_none()
            .h(if first { HEADER_HEIGHT } else { HEADER_HEIGHT + HEADER_GAP })
            .when(!first, |this| this.pt(HEADER_GAP))
            .px(px(4.))
            .gap(px(6.))
            .text_size(px(12.))
            .line_height(px(15.))
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text_secondary)
                    .child(label),
            )
            .child(div().text_color(t.text_muted).child(count.to_string()))
            .child(div().flex_1())
            .when(hovered && count > 0, |this| {
                this.child(
                    Button::new(action_id)
                        .label(action_label)
                        .xsmall()
                        .ghost()
                        .disabled(self.busy)
                        .on_click(cx.listener(move |this, _, window, cx| on_action(this, window, cx))),
                )
            })
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                let next = if *hovered {
                    Some(label)
                } else if this.hovered_header == Some(label) {
                    None
                } else {
                    this.hovered_header
                };
                if next != this.hovered_header {
                    this.hovered_header = next;
                    cx.notify();
                }
            }))
    }

    fn render_file(
        &self,
        file: &FileStatus,
        staged: bool,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let t = tokens(cx);
        let kind = if staged { file.staged } else { file.unstaged }.unwrap_or(ChangeKind::Modified);
        let stat: LineStat = if staged { file.staged_stat } else { file.unstaged_stat };
        let (dir, name) = match file.path.rsplit_once('/') {
            Some((dir, name)) => (dir.to_string(), name.to_string()),
            None => (String::new(), file.path.clone()),
        };
        let path = file.path.clone();
        let open_path = file.path.clone();
        let id = SharedString::from(format!("{}:{}", if staged { "s" } else { "u" }, file.path));
        let color = git_color(kind, &t);
        let row = (staged, ix);
        let hover = ease(
            ease_id("git-row-hovered", ((staged as u64) << 32) | ix as u64),
            if self.hovered == Some(row) { 1. } else { 0. },
            HOVER_EASE,
            window,
            cx,
        );

        h_flex()
            .id(id.clone())
            .flex_none()
            .h(ROW_HEIGHT)
            .pl(px(8.))
            .pr(px(6.))
            .gap(px(8.))
            .rounded(px(7.))
            .text_size(t.row_size)
            .cursor_pointer()
            .when(hover > 0.01, |this| this.bg(t.hover_bg.opacity(hover)))
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                let next = if *hovered {
                    Some(row)
                } else if this.hovered == Some(row) {
                    None
                } else {
                    this.hovered
                };
                if next != this.hovered {
                    this.hovered = next;
                    cx.notify();
                }
            }))
            .on_click(cx.listener(move |this, _, window, cx| this.open(&open_path, window, cx)))
            .child(
                // The status letter on a faint tile of its own colour.
                div()
                    .flex()
                    .flex_none()
                    .size(px(18.))
                    .items_center()
                    .justify_center()
                    .rounded(px(5.))
                    .bg(color.opacity(0.14))
                    .font_family(t.mono_font.clone())
                    .text_size(px(10.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(color)
                    .child(kind.letter()),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(8.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(div().flex_none().text_color(t.text).child(name))
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .text_size(t.status_size)
                            .text_color(t.text_muted)
                            .child(dir),
                    ),
            )
            .child(
                h_flex()
                    .flex_none()
                    .gap(px(8.))
                    .font_family(t.mono_font.clone())
                    .text_size(t.status_size)
                    .child(div().text_color(t.git_added).child(format!("+{}", stat.added)))
                    .child(div().text_color(t.git_deleted).child(format!("−{}", stat.deleted))),
            )
            .child(
                // Stage / unstage shows on hover; the slot keeps the counts
                // from shifting when it appears.
                div()
                    .flex_none()
                    .size(px(22.))
                    .when(self.hovered == Some(row), |this| {
                        this.child(
                            Button::new(SharedString::from(format!("{id}:toggle")))
                                .ghost()
                                .size(px(22.))
                                .p_0()
                                .rounded(px(6.))
                                .bg(t.raised_bg)
                                .child(
                                    Icon::new(if staged { IconName::Minus } else { IconName::Plus })
                                        .size(px(13.))
                                        .text_color(t.text_secondary),
                                )
                                .disabled(self.busy)
                                .tooltip(if staged { "Unstage" } else { "Stage" })
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    if staged {
                                        this.unstage(path.clone(), window, cx)
                                    } else {
                                        this.stage(path.clone(), window, cx)
                                    }
                                })),
                        )
                    }),
            )
    }
}

impl EventEmitter<PanelEvent> for GitPanel {}

impl Focusable for GitPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for GitPanel {
    fn panel_name(&self) -> &'static str {
        PANEL_NAME
    }

    fn dump(&self, _: &App) -> PanelState {
        PanelState::new(PANEL_NAME)
    }
}

impl Panel for GitPanel {
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        Some("Git".into())
    }

    /// The branch, ahead/behind and upstream (the status bar's branch entry).
    /// Colour and weight of the branch name come from the tab.
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let project = self.deps.project.read(cx);
        let branch = project.git().map(|git| &git.branch);
        h_flex()
            .gap(px(7.))
            .child(Icon::new(IconName::GitBranch).small().text_color(t.accent))
            .map(|this| match branch {
                Some(branch) => this
                    .child(div().min_w_0().truncate().child(branch.name.clone()))
                    .when(branch.ahead > 0, |this| {
                        this.child(div().text_color(t.git_added).child(format!("↑{}", branch.ahead)))
                    })
                    .when(branch.behind > 0, |this| {
                        this.child(div().text_color(t.git_modified).child(format!("↓{}", branch.behind)))
                    })
                    .when_some(branch.upstream.clone(), |this, upstream| {
                        this.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.))
                                .font_weight(FontWeight::NORMAL)
                                .text_color(t.text_muted)
                                .child(upstream),
                        )
                    }),
                None => this.child(div().min_w_0().truncate().child("Source control")),
            })
    }

    /// How many files changed (the status bar's change count).
    fn title_suffix(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let t = tokens(cx);
        let changes = self.deps.project.read(cx).git()?.files.len();
        Some(
            div()
                .text_size(t.status_size)
                .text_color(t.text_muted)
                .child(match changes {
                    0 => SharedString::new_static("no changes"),
                    1 => SharedString::new_static("1 change"),
                    n => format!("{n} changes").into(),
                }),
        )
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        Some(PanelControl::Menu)
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Render for GitPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let project = self.deps.project.read(cx);
        let Some(git) = project.git().cloned() else {
            // A repository whose first status read is still running is
            // not "not a repository" (a big one takes a moment).
            let message = match (project.git_error(), project.git_root()) {
                (Some(error), _) => error.clone(),
                (None, Some(_)) => "Reading git status…".into(),
                (None, None) => "This folder is not a git repository.".into(),
            };
            return v_flex()
                .id("git-empty")
                .track_focus(&self.focus_handle)
                .size_full()
                .items_center()
                .justify_center()
                .gap(px(8.))
                .p(px(16.))
                .text_size(t.row_size)
                .text_color(t.text_muted)
                .child(Icon::new(IconName::GitBranch).large().text_color(t.text_muted))
                .child(message)
                .into_any_element();
        };

        let staged_count = git.staged().count();
        let unstaged_count = git.unstaged().count();
        let busy = self.busy;
        let commit_label = match (self.amend, staged_count) {
            (true, _) => SharedString::new_static("Amend last commit"),
            (false, 1) => SharedString::new_static("Commit 1 file"),
            (false, n) => format!("Commit {n} files").into(),
        };
        let can_commit = !busy && (self.amend || staged_count > 0);

        v_flex()
            .id("git-panel")
            .key_context(COMMIT_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &CommitStaged, window, cx| this.commit(window, cx)))
            // Ctrl+Enter in the message is the field's own binding (its
            // context is deeper than the panel's): take it before the field
            // adds a line, and commit as the button's hint says.
            .capture_action(cx.listener(|this, action: &Enter, window, cx| {
                if action.secondary {
                    cx.stop_propagation();
                    this.commit(window, cx);
                }
            }))
            .size_full()
            .child(
                v_flex()
                    .id("git-files")
                    .flex_1()
                    .min_h_0()
                    .px(px(10.))
                    .py(px(6.))
                    .gap(px(2.))
                    .overflow_y_scrollbar()
                    .child(self.render_section_header(
                        "Staged",
                        staged_count,
                        true,
                        ("unstage-all", "Unstage all"),
                        |this, window, cx| this.unstage_all(window, cx),
                        cx,
                    ))
                    .children(
                        git.staged()
                            .enumerate()
                            .map(|(ix, file)| self.render_file(file, true, ix, window, cx))
                            .collect::<Vec<_>>(),
                    )
                    .child(self.render_section_header(
                        "Changes",
                        unstaged_count,
                        false,
                        ("stage-all", "Stage all"),
                        |this, window, cx| this.stage_all(window, cx),
                        cx,
                    ))
                    .children(
                        git.unstaged()
                            .enumerate()
                            .map(|(ix, file)| self.render_file(file, false, ix, window, cx))
                            .collect::<Vec<_>>(),
                    )
                    .when(staged_count == 0 && unstaged_count == 0, |this| {
                        this.child(
                            div()
                                .px(px(4.))
                                .py(px(8.))
                                .text_size(t.row_size)
                                .text_color(t.text_muted)
                                .child("Working tree clean"),
                        )
                    }),
            )
            .child(
                // The composer: a sunken card holding the message, Amend and
                // the commit button.
                div().flex_none().px(px(10.)).pt(px(8.)).pb(px(10.)).child(
                    v_flex()
                        .gap(px(10.))
                        .pt(px(12.))
                        .px(px(12.))
                        .pb(px(10.))
                        .rounded(t.radius_pane)
                        .bg(t.window_bg)
                        .border_1()
                        .border_color(t.border)
                        .child(
                            // The editor's own 4px inset lines the text up with
                            // the card's 12px padding.
                            div().mx(px(-4.)).child(
                                Textarea::new(&self.message)
                                    .appearance(false)
                                    .xsmall()
                                    .text_size(t.ui_size),
                            ),
                        )
                        .child(
                            h_flex()
                                .gap(px(8.))
                                .child(
                                    Checkbox::new("git-amend")
                                        .accessibility_label("Amend")
                                        .checked(self.amend)
                                        .disabled(busy)
                                        .text_size(px(12.))
                                        .child(
                                            div()
                                                .text_color(if busy {
                                                    t.text_muted
                                                } else {
                                                    t.text_secondary
                                                })
                                                .child("Amend"),
                                        )
                                        .on_click(cx.listener(|this, checked: &bool, window, cx| {
                                            this.set_amend(*checked, window, cx)
                                        })),
                                )
                                .child(div().flex_1())
                                .child(
                                    Button::new("git-commit")
                                        .primary()
                                        .small()
                                        .icon(IconName::Check)
                                        .h(px(27.))
                                        .px(px(12.))
                                        .child(
                                            // The small Button's own icon gap is 0.25rem
                                            // (3.25px at the 13px rem); with this it makes
                                            // the design's 8px.
                                            h_flex()
                                                .ml(px(4.75))
                                                .gap(px(8.))
                                                .child(
                                                    div()
                                                        .text_size(t.row_size)
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .child(commit_label.clone()),
                                                )
                                                .child(
                                                    div()
                                                        .font_family(t.mono_font.clone())
                                                        .text_size(px(11.))
                                                        .text_color(t.on_primary.opacity(0.667))
                                                        .child(concat!(crate::actions::secondary_name!(), " ↵")),
                                                ),
                                        )
                                        .accessibility_label(commit_label)
                                        .loading(busy)
                                        .disabled(!can_commit)
                                        .on_click(cx.listener(|this, _, window, cx| this.commit(window, cx))),
                                ),
                        ),
                ),
            )
            .into_any_element()
    }
}
