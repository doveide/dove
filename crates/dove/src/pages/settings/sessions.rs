//! "Sessions — Import & backup": discover and import sessions from Pi,
//! Claude Code, Codex, OpenCode, or any file/folder, and export or restore
//! portable Dove session backups (`.dove-sessions.jsonl` or SQLite `dove.db`
//! snapshots).

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use dove_agents::sessions::{self, DiscoveredSession, ExportOptions, ImportOptions, ImportReport, SourceKind, SyncStatus, matches_project};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    input::{Escape, Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use dove_git::{board::parse_worktrees, cli::git_read};

use crate::kit;
use crate::{
    panes::{agent::history::when, home_relative},
    project::NoticeLevel,
    theme::{Tokens, tokens},
};

/// Which tab [`SessionsDialog`] opens on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionsTab {
    Import,
    Backup,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BackupFormat {
    Jsonl,
    Sqlite,
}

/// Emitted when [`SessionsDialog`] closes.
pub struct SessionsDialogDone;

impl EventEmitter<SessionsDialogDone> for SessionsDialog {}

enum ScanState {
    Loading,
    Loaded,
    Failed(String),
}

/// Pure filtering of discovered sessions for the Import tab (unit-tested
/// without a window).
pub(crate) fn filter_visible(
    sessions: &[DiscoveredSession],
    source_filter: Option<SourceKind>,
    project_only: bool,
    project_roots: &[PathBuf],
    only_actionable: bool,
    query: &str,
) -> Vec<usize> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    sessions
        .iter()
        .enumerate()
        .filter(|(_, s)| source_filter.is_none_or(|wanted| s.source == wanted))
        .filter(|(_, s)| !project_only || project_roots.is_empty() || matches_project(&s.cwd, project_roots))
        .filter(|(_, s)| !only_actionable || s.sync_status.is_actionable())
        .filter(|(_, s)| {
            if words.is_empty() {
                return true;
            }
            let hay = format!(
                "{} {} {} {} {}",
                s.display_title().to_lowercase(),
                s.source.label().to_lowercase(),
                s.source.short_label().to_lowercase(),
                s.model.as_deref().unwrap_or_default().to_lowercase(),
                s.cwd.to_string_lossy().to_lowercase(),
            );
            words.iter().all(|w| hay.contains(w.as_str()))
        })
        .map(|(ix, _)| ix)
        .collect()
}

/// Count discovered sessions per [`SourceKind`] within the current project scope.
pub(crate) fn counts_by_source(sessions: &[DiscoveredSession], project_only: bool, project_roots: &[PathBuf]) -> Vec<(SourceKind, usize)> {
    let mut out = Vec::new();
    for kind in [SourceKind::Pi, SourceKind::ClaudeCode, SourceKind::Codex, SourceKind::OpenCode, SourceKind::DoveBackup] {
        let count = sessions
            .iter()
            .filter(|s| s.source == kind)
            .filter(|s| !project_only || project_roots.is_empty() || matches_project(&s.cwd, project_roots))
            .count();
        if count > 0 || kind != SourceKind::DoveBackup {
            out.push((kind, count));
        }
    }
    out
}

/// Default selection after a scan: every visible session that is `New` or `Updated`.
pub(crate) fn default_selection(sessions: &[DiscoveredSession], visible: &[usize]) -> HashSet<(SourceKind, String)> {
    visible.iter().map(|&ix| &sessions[ix]).filter(|s| s.sync_status.is_actionable()).map(|s| (s.source, s.source_id.clone())).collect()
}

/// Human-readable summary after an import batch finishes.
pub(crate) fn summary_message(report: &ImportReport) -> String {
    let mut parts = Vec::new();
    if report.imported > 0 {
        parts.push(format!("{} imported", report.imported));
    }
    if report.updated > 0 {
        parts.push(format!("{} updated", report.updated));
    }
    if report.skipped > 0 {
        parts.push(format!("{} skipped", report.skipped));
    }
    if report.diverged > 0 {
        parts.push(format!("{} kept local", report.diverged));
    }
    if report.failed > 0 {
        parts.push(format!("{} failed", report.failed));
    }
    if parts.is_empty() { "Nothing to import.".to_owned() } else { format!("Sessions: {}.", parts.join(", ")) }
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

fn project_roots_for(root: &Path) -> Vec<PathBuf> {
    let mut roots = vec![root.to_path_buf()];
    // Git reports canonical worktree paths; the project root may use a
    // symlinked spelling (/var vs /private/var on macOS) or an 8.3 short path
    // on Windows while canonicalize adds a `\\?\` prefix.
    let mut canonical_roots = vec![std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf())];
    if let Ok(out) = git_read(root, &["worktree", "list", "--porcelain"]) {
        for (tree, _) in parse_worktrees(&out) {
            let canonical_tree = std::fs::canonicalize(&tree).unwrap_or_else(|_| tree.clone());
            if !canonical_roots.iter().any(|known| dove_os::paths::same_path(known, &canonical_tree))
                && !roots.iter().any(|known| dove_os::paths::same_path(known, &tree))
            {
                canonical_roots.push(canonical_tree);
                roots.push(tree);
            }
        }
    }
    roots
}

/// Modal dialog for discovering, importing, backing up, and restoring sessions.
pub struct SessionsDialog {
    tab: SessionsTab,
    /// Active workspace folder, if a project is open.
    project_root: Option<PathBuf>,
    project_roots: Vec<PathBuf>,
    /// When set, the Import tab displays sessions from this picked file/folder
    /// (such as a backup bundle or custom export folder) instead of the default
    /// auto-discovered tool roots.
    custom_path: Option<PathBuf>,
    scan_state: ScanState,
    sessions: Vec<DiscoveredSession>,
    warnings: Vec<String>,
    source_filter: Option<SourceKind>,
    project_only: bool,
    only_actionable: bool,
    search: Entity<InputState>,
    visible: Vec<usize>,
    selected: HashSet<(SourceKind, String)>,
    busy: bool,
    status_line: Option<String>,
    // Backup tab options:
    backup_project_only: bool,
    backup_include_imported: bool,
    backup_format: BackupFormat,
    scroll: ScrollHandle,
    focus_handle: FocusHandle,
    _task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl Focusable for SessionsDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl SessionsDialog {
    pub fn new(tab: SessionsTab, project_root: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Filter by title, tool, model, or folder…"));
        let subscriptions = vec![cx.subscribe(&search, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.refilter(false, cx);
            }
        })];
        let project_roots = project_root.iter().cloned().collect();
        let mut this = Self {
            tab,
            project_root,
            project_roots,
            custom_path: None,
            scan_state: ScanState::Loading,
            sessions: Vec::new(),
            warnings: Vec::new(),
            source_filter: None,
            project_only: false,
            only_actionable: false,
            search,
            visible: Vec::new(),
            selected: HashSet::new(),
            busy: false,
            status_line: None,
            backup_project_only: false,
            backup_include_imported: true,
            backup_format: BackupFormat::Jsonl,
            scroll: ScrollHandle::new(),
            focus_handle: cx.focus_handle(),
            _task: None,
            _subscriptions: subscriptions,
        };
        this.focus_handle.focus(window, cx);
        this.start_scan(cx);
        this
    }

    pub fn set_tab(&mut self, tab: SessionsTab, cx: &mut Context<Self>) {
        self.tab = tab;
        cx.notify();
    }

    fn start_scan(&mut self, cx: &mut Context<Self>) {
        self.scan_state = ScanState::Loading;
        let root = self.project_root.clone();
        let custom = self.custom_path.clone();
        let job = cx.background_executor().spawn(async move {
            let roots = root.as_deref().map(project_roots_for).unwrap_or_default();
            let scan = match &custom {
                Some(path) => sessions::scan_path(path),
                None => sessions::scan_external(&SourceKind::ALL_EXTERNAL),
            };
            (roots, scan)
        });
        self._task = Some(cx.spawn(async move |this, cx| {
            let (roots, result) = job.await;
            let _ = this.update(cx, |this, cx| {
                this.project_roots = roots;
                match result {
                    Ok(report) => {
                        this.sessions = report.sessions;
                        this.warnings = report.warnings;
                        this.scan_state = ScanState::Loaded;
                        this.refilter(true, cx);
                    }
                    Err(err) => {
                        this.scan_state = ScanState::Failed(format!("Could not scan sessions: {err:#}"));
                        cx.notify();
                    }
                }
            });
        }));
        cx.notify();
    }

    fn refilter(&mut self, reset_selection: bool, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value();
        self.visible =
            filter_visible(&self.sessions, self.source_filter, self.project_only, &self.project_roots, self.only_actionable, &query);
        if reset_selection {
            self.selected = default_selection(&self.sessions, &self.visible);
        }
        cx.notify();
    }

    fn toggle_row(&mut self, key: (SourceKind, String), cx: &mut Context<Self>) {
        if !self.selected.remove(&key) {
            self.selected.insert(key);
        }
        cx.notify();
    }

    fn select_all_actionable(&mut self, cx: &mut Context<Self>) {
        self.selected = default_selection(&self.sessions, &self.visible);
        cx.notify();
    }

    fn clear_selection(&mut self, cx: &mut Context<Self>) {
        self.selected.clear();
        cx.notify();
    }

    fn pick_custom_path(&mut self, restore_mode: bool, cx: &mut Context<Self>) {
        let prompt = if restore_mode { "Choose backup file" } else { "Choose sessions file or folder" };
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: !restore_mode,
            multiple: false,
            prompt: Some(prompt.into()),
        });
        self._task = Some(cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            let _ = this.update(cx, |this, cx| {
                this.custom_path = Some(path);
                this.source_filter = None;
                this.project_only = false;
                this.tab = SessionsTab::Import;
                this.status_line = None;
                this.start_scan(cx);
            });
        }));
    }

    fn clear_custom_path(&mut self, cx: &mut Context<Self>) {
        self.custom_path = None;
        self.source_filter = None;
        self.start_scan(cx);
    }

    fn run_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let chosen: Vec<DiscoveredSession> =
            self.sessions.iter().filter(|s| self.selected.contains(&(s.source, s.source_id.clone()))).cloned().collect();
        if chosen.is_empty() {
            return;
        }
        self.busy = true;
        self.status_line = Some(format!("Importing {} session(s)…", chosen.len()));
        cx.notify();

        let job = cx.background_executor().spawn(async move { sessions::import(&chosen, &ImportOptions::default()) });
        let this = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = job.await;
                let _ = this.update_in(cx, |this, window, cx| {
                    this.busy = false;
                    match res {
                        Ok(report) => {
                            let msg = summary_message(&report);
                            this.status_line = Some(msg.clone());
                            let level = if report.failed > 0 { NoticeLevel::Error } else { NoticeLevel::Success };
                            crate::workspace::notify(window, cx, level, msg);
                            // Re-scan so imported rows immediately show "Imported".
                            this.start_scan(cx);
                        }
                        Err(err) => {
                            let msg = format!("Import failed: {err:#}");
                            this.status_line = Some(msg.clone());
                            crate::workspace::notify(window, cx, NoticeLevel::Error, msg);
                            cx.notify();
                        }
                    }
                });
            })
            .detach();
    }

    fn run_export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let start_dir = self.project_root.clone().or_else(dove_home::home_dir).unwrap_or_else(|| PathBuf::from("."));
        let suggested = match self.backup_format {
            BackupFormat::Jsonl => "dove-sessions.jsonl",
            BackupFormat::Sqlite => "dove-backup.db",
        };
        let picked = cx.prompt_for_new_path(&start_dir, Some(suggested));
        let options = match self.backup_format {
            BackupFormat::Sqlite => ExportOptions::default(),
            BackupFormat::Jsonl => ExportOptions {
                project_roots: if self.backup_project_only { self.project_roots.clone() } else { Vec::new() },
                session_ids: Vec::new(),
                exclude_imported: !self.backup_include_imported,
            },
        };
        let this = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let Ok(Ok(Some(dest))) = picked.await else { return };
                let _ = this.update(cx, |this, cx| {
                    this.busy = true;
                    this.status_line = Some("Exporting backup…".to_owned());
                    cx.notify();
                });
                let result = cx.background_executor().spawn(async move { sessions::export(&dest, &options) }).await;
                let _ = this.update_in(cx, |this, window, cx| {
                    this.busy = false;
                    match result {
                        Ok(report) => {
                            let msg = format!(
                                "Backed up {} session{} to {}",
                                report.sessions,
                                if report.sessions == 1 { "" } else { "s" },
                                home_relative(&report.path)
                            );
                            this.status_line = Some(msg.clone());
                            crate::workspace::notify(window, cx, NoticeLevel::Success, msg);
                        }
                        Err(err) => {
                            let msg = format!("Backup failed: {err:#}");
                            this.status_line = Some(msg.clone());
                            crate::workspace::notify(window, cx, NoticeLevel::Error, msg);
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
    }

    fn dismiss(&mut self, _: &Escape, _: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        cx.emit(SessionsDialogDone);
    }

    fn render_tabs(&self, t: &Tokens, cx: &mut Context<Self>) -> impl IntoElement {
        let tab_btn = |id: &'static str, label: &'static str, which: SessionsTab| {
            let on = self.tab == which;
            div()
                .id(id)
                .flex_none()
                .px(px(12.))
                .py(px(5.))
                .rounded(px(6.))
                .cursor_pointer()
                .when(on, |this| this.bg(t.surface_active))
                .hover(|this| this.bg(if on { t.surface_step(0.14) } else { t.surface_hover }))
                .on_click(cx.listener(move |this, _, _, cx| this.set_tab(which, cx)))
                .child(
                    div()
                        .whitespace_nowrap()
                        .text_size(px(12.5))
                        .line_height(px(15.))
                        .when(on, |this| this.font_weight(FontWeight::MEDIUM).text_color(t.text))
                        .when(!on, |this| this.text_color(t.text_secondary))
                        .child(label),
                )
        };
        h_flex()
            .flex_none()
            .gap(px(2.))
            .p(px(2.))
            .rounded(px(8.))
            .bg(t.surface_subtle)
            .child(tab_btn("sessions-tab-import", "Import sessions", SessionsTab::Import))
            .child(tab_btn("sessions-tab-backup", "Backup & restore", SessionsTab::Backup))
    }

    fn render_import_tab(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let counts = counts_by_source(&self.sessions, self.project_only, &self.project_roots);
        let total_in_scope: usize = counts.iter().map(|(_, c)| *c).sum();

        let pill = |id: &'static str, label: String, active: bool, target: Option<SourceKind>| {
            div()
                .id(id)
                .px(px(9.))
                .py(px(3.))
                .rounded(px(99.))
                .cursor_pointer()
                .border_1()
                .border_color(if active { t.accent_border } else { t.border_default })
                .bg(if active { t.accent_tint } else { t.surface_subtle })
                .hover(|this| this.bg(if active { t.accent_tint } else { t.border_default }))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.source_filter = target;
                    this.refilter(false, cx);
                }))
                .child(
                    div()
                        .text_size(px(11.5))
                        .line_height(px(15.))
                        .text_color(if active { t.accent } else { t.text_secondary })
                        .child(label),
                )
        };

        let mut source_bar =
            h_flex().flex_wrap().gap(px(6.)).child(pill("src-all", format!("All ({total_in_scope})"), self.source_filter.is_none(), None));
        for (kind, count) in counts {
            let id = match kind {
                SourceKind::Pi => "src-pi",
                SourceKind::ClaudeCode => "src-claude",
                SourceKind::Codex => "src-codex",
                SourceKind::OpenCode => "src-opencode",
                SourceKind::DoveBackup => "src-backup",
            };
            source_bar = source_bar.child(pill(id, format!("{} ({count})", kind.label()), self.source_filter == Some(kind), Some(kind)));
        }

        let pick_btn = h_flex()
            .id("sessions-pick-path")
            .flex_none()
            .gap(px(5.))
            .px(px(9.))
            .h(px(30.))
            .rounded(px(7.))
            .border_1()
            .border_color(t.border_strong)
            .cursor_pointer()
            .hover(|this| this.bg(t.hover_bg))
            .on_click(cx.listener(|this, _, _, cx| this.pick_custom_path(false, cx)))
            .child(Icon::new(IconName::FolderOpen).size(px(12.5)).text_color(t.text_muted))
            .child(div().whitespace_nowrap().text_size(px(11.5)).text_color(t.text_secondary).child("From file / folder…"));

        let custom_banner = self.custom_path.as_ref().map(|path| {
            h_flex()
                .w_full()
                .px(px(10.))
                .py(px(6.))
                .gap(px(8.))
                .rounded(px(7.))
                .bg(t.surface_subtle)
                .child(Icon::new(IconName::FolderOpen).size(px(13.)).text_color(t.accent))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(11.5))
                        .text_color(t.text_secondary)
                        .child(format!("Showing sessions from {}", home_relative(path))),
                )
                .child(
                    div()
                        .id("sessions-clear-custom")
                        .cursor_pointer()
                        .text_size(px(11.5))
                        .text_color(t.accent)
                        .on_click(cx.listener(|this, _, _, cx| this.clear_custom_path(cx)))
                        .child("Back to detected tools"),
                )
        });

        let has_project = self.project_root.is_some();
        let search_row = h_flex()
            .w_full()
            .flex_wrap()
            .gap(px(8.))
            .child(
                h_flex()
                    .flex_1()
                    .min_w(px(180.))
                    .h(px(30.))
                    .px(px(8.))
                    .gap(px(7.))
                    .rounded(px(7.))
                    .bg(t.surface_subtle)
                    .border_1()
                    .border_color(t.border_default)
                    .child(Icon::new(IconName::Search).size(px(13.5)).text_color(t.text_muted))
                    .child(div().flex_1().min_w_0().child(Input::new(&self.search).appearance(false).px_0().py_0().text_size(px(12.5)))),
            )
            .when(has_project, |this| {
                this.child(
                    h_flex()
                        .id("sessions-project-only")
                        .flex_none()
                        .gap(px(6.))
                        .px(px(8.))
                        .h(px(30.))
                        .rounded(px(7.))
                        .border_1()
                        .border_color(if self.project_only { t.accent_border } else { t.border_default })
                        .bg(if self.project_only { t.accent_tint } else { t.surface_subtle })
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.project_only = !this.project_only;
                            this.refilter(false, cx);
                        }))
                        .child(kit::checkbox(self.project_only, t))
                        .child(div().whitespace_nowrap().text_size(px(11.5)).text_color(t.text_secondary).child("This project")),
                )
            })
            .child(
                h_flex()
                    .id("sessions-only-actionable")
                    .flex_none()
                    .gap(px(6.))
                    .px(px(8.))
                    .h(px(30.))
                    .rounded(px(7.))
                    .border_1()
                    .border_color(if self.only_actionable { t.accent_border } else { t.border_default })
                    .bg(if self.only_actionable { t.accent_tint } else { t.surface_subtle })
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.only_actionable = !this.only_actionable;
                        this.refilter(false, cx);
                    }))
                    .child(kit::checkbox(self.only_actionable, t))
                    .child(div().whitespace_nowrap().text_size(px(11.5)).text_color(t.text_secondary).child("New & updated")),
            )
            .child(pick_btn);

        let now = now_ms();
        let list: AnyElement = match &self.scan_state {
            ScanState::Loading => div()
                .w_full()
                .py(px(36.))
                .text_center()
                .text_size(px(12.5))
                .text_color(t.text_muted)
                .child("Scanning Pi, Claude Code, Codex, and OpenCode…")
                .into_any_element(),
            ScanState::Failed(err) => {
                div().w_full().py(px(28.)).text_center().text_size(px(12.5)).text_color(t.red).child(err.clone()).into_any_element()
            }
            ScanState::Loaded if self.visible.is_empty() => div()
                .w_full()
                .py(px(32.))
                .text_center()
                .text_size(px(12.5))
                .text_color(t.text_muted)
                .child(if self.sessions.is_empty() {
                    "No external sessions found on this computer. Use “From file / folder…” to pick a path."
                } else {
                    "No sessions match the current filters."
                })
                .into_any_element(),
            ScanState::Loaded => {
                let rows: Vec<AnyElement> = self
                    .visible
                    .iter()
                    .enumerate()
                    .map(|(row_ix, &ix)| {
                        let s = &self.sessions[ix];
                        let key = (s.source, s.source_id.clone());
                        let checked = self.selected.contains(&key);
                        let (badge_bg, badge_fg) = match s.sync_status {
                            SyncStatus::New => (t.accent_tint, t.accent),
                            SyncStatus::Updated { .. } => (t.border_default, t.yellow),
                            SyncStatus::Imported { .. } => (t.surface_step(0.063), t.text_muted),
                            SyncStatus::Diverged { .. } => (t.surface_step(0.063), t.text_muted),
                        };
                        let folder = s
                            .cwd
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| home_relative(&s.cwd).to_string());
                        let mut meta = vec![format!("{} msg", s.message_count), folder];
                        if let Some(model) = &s.model {
                            meta.push(model.clone());
                        }
                        h_flex()
                            .id(("session-import-row", row_ix))
                            .w_full()
                            .px(px(10.))
                            .py(px(8.))
                            .gap(px(10.))
                            .rounded(px(7.))
                            .border_b_1()
                            .border_color(t.surface_subtle)
                            .cursor_pointer()
                            .hover(|this| this.bg(t.hover_bg))
                            .on_click(cx.listener(move |this, _, _, cx| this.toggle_row(key.clone(), cx)))
                            .child(kit::checkbox(checked, t))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(2.))
                                    .child(
                                        h_flex()
                                            .min_w_0()
                                            .gap(px(6.))
                                            .child(
                                                div()
                                                    .flex_none()
                                                    .px(px(6.))
                                                    .py(px(1.))
                                                    .rounded(px(5.))
                                                    .bg(t.surface_active)
                                                    .text_size(px(10.5))
                                                    .text_color(t.text_secondary)
                                                    .child(s.source.short_label()),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .text_size(px(12.5))
                                                    .text_color(t.text)
                                                    .child(s.display_title().to_owned()),
                                            ),
                                    )
                                    .child(div().min_w_0().truncate().text_size(px(11.)).text_color(t.text_muted).child(meta.join(" · "))),
                            )
                            .child(
                                v_flex()
                                    .flex_none()
                                    .items_end()
                                    .gap(px(3.))
                                    .child(
                                        div()
                                            .px(px(6.))
                                            .py(px(1.))
                                            .rounded(px(99.))
                                            .bg(badge_bg)
                                            .text_size(px(10.5))
                                            .text_color(badge_fg)
                                            .child(s.sync_status.label()),
                                    )
                                    .child(div().text_size(px(10.5)).text_color(t.text_muted).child(when(s.updated_at, now))),
                            )
                            .into_any_element()
                    })
                    .collect();
                v_flex()
                    .id("sessions-import-list")
                    .w_full()
                    .h(px(310.))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .rounded(px(8.))
                    .border_1()
                    .border_color(t.border_subtle)
                    .bg(t.surface_subtle)
                    .children(rows)
                    .into_any_element()
            }
        };

        let selected_count = self.sessions.iter().filter(|s| self.selected.contains(&(s.source, s.source_id.clone()))).count();
        let can_import = !self.busy && selected_count > 0;

        let footer =
            h_flex()
                .w_full()
                .gap(px(8.))
                .child(
                    div()
                        .id("sessions-select-new")
                        .flex_none()
                        .whitespace_nowrap()
                        .cursor_pointer()
                        .text_size(px(11.5))
                        .text_color(t.accent)
                        .on_click(cx.listener(|this, _, _, cx| this.select_all_actionable(cx)))
                        .child("Select all new"),
                )
                .child(
                    div()
                        .id("sessions-clear-sel")
                        .flex_none()
                        .whitespace_nowrap()
                        .cursor_pointer()
                        .text_size(px(11.5))
                        .text_color(t.text_muted)
                        .hover(|this| this.text_color(t.text))
                        .on_click(cx.listener(|this, _, _, cx| this.clear_selection(cx)))
                        .child("Clear"),
                )
                .child(
                    div().flex_1().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(
                        self.status_line.clone().unwrap_or_else(|| "Dove backs up dove.db automatically before importing.".to_owned()),
                    ),
                )
                .child(
                    div()
                        .id("sessions-cancel")
                        .flex_none()
                        .whitespace_nowrap()
                        .px(px(10.))
                        .py(px(5.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(t.border_strong)
                        .cursor_pointer()
                        .text_size(px(12.))
                        .text_color(t.text)
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(SessionsDialogDone)))
                        .child("Close"),
                )
                .child(
                    div()
                        .id("sessions-import-submit")
                        .flex_none()
                        .whitespace_nowrap()
                        .px(px(12.))
                        .py(px(5.))
                        .rounded(px(6.))
                        .bg(t.accent)
                        .when(can_import, |this| this.cursor_pointer())
                        .when(!can_import, |this| this.opacity(0.45))
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.on_primary)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if can_import {
                                this.run_import(window, cx);
                            }
                        }))
                        .child(if self.busy {
                            "Importing…".to_owned()
                        } else if selected_count > 0 {
                            format!("Import selected ({selected_count})")
                        } else {
                            "Import selected".to_owned()
                        }),
                );

        v_flex()
            .w_full()
            .gap(px(10.))
            .child(source_bar)
            .children(custom_banner)
            .child(search_row)
            .child(list)
            .child(footer)
            .into_any_element()
    }

    fn render_backup_tab(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let format_pill = |id: &'static str, title: &'static str, desc: &'static str, fmt: BackupFormat| {
            let on = self.backup_format == fmt;
            v_flex()
                .id(id)
                .flex_1()
                .min_w(px(220.))
                .p(px(10.))
                .gap(px(3.))
                .rounded(px(8.))
                .border_1()
                .border_color(if on { t.accent_border } else { t.border_default })
                .bg(if on { t.accent_tint } else { t.surface_subtle })
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.backup_format = fmt;
                    cx.notify();
                }))
                .child(div().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(title))
                .child(div().text_size(px(11.5)).text_color(t.text_muted).child(desc))
        };

        let is_jsonl = self.backup_format == BackupFormat::Jsonl;
        let has_project = self.project_root.is_some();

        let export_card = v_flex()
            .w_full()
            .p(px(14.))
            .gap(px(10.))
            .rounded(px(10.))
            .border_1()
            .border_color(t.border_default)
            .bg(t.surface_subtle)
            .child(
                v_flex()
                    .gap(px(2.))
                    .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Back up Dove sessions"))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(t.text_muted)
                            .child("Save your Dove chats so you can move them to another computer or restore them later."),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .gap(px(8.))
                    .child(format_pill(
                        "backup-fmt-jsonl",
                        "Portable bundle (.jsonl)",
                        "Cross-OS, filterable by project, merges cleanly on restore.",
                        BackupFormat::Jsonl,
                    ))
                    .child(format_pill(
                        "backup-fmt-sqlite",
                        "SQLite snapshot (.db)",
                        "Atomic copy of your entire dove.db database.",
                        BackupFormat::Sqlite,
                    )),
            )
            .when(is_jsonl, |this| {
                this.child(
                    h_flex()
                        .gap(px(16.))
                        .when(has_project, |this| {
                            this.child(
                                h_flex()
                                    .id("backup-project-only")
                                    .gap(px(6.))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.backup_project_only = !this.backup_project_only;
                                        cx.notify();
                                    }))
                                    .child(kit::checkbox(self.backup_project_only, t))
                                    .child(div().text_size(px(12.)).text_color(t.text_secondary).child("Only this project")),
                            )
                        })
                        .child(
                            h_flex()
                                .id("backup-include-imported")
                                .gap(px(6.))
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.backup_include_imported = !this.backup_include_imported;
                                    cx.notify();
                                }))
                                .child(kit::checkbox(self.backup_include_imported, t))
                                .child(div().text_size(px(12.)).text_color(t.text_secondary).child("Include imported sessions")),
                        ),
                )
            })
            .child(
                h_flex().w_full().justify_end().child(
                    h_flex()
                        .id("backup-export-btn")
                        .gap(px(6.))
                        .px(px(12.))
                        .py(px(6.))
                        .rounded(px(6.))
                        .bg(t.accent)
                        .cursor_pointer()
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.on_primary)
                        .on_click(cx.listener(|this, _, window, cx| this.run_export(window, cx)))
                        .child(Icon::new(IconName::Save).size(px(13.)).text_color(t.on_primary))
                        .child("Export backup…"),
                ),
            );

        let restore_card = v_flex()
            .w_full()
            .p(px(14.))
            .gap(px(10.))
            .rounded(px(10.))
            .border_1()
            .border_color(t.border_default)
            .bg(t.surface_subtle)
            .child(
                v_flex()
                    .gap(px(2.))
                    .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Restore from backup"))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(t.text_muted)
                            .child("Open a .jsonl bundle or another machine's dove.db to preview and restore sessions without duplicating existing chats."),
                    ),
            )
            .child(
                h_flex().w_full().justify_end().child(
                    h_flex()
                        .id("backup-restore-btn")
                        .gap(px(6.))
                        .px(px(12.))
                        .py(px(6.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(t.border_strong)
                        .cursor_pointer()
                        .hover(|this| this.bg(t.hover_bg))
                        .text_size(px(12.))
                        .text_color(t.text)
                        .on_click(cx.listener(|this, _, _, cx| this.pick_custom_path(true, cx)))
                        .child(Icon::new(IconName::FolderOpen).size(px(13.)).text_color(t.text_muted))
                        .child("Choose backup file…"),
                ),
            );

        let footer = h_flex()
            .w_full()
            .gap(px(8.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(11.5))
                    .text_color(t.text_muted)
                    .child(self.status_line.clone().unwrap_or_else(|| "Backups stay local on your machine.".to_owned())),
            )
            .child(
                div()
                    .id("backup-close")
                    .px(px(10.))
                    .py(px(5.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(t.border_strong)
                    .cursor_pointer()
                    .text_size(px(12.))
                    .text_color(t.text)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(SessionsDialogDone)))
                    .child("Close"),
            );

        v_flex().w_full().gap(px(12.)).child(export_card).child(restore_card).child(footer).into_any_element()
    }
}

impl Render for SessionsDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let header = h_flex()
            .w_full()
            .gap(px(10.))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(px(15.))
                            .line_height(px(18.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text)
                            .child("Sessions"),
                    )
                    .child(div().text_size(px(11.5)).text_color(t.text_muted).child(
                        "Bring chats from Pi, Claude Code, Codex, OpenCode, or a custom folder into Dove, or back up your history.",
                    )),
            )
            .child(self.render_tabs(&t, cx))
            .child(
                div()
                    .id("sessions-dialog-close")
                    .size(px(26.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .hover(|this| this.bg(t.hover_bg))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(SessionsDialogDone)))
                    .child(Icon::new(IconName::X).size(px(14.)).text_color(t.text_muted)),
            );

        let body = match self.tab {
            SessionsTab::Import => self.render_import_tab(&t, cx),
            SessionsTab::Backup => self.render_backup_tab(&t, cx),
        };

        div()
            .id("sessions-dialog-backdrop")
            .track_focus(&self.focus_handle)
            .capture_action(cx.listener(Self::dismiss))
            .on_key_down(cx.listener(|_, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    cx.emit(SessionsDialogDone);
                }
            }))
            .absolute()
            .inset_0()
            .bg(t.scrim)
            .px(px(16.))
            .flex()
            .justify_center()
            .items_start()
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.emit(SessionsDialogDone)))
            .child(
                div()
                    .id("sessions-dialog")
                    .mt(px(36.))
                    .w(px(720.))
                    .max_w_full()
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .pt(px(16.))
                    .px(px(20.))
                    .pb(px(16.))
                    .rounded(px(14.))
                    .border_1()
                    .border_color(t.border_default)
                    .bg(t.raised_bg)
                    .shadow(vec![t.drop_shadow(20., 50., 0xc0)])
                    .font_family(t.ui_font.clone())
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(header)
                    .child(body),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn sample(source: SourceKind, id: &str, cwd: &str, title: &str, status: SyncStatus) -> DiscoveredSession {
        DiscoveredSession {
            source,
            source_id: id.into(),
            source_path: PathBuf::from("/tmp/x.jsonl"),
            cwd: PathBuf::from(cwd),
            title: Some(title.into()),
            first_prompt: None,
            model: Some("deepseek/deepseek-chat".into()),
            created_at: 100,
            updated_at: 200,
            message_count: 4,
            fingerprint: "abc".into(),
            sync_status: status,
        }
    }

    #[test]
    fn filters_by_source_project_actionable_and_query() {
        let roots = [PathBuf::from("/work/dove")];
        let items = vec![
            sample(SourceKind::Pi, "1", "/work/dove", "Fix session tree", SyncStatus::New),
            sample(SourceKind::ClaudeCode, "2", "/work/other", "Build cache", SyncStatus::Imported { session_id: "s2".into() }),
            sample(SourceKind::Codex, "3", "/work/dove/sub", "Add tests", SyncStatus::Updated { session_id: "s3".into() }),
        ];

        assert_eq!(filter_visible(&items, None, false, &roots, false, ""), vec![0, 1, 2]);
        assert_eq!(filter_visible(&items, None, true, &roots, false, ""), vec![0, 2]);
        assert_eq!(filter_visible(&items, Some(SourceKind::Pi), false, &roots, false, ""), vec![0]);
        assert_eq!(filter_visible(&items, None, false, &roots, true, ""), vec![0, 2]);
        assert_eq!(filter_visible(&items, None, false, &roots, false, "codex tests"), vec![2]);

        let sel = default_selection(&items, &[0, 1, 2]);
        assert!(sel.contains(&(SourceKind::Pi, "1".into())));
        assert!(!sel.contains(&(SourceKind::ClaudeCode, "2".into())));
        assert!(sel.contains(&(SourceKind::Codex, "3".into())));
    }

    #[test]
    fn project_roots_include_real_git_worktrees() {
        let base = std::env::temp_dir().join(format!(
            "dove-session-roots-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let (root, tree) = (base.join("main"), base.join("task"));
        std::fs::create_dir_all(&root).unwrap();
        dove_git::cli::git_checked(&root, &["init", "-q", "-b", "main"]).unwrap();
        std::fs::write(root.join("a.txt"), "initial\n").unwrap();
        dove_git::cli::git_checked(&root, &["add", "a.txt"]).unwrap();
        dove_git::cli::git_checked(
            &root,
            &["-c", "user.name=Test", "-c", "user.email=test@example.invalid", "commit", "-q", "-m", "initial"],
        )
        .unwrap();
        dove_git::cli::git_checked(&root, &["worktree", "add", "-q", "-b", "task", tree.to_str().unwrap()]).unwrap();
        let roots = project_roots_for(&root);
        assert_eq!(roots.len(), 2);
        assert!(roots.iter().any(|path| path == &root));
        assert!(roots.iter().any(|path| std::fs::canonicalize(path).unwrap() == std::fs::canonicalize(&tree).unwrap()));
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn summary_message_formats_non_zero_counts() {
        let rep = ImportReport { imported: 3, updated: 1, skipped: 2, diverged: 0, failed: 0, backup_path: None, items: Vec::new() };
        assert_eq!(summary_message(&rep), "Sessions: 3 imported, 1 updated, 2 skipped.");
    }
}
