//! Check for updates and surface what changed: asks GitHub for dove's latest
//! published release (a tag pushed before its release is out doesn't count),
//! shows when a newer release is available on the top bar and in Settings, and
//! notices on launch when dove itself was updated or rebuilt so a one-time
//! "Updated" banner and in-app "What's new" dialog can tell the user what
//! landed.

pub mod cli;
pub mod install;

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::SystemTime,
};

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::*;

use crate::{
    kit::{self, Btn, Control as _},
    pages::flows::add::{fetch_text, github_api},
    settings::state::AppState,
    theme::{Tokens, tokens, with_alpha},
};

/// Where dove's releases are published, on GitHub.
pub(crate) const REPOSITORY: &str = "doveide/dove";
const REPO_URL_PREFIX: &str = "https://github.com/doveide/dove/";
const DOWNLOAD_URL_PREFIX: &str = "https://github.com/doveide/dove/releases/download/";
pub const RELEASES: &str = "https://github.com/doveide/dove/releases";
const COMMIT_BASE: &str = "https://github.com/doveide/dove/commit";

/// This build's version ("0.1.4").
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// The packaged source revision, or `local build` without supplied provenance.
pub const COMMIT: &str = env!("DOVE_COMMIT");
/// The packaged revision's subject, or empty for a local build.
pub const COMMIT_SUBJECT: &str = env!("DOVE_COMMIT_SUBJECT");
/// The packaged revision's commit date (`YYYY-MM-DD`), or empty for a local build.
pub const COMMIT_DATE: &str = env!("DOVE_COMMIT_DATE");

/// A version as three numbers and whether it is a release, from "v0.1.4"
/// or "0.1.4": a pre-release ("0.2.0-beta.1") comes before the release of
/// its numbers.
fn parse(tag: &str) -> Option<((u64, u64, u64), bool)> {
    let tag = tag.trim().trim_start_matches('v');
    let (numbers, release) = match tag.split_once('-') {
        Some((numbers, _)) => (numbers, false),
        None => (tag.split('+').next()?, true),
    };
    let mut parts = numbers.split('.');
    let numbers = (parts.next()?.parse().ok()?, parts.next()?.parse().ok()?, parts.next()?.parse().ok()?);
    parts.next().is_none().then_some((numbers, release))
}

/// Compare two semantic version tags (`"0.1.4"` vs `"v0.1.10"`).
pub(crate) fn compare_version(current: &str, candidate: &str) -> Option<std::cmp::Ordering> {
    Some(parse(current)?.cmp(&parse(candidate)?))
}

/// Whether `commit` is a real git revision (not empty or the `build.rs` fallback).
pub(crate) fn valid_commit(commit: &str) -> Option<&str> {
    let commit = commit.trim();
    (!commit.is_empty() && !commit.contains(' ') && commit != "unknown").then_some(commit)
}

/// Stable identifier for a build: `"0.1.4+a5244e13"`, or `"0.1.4"` without a commit.
fn build_id(version: &str, commit: &str) -> String {
    match valid_commit(commit) {
        Some(commit) => format!("{version}+{commit}"),
        None => version.to_owned(),
    }
}

/// This running build's identifier.
pub fn current_build_id() -> String {
    build_id(VERSION, COMMIT)
}

/// Abbreviated build revision and date for Settings › About Dove.
pub fn build_meta() -> Option<String> {
    build_meta_of(COMMIT, COMMIT_DATE)
}

pub(crate) fn display_commit(commit: &str) -> &str {
    commit.get(..8).unwrap_or(commit)
}

fn build_meta_of(commit: &str, date: &str) -> Option<String> {
    let commit = valid_commit(commit).map(display_commit);
    let date = (!date.trim().is_empty()).then_some(date.trim());
    match (commit, date) {
        (Some(commit), Some(date)) => Some(format!("{commit} \u{b7} {date}")),
        (Some(commit), None) => Some(commit.to_owned()),
        (None, Some(date)) => Some(date.to_owned()),
        (None, None) => None,
    }
}

fn split_build(id: &str) -> (&str, Option<&str>) {
    match id.split_once('+') {
        Some((version, commit)) if !commit.is_empty() => (version, Some(commit)),
        _ => (id, None),
    }
}

/// Parsed fields of a GitHub release payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReleaseInfo {
    pub(crate) version: String,
    pub(crate) notes: Option<String>,
    pub(crate) url: Option<String>,
    pub(crate) assets: Vec<install::ReleaseAsset>,
}

fn allowed_download_url(url: &str) -> bool {
    if let Some(rest) = url.strip_prefix(DOWNLOAD_URL_PREFIX) {
        return !rest.is_empty() && !rest.contains("..") && !rest.contains('\\');
    }
    let automation = std::env::var_os("DOVE_AUTOMATION").is_some_and(|v| v == "1");
    if automation {
        let api = github_api();
        if !api.is_empty()
            && let Some(rest) = url.strip_prefix(&api)
            && rest.starts_with('/')
            && !rest.contains("..")
            && !rest.contains('\\')
        {
            return true;
        }
    }
    false
}

/// Read version, release notes body, HTML URL, and downloadable assets from
/// GitHub's release JSON.
pub(crate) fn parse_release(release: &str) -> Option<ReleaseInfo> {
    let release: serde_json::Value = serde_json::from_str(release).ok()?;
    let tag = release.get("tag_name")?.as_str()?;
    let version = tag.trim().trim_start_matches('v').to_owned();
    if version.is_empty() {
        return None;
    }
    let notes = release.get("body").and_then(serde_json::Value::as_str).map(str::trim).filter(|body| !body.is_empty()).map(str::to_owned);
    let url = release
        .get("html_url")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|url| url.starts_with(REPO_URL_PREFIX))
        .map(str::to_owned);
    let assets = release
        .get("assets")
        .and_then(serde_json::Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let name = item.get("name")?.as_str()?.trim();
                    let download = item.get("browser_download_url")?.as_str()?.trim();
                    if !install::is_safe_asset_filename(name) || !allowed_download_url(download) {
                        return None;
                    }
                    let size = item.get("size").and_then(serde_json::Value::as_u64).unwrap_or(0);
                    let digest =
                        item.get("digest").and_then(serde_json::Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
                    Some(install::ReleaseAsset { name: name.to_owned(), url: download.to_owned(), size, digest })
                })
                .collect()
        })
        .unwrap_or_default();
    Some(ReleaseInfo { version, notes, url, assets })
}

/// What the last check found.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum UpdateState {
    /// Not checked since dove started.
    #[default]
    Unknown,
    Checking,
    UpToDate {
        checked: SystemTime,
    },
    Newer {
        version: String,
        checked: SystemTime,
        notes: Option<String>,
        url: Option<String>,
        assets: Vec<install::ReleaseAsset>,
    },
    Failed(String),
}

/// Lifecycle of an in-app download and installation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum InstallState {
    #[default]
    Idle,
    Downloading {
        version: String,
        downloaded: u64,
        total: Option<u64>,
    },
    Ready(install::StagedUpdate),
    Applying {
        version: String,
    },
    Failed {
        version: String,
        error: String,
    },
}

/// Recorded on launch when `Settings::last_seen_build` differs from this build.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JustUpdated {
    pub previous: String,
    pub current: String,
    pub version_changed: bool,
    pub commit_subject: String,
    pub commit_date: String,
    pub release_notes: Option<String>,
    pub release_url: Option<String>,
}

impl JustUpdated {
    fn from_builds(previous: String, current: String, commit_subject: &str, commit_date: &str) -> Self {
        let (prev_version, _) = split_build(&previous);
        let (curr_version, _) = split_build(&current);
        Self {
            version_changed: prev_version != curr_version,
            previous,
            current,
            commit_subject: commit_subject.trim().to_owned(),
            commit_date: commit_date.trim().to_owned(),
            release_notes: None,
            release_url: None,
        }
    }

    /// Short title for the corner banner and tooltip.
    pub fn headline(&self) -> String {
        let (version, commit) = split_build(&self.current);
        match commit.filter(|_| !self.version_changed) {
            Some(commit) => format!("Updated Dove ({})", display_commit(commit)),
            None => format!("Updated to Dove {version}"),
        }
    }

    /// Secondary line explaining what changed.
    pub fn subtitle(&self) -> String {
        let (prev_version, prev_commit) = split_build(&self.previous);
        if self.version_changed {
            format!("Upgraded from {prev_version}")
        } else if !self.commit_subject.is_empty() {
            self.commit_subject.clone()
        } else if let Some(prev_commit) = prev_commit {
            format!("Rebuilt from {}", display_commit(prev_commit))
        } else {
            format!("Updated from {}", self.previous)
        }
    }
}

/// Compare `last_seen` with `current`, updating `last_seen` to `current`.
/// Returns `Some(JustUpdated)` only when a previous build was already recorded,
/// differs from `current`, and is not a version downgrade (never on a brand-new
/// install, first migration, or rollback to an older release).
fn detect_update_for(last_seen: &mut Option<String>, current: &str, commit_subject: &str, commit_date: &str) -> Option<JustUpdated> {
    let previous = last_seen.replace(current.to_owned())?;
    if previous == current {
        return None;
    }
    let (prev_version, _) = split_build(&previous);
    let (curr_version, _) = split_build(current);
    if let (Some(prev), Some(curr)) = (parse(prev_version), parse(curr_version))
        && curr < prev
    {
        return None;
    }
    Some(JustUpdated::from_builds(previous, current.to_owned(), commit_subject, commit_date))
}

/// Detect whether Dove was updated since the last launch and stamp
/// `state.last_seen_build` with the current build.
pub fn detect_update(state: &mut AppState) -> Option<JustUpdated> {
    detect_update_for(&mut state.last_seen_build, &current_build_id(), COMMIT_SUBJECT, COMMIT_DATE)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WhatsNewKind {
    Available,
    Installed,
}

/// Fetch lifecycle for the currently installed `VERSION`'s GitHub release notes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum InstalledNotesState {
    #[default]
    NotFetched,
    Loading,
    Loaded {
        notes: Option<String>,
        url: Option<String>,
    },
    Failed,
}

/// The open "What's new" / "Update available" modal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WhatsNew {
    window: AnyWindowHandle,
    kind: WhatsNewKind,
    title: String,
    subtitle: String,
    notes: Option<String>,
    previous: Option<String>,
    loading: bool,
    url: String,
    link_label: &'static str,
}

/// The remembered check, startup update banner, and What's new dialog.
#[derive(Clone, Default)]
pub struct Updates {
    pub state: UpdateState,
    pub just_updated: Option<JustUpdated>,
    pub dialog: Option<WhatsNew>,
    /// Release notes fetch state for the currently installed `VERSION`.
    installed_notes: InstalledNotesState,
    /// Cached install plan for the newest detected release (computed once per
    /// check so `render` never touches the filesystem).
    install_plan: Option<install::InstallPlan>,
    /// Current download / verification / installation state.
    pub install_state: InstallState,
    /// Cancellation token for an active background download.
    cancel: Option<Arc<AtomicBool>>,
    /// Generation counter incremented on every start/cancel so late messages
    /// from a cancelled download can never clobber a newer download.
    download_id: u64,
    /// Preferred window awaiting interactive feedback (modal or toast) from an
    /// in-flight update check triggered via the Help/App menu or Command Palette.
    interactive_check: Option<AnyWindowHandle>,
}

impl Global for Updates {}

/// The last check's result.
pub fn state(cx: &App) -> UpdateState {
    cx.try_global::<Updates>().map(|updates| updates.state.clone()).unwrap_or_default()
}

/// The version of a newer release when one has been found.
pub fn newer_version(cx: &App) -> Option<String> {
    match cx.try_global::<Updates>()?.state {
        UpdateState::Newer { ref version, .. } => Some(version.clone()),
        _ => None,
    }
}

/// Current download / installation progress for an available update.
pub fn install_state(cx: &App) -> InstallState {
    cx.try_global::<Updates>().map(|updates| updates.install_state.clone()).unwrap_or_default()
}

/// Cached install plan for the latest detected release, if any.
pub fn install_plan(cx: &App) -> Option<install::InstallPlan> {
    cx.try_global::<Updates>()?.install_plan.clone()
}

/// Whether the currently detected newer release can be installed directly
/// inside Dove on this machine.
pub fn can_install_in_app(cx: &App) -> bool {
    matches!(install_plan(cx), Some(install::InstallPlan::Ready { .. }))
}

/// The launch update record while its banner is still active.
pub fn just_updated(cx: &App) -> Option<JustUpdated> {
    cx.try_global::<Updates>()?.just_updated.clone()
}

/// Accent tone for update pills and menu rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdatePillTone {
    Accent,
    Ready,
    Warning,
}

/// Live presentation model for the top-bar update pill.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdatePillView {
    pub icon: IconName,
    pub label: String,
    pub a11y: String,
    pub tone: UpdatePillTone,
    /// When true, clicking applies the staged update directly rather than
    /// opening the release-notes dialog.
    pub applies_directly: bool,
}

/// Live presentation model for the update row in the Settings gear popover.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GearUpdateRow {
    pub icon: IconName,
    pub label: String,
    pub detail: String,
    pub tone: Option<UpdatePillTone>,
}

fn download_progress_short(downloaded: u64, total: Option<u64>) -> String {
    match total.filter(|&n| n > 0) {
        Some(total) => format!("{:.0}%", (downloaded as f64 / total as f64).clamp(0.0, 1.0) * 100.0),
        None => install::format_bytes_progress(downloaded, None),
    }
}

fn top_bar_pill_of(state: &UpdateState, install: &InstallState) -> Option<UpdatePillView> {
    match install {
        InstallState::Downloading { version, downloaded, total } => {
            let short = download_progress_short(*downloaded, *total);
            Some(UpdatePillView {
                icon: IconName::RefreshCw,
                label: format!("Updating {short}"),
                a11y: format!("Downloading Dove {version} ({short})"),
                tone: UpdatePillTone::Accent,
                applies_directly: false,
            })
        }
        InstallState::Ready(staged) => Some(UpdatePillView {
            icon: IconName::CircleCheck,
            label: staged.kind.restart_label().to_owned(),
            a11y: format!("Dove {} is ready — {}", staged.version, staged.kind.restart_label()),
            tone: UpdatePillTone::Ready,
            applies_directly: true,
        }),
        InstallState::Applying { version } => Some(UpdatePillView {
            icon: IconName::RefreshCw,
            label: "Installing\u{2026}".to_owned(),
            a11y: format!("Installing Dove {version}"),
            tone: UpdatePillTone::Accent,
            applies_directly: false,
        }),
        InstallState::Failed { version, .. } => Some(UpdatePillView {
            icon: IconName::TriangleAlert,
            label: "Update failed".to_owned(),
            a11y: format!("Updating to Dove {version} failed — click to retry"),
            tone: UpdatePillTone::Warning,
            applies_directly: false,
        }),
        InstallState::Idle => match state {
            UpdateState::Newer { version, .. } => Some(UpdatePillView {
                icon: IconName::CircleArrowUp,
                label: format!("Update {version}"),
                a11y: format!("Dove {version} is available"),
                tone: UpdatePillTone::Accent,
                applies_directly: false,
            }),
            _ => None,
        },
    }
}

/// Compact top-bar pill state, reflecting available, downloading, ready,
/// applying, and failed updates.
pub fn top_bar_pill(cx: &App) -> Option<UpdatePillView> {
    top_bar_pill_of(&state(cx), &install_state(cx))
}

fn gear_row_of(state: &UpdateState, install: &InstallState, can_install: bool) -> GearUpdateRow {
    match install {
        InstallState::Ready(staged) => GearUpdateRow {
            icon: IconName::CircleCheck,
            label: staged.kind.restart_label().to_owned(),
            detail: format!("Dove {}", staged.version),
            tone: Some(UpdatePillTone::Ready),
        },
        InstallState::Downloading { version, downloaded, total } => GearUpdateRow {
            icon: IconName::RefreshCw,
            label: format!("Updating to {version}\u{2026}"),
            detail: download_progress_short(*downloaded, *total),
            tone: Some(UpdatePillTone::Accent),
        },
        InstallState::Applying { version } => GearUpdateRow {
            icon: IconName::RefreshCw,
            label: "Installing update\u{2026}".to_owned(),
            detail: format!("Dove {version}"),
            tone: Some(UpdatePillTone::Accent),
        },
        InstallState::Failed { version, .. } => GearUpdateRow {
            icon: IconName::TriangleAlert,
            label: "Update failed".to_owned(),
            detail: format!("retry Dove {version}"),
            tone: Some(UpdatePillTone::Warning),
        },
        InstallState::Idle => match state {
            UpdateState::Newer { version, .. } => GearUpdateRow {
                icon: IconName::CircleArrowUp,
                label: format!("Update to Dove {version}"),
                detail: if can_install { "ready to install".to_owned() } else { "available".to_owned() },
                tone: Some(UpdatePillTone::Accent),
            },
            _ => GearUpdateRow { icon: IconName::RefreshCw, label: "Check for updates".to_owned(), detail: summary_of(state), tone: None },
        },
    }
}

/// Presentation of the update row inside the Settings gear popover.
pub fn gear_row(cx: &App) -> GearUpdateRow {
    gear_row_of(&state(cx), &install_state(cx), can_install_in_app(cx))
}

/// Whether the top-bar gear should show an update indicator dot.
pub fn has_attention(cx: &App) -> bool {
    !matches!(install_state(cx), InstallState::Idle) || newer_version(cx).is_some() || just_updated(cx).is_some()
}

/// Short tooltip note for the top-bar Settings gear when an update needs attention.
pub fn gear_note(cx: &App) -> Option<String> {
    match install_state(cx) {
        InstallState::Downloading { version, downloaded, total } => {
            return Some(format!("Downloading Dove {version} ({})", download_progress_short(downloaded, total)));
        }
        InstallState::Ready(staged) => {
            return Some(format!("Dove {} is ready — {}", staged.version, staged.kind.restart_label()));
        }
        InstallState::Applying { version } => return Some(format!("Installing Dove {version}\u{2026}")),
        InstallState::Failed { version, .. } => return Some(format!("Update to Dove {version} failed")),
        InstallState::Idle => {}
    }
    if let Some(version) = newer_version(cx) {
        return Some(format!("Dove {version} is out"));
    }
    just_updated(cx).map(|updated| updated.headline())
}

/// Whether the What's new modal is currently open over `window`.
pub fn dialog_open(window: &Window, cx: &App) -> bool {
    cx.try_global::<Updates>().and_then(|updates| updates.dialog.as_ref()).is_some_and(|dialog| dialog.window == window.window_handle())
}

/// Whether the What's new modal is currently open in any window.
#[cfg(automation)]
pub fn any_dialog_open(cx: &App) -> bool {
    cx.try_global::<Updates>().is_some_and(|updates| updates.dialog.is_some())
}

/// What GitHub's latest release says, against this build's `current`.
fn found(current: &str, release: &str, checked: SystemTime) -> UpdateState {
    let info = parse_release(release);
    match (parse(current), info.as_ref().and_then(|info| parse(&info.version))) {
        (Some(current), Some(newest_version)) if newest_version > current => {
            let info = info.unwrap();
            UpdateState::Newer { version: info.version, checked, notes: info.notes, url: info.url, assets: info.assets }
        }
        (Some(_), Some(_)) => UpdateState::UpToDate { checked },
        _ => UpdateState::Failed("Couldn't read dove's releases".to_string()),
    }
}

/// Mutate [`Updates`] and write it back via `set_global` so GPUI pushes
/// `NotifyGlobalObservers` and every `observe_global::<Updates>` subscriber
/// (Workspace, Settings) re-renders immediately.
fn mutate<R>(cx: &mut App, f: impl FnOnce(&mut Updates) -> R) -> R {
    let mut updates = cx.try_global::<Updates>().cloned().unwrap_or_default();
    let out = f(&mut updates);
    cx.set_global(updates);
    cx.refresh_windows();
    out
}

#[cfg(test)]
fn remember_state(state: UpdateState, cx: &mut App) {
    let plan = match &state {
        UpdateState::Newer { version, assets, .. } => Some(install::plan_install(version, assets, &install::InstallEnv::current())),
        _ => None,
    };
    remember_state_with_plan(state, plan, cx);
}

fn remember_state_with_plan(state: UpdateState, plan: Option<install::InstallPlan>, cx: &mut App) {
    mutate(cx, |updates| {
        if matches!(state, UpdateState::Checking) {
            updates.state = state;
            return;
        }
        let target_version = match &state {
            UpdateState::Newer { version, .. } => Some(version.as_str()),
            _ => None,
        };
        let keeps_install = match &updates.install_state {
            InstallState::Downloading { .. } | InstallState::Applying { .. } => true,
            InstallState::Ready(staged) => target_version == Some(staged.version.as_str()),
            InstallState::Failed { version, .. } => target_version == Some(version.as_str()),
            InstallState::Idle => false,
        };
        updates.state = state;
        updates.install_plan = plan;
        if !keeps_install {
            updates.install_state = InstallState::Idle;
        }
    });
}

/// Download, SHA-256 verify, and apply the latest available release.
pub fn start_update(cx: &mut App) {
    match install_state(cx) {
        InstallState::Ready(_) => {
            apply_staged(cx);
            return;
        }
        InstallState::Downloading { .. } | InstallState::Applying { .. } => return,
        InstallState::Idle | InstallState::Failed { .. } => {}
    }
    let Some((version, kind, checksums)) = cx.try_global::<Updates>().and_then(|updates| {
        let UpdateState::Newer { version, .. } = &updates.state else { return None };
        let Some(install::InstallPlan::Ready { kind, checksums }) = &updates.install_plan else { return None };
        Some((version.clone(), kind.clone(), checksums.clone()))
    }) else {
        return;
    };

    let cancel = Arc::new(AtomicBool::new(false));
    let total = (kind.asset().size > 0).then_some(kind.asset().size);
    let download_id = mutate(cx, |updates| {
        updates.download_id = updates.download_id.wrapping_add(1);
        updates.install_state = InstallState::Downloading { version: version.clone(), downloaded: 0, total };
        updates.cancel = Some(Arc::clone(&cancel));
        updates.download_id
    });

    enum DownloadMsg {
        Progress { downloaded: u64, total: Option<u64> },
        Done(Result<install::StagedUpdate, String>),
    }

    let (tx, rx) = smol::channel::unbounded::<DownloadMsg>();
    let bg_version = version.clone();
    let bg_cancel = Arc::clone(&cancel);
    cx.background_executor()
        .spawn(async move {
            let progress_tx = tx.clone();
            let result = install::download_and_stage(&bg_version, &kind, checksums.as_ref(), &bg_cancel, |downloaded, total| {
                let _ = progress_tx.try_send(DownloadMsg::Progress { downloaded, total });
            });
            let _ = tx.try_send(DownloadMsg::Done(result));
        })
        .detach();

    cx.spawn(async move |cx| {
        while let Ok(msg) = rx.recv().await {
            match msg {
                DownloadMsg::Progress { downloaded, total } => {
                    let version = version.clone();
                    cx.update(|cx| {
                        mutate(cx, |updates| {
                            if updates.download_id == download_id && matches!(updates.install_state, InstallState::Downloading { .. }) {
                                updates.install_state = InstallState::Downloading { version, downloaded, total };
                            }
                        });
                    });
                }
                DownloadMsg::Done(result) => {
                    let cancelled = cancel.load(Ordering::Relaxed);
                    let version = version.clone();
                    cx.update(|cx| {
                        let still_current = cx.try_global::<Updates>().is_some_and(|u| u.download_id == download_id);
                        if !still_current {
                            return;
                        }
                        if cancelled {
                            mutate(cx, |updates| {
                                if updates.download_id == download_id {
                                    updates.cancel = None;
                                    if matches!(updates.install_state, InstallState::Downloading { .. }) {
                                        updates.install_state = InstallState::Idle;
                                    }
                                }
                            });
                            return;
                        }
                        match result {
                            Ok(staged) => {
                                mutate(cx, |updates| {
                                    updates.cancel = None;
                                    updates.install_state = InstallState::Ready(staged);
                                });
                                apply_staged(cx);
                            }
                            Err(error) => {
                                mutate(cx, |updates| {
                                    updates.cancel = None;
                                    updates.install_state = InstallState::Failed { version, error };
                                });
                            }
                        }
                    });
                    break;
                }
            }
        }
    })
    .detach();
}

/// Cancel an in-progress update download.
pub fn cancel_update(cx: &mut App) {
    mutate(cx, |updates| {
        updates.download_id = updates.download_id.wrapping_add(1);
        if let Some(cancel) = updates.cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        if matches!(updates.install_state, InstallState::Downloading { .. }) {
            updates.install_state = InstallState::Idle;
        }
    });
}

/// Apply an already-downloaded and verified update after Dove's normal clean
/// quit checks (unsaved files and active agents).
pub fn apply_staged(cx: &mut App) {
    let InstallState::Ready(staged) = install_state(cx) else {
        return;
    };
    crate::projects::quit_then(
        move |cx| {
            let version = staged.version.clone();
            mutate(cx, |updates| {
                updates.install_state = InstallState::Applying { version: version.clone() };
            });
            let work = cx.background_executor().spawn(async move { install::apply_and_relaunch(&staged) });
            cx.spawn(async move |cx| {
                let result = work.await;
                cx.update(|cx| match result {
                    Ok(()) => cx.quit(),
                    Err(error) => {
                        crate::projects::abort_quit(cx);
                        mutate(cx, |updates| {
                            updates.install_state = InstallState::Failed { version, error };
                        });
                    }
                });
            })
            .detach();
        },
        cx,
    );
}

fn should_prefetch_release_notes(updated: Option<&JustUpdated>, check_updates: bool) -> bool {
    check_updates && updated.is_some_and(|updated| updated.version_changed)
}

/// Record on startup that Dove just updated (if `updated` is `Some`), and
/// quietly fetch the matching GitHub release notes when the version changed
/// and automatic update checks are enabled.
pub fn set_just_updated(updated: Option<JustUpdated>, cx: &mut App) {
    let check_updates = crate::settings::store::get::<bool>(crate::pages::settings::general::CHECK_UPDATES, None);
    set_just_updated_with_check(updated, check_updates, cx);
    cx.background_executor()
        .spawn(async {
            if let Ok(exe) = std::env::current_exe() {
                let exe = exe.canonicalize().unwrap_or(exe);
                install::cleanup_old_backups_beside(&exe);
            }
        })
        .detach();
}

fn set_just_updated_with_check(updated: Option<JustUpdated>, check_updates: bool, cx: &mut App) {
    let fetch_tag = should_prefetch_release_notes(updated.as_ref(), check_updates);
    mutate(cx, |updates| updates.just_updated = updated);
    if fetch_tag {
        fetch_installed_release_notes(cx);
    }
}

/// Dismiss the one-time "Updated" corner banner.
pub fn dismiss_just_updated(cx: &mut App) {
    if cx.try_global::<Updates>().is_none_or(|updates| updates.just_updated.is_none()) {
        return;
    }
    mutate(cx, |updates| updates.just_updated = None);
}

/// Close the What's new / Update available modal.
pub fn close_dialog(cx: &mut App) {
    if cx.try_global::<Updates>().is_none_or(|updates| updates.dialog.is_none()) {
        return;
    }
    mutate(cx, |updates| updates.dialog = None);
}

/// Open the in-app modal for a newly available GitHub release in `window`.
pub fn open_available_update(window: &Window, cx: &mut App) {
    let (version, notes, url) = match state(cx) {
        UpdateState::Newer { version, notes, url, .. } => (version, notes, url),
        _ => match install_state(cx) {
            InstallState::Downloading { version, .. } | InstallState::Applying { version } | InstallState::Failed { version, .. } => {
                (version, None, None)
            }
            InstallState::Ready(staged) => (staged.version, None, None),
            InstallState::Idle => {
                open_whats_new(window, cx);
                return;
            }
        },
    };
    let current = match build_meta() {
        Some(meta) => format!("You're running Dove {VERSION} ({meta})"),
        None => format!("You're running Dove {VERSION}"),
    };
    let handle = window.window_handle();
    mutate(cx, |updates| {
        updates.dialog = Some(WhatsNew {
            window: handle,
            kind: WhatsNewKind::Available,
            title: format!("Dove {version} is available"),
            subtitle: current,
            notes,
            previous: None,
            loading: false,
            url: url.unwrap_or_else(|| format!("{RELEASES}/tag/v{version}")),
            link_label: "Open release on GitHub",
        });
    });
}

fn non_empty_local_build_notes(previous: Option<&str>) -> Option<String> {
    let notes = local_build_notes(previous);
    (!notes.is_empty()).then_some(notes)
}

/// Populate `updates.dialog` for the installed build and return whether a fresh
/// GitHub release-notes fetch should be started.
fn prepare_whats_new(updates: &mut Updates, window: AnyWindowHandle) -> bool {
    let updated = updates.just_updated.take();
    let default_url = || format!("{RELEASES}/tag/v{VERSION}");
    let (title, subtitle, notes, previous, loading, should_fetch, url, link_label) = match updated {
        Some(updated) => {
            let headline = updated.headline();
            let subtitle = updated.subtitle();
            let prev = Some(updated.previous.clone());
            if updated.version_changed {
                if let Some(release_notes) = updated.release_notes {
                    let url = updated.release_url.unwrap_or_else(default_url);
                    (headline, subtitle, Some(release_notes), prev, false, false, url, "View release on GitHub")
                } else {
                    match &updates.installed_notes {
                        InstalledNotesState::Loaded { notes, url } => {
                            let notes = notes.clone().or_else(|| non_empty_local_build_notes(prev.as_deref()));
                            let url = updated.release_url.or_else(|| url.clone()).unwrap_or_else(default_url);
                            (headline, subtitle, notes, prev, false, false, url, "View release on GitHub")
                        }
                        InstalledNotesState::Loading => {
                            let url = updated.release_url.unwrap_or_else(default_url);
                            (headline, subtitle, None, prev, true, false, url, "View release on GitHub")
                        }
                        InstalledNotesState::NotFetched | InstalledNotesState::Failed => {
                            let url = updated.release_url.unwrap_or_else(default_url);
                            (headline, subtitle, None, prev, true, true, url, "View release on GitHub")
                        }
                    }
                }
            } else {
                let (url, link_label) = if let Some(commit) = valid_commit(COMMIT) {
                    (format!("{COMMIT_BASE}/{commit}"), "View commit on GitHub")
                } else {
                    (RELEASES.to_owned(), "View releases on GitHub")
                };
                let notes = updated.release_notes.or_else(|| non_empty_local_build_notes(prev.as_deref()));
                (headline, subtitle, notes, prev, false, false, url, link_label)
            }
        }
        None => {
            let subtitle = build_meta().unwrap_or_else(|| "Current build".to_owned());
            match &updates.installed_notes {
                InstalledNotesState::Loaded { notes, url } => {
                    let notes = notes.clone().or_else(|| non_empty_local_build_notes(None));
                    let url = url.clone().unwrap_or_else(default_url);
                    (format!("What's new in Dove {VERSION}"), subtitle, notes, None, false, false, url, "View release on GitHub")
                }
                InstalledNotesState::Loading => {
                    (format!("What's new in Dove {VERSION}"), subtitle, None, None, true, false, default_url(), "View release on GitHub")
                }
                InstalledNotesState::NotFetched | InstalledNotesState::Failed => {
                    (format!("What's new in Dove {VERSION}"), subtitle, None, None, true, true, default_url(), "View release on GitHub")
                }
            }
        }
    };
    updates.dialog = Some(WhatsNew { window, kind: WhatsNewKind::Installed, title, subtitle, notes, previous, loading, url, link_label });
    should_fetch
}

/// Open the in-app "What's new" modal for the currently running build in
/// `window`, dismissing the corner banner if it was shown.
pub fn open_whats_new(window: &Window, cx: &mut App) {
    let handle = window.window_handle();
    let should_fetch = mutate(cx, |updates| prepare_whats_new(updates, handle));
    if should_fetch {
        fetch_installed_release_notes(cx);
    }
}

fn local_build_notes(previous: Option<&str>) -> String {
    let mut lines = Vec::new();
    if !COMMIT_SUBJECT.trim().is_empty() {
        lines.push(format!("- {}", COMMIT_SUBJECT.trim()));
    }
    if let Some(meta) = build_meta() {
        lines.push(format!("- Build: {VERSION} ({meta})"));
    }
    if let Some(prev) = previous {
        let (version, commit) = split_build(prev);
        lines.push(match commit {
            Some(commit) => format!("- Previous build: {version}+{}", display_commit(commit)),
            None => format!("- Previous build: {version}"),
        });
    }
    lines.join("\n")
}

/// Transition `installed_notes` to `Loading` when no fetch is already in flight
/// or loaded, preventing duplicate concurrent requests.
fn begin_installed_notes_fetch(updates: &mut Updates) -> bool {
    match updates.installed_notes {
        InstalledNotesState::Loading | InstalledNotesState::Loaded { .. } => false,
        InstalledNotesState::NotFetched | InstalledNotesState::Failed => {
            updates.installed_notes = InstalledNotesState::Loading;
            true
        }
    }
}

/// Apply the result of fetching the installed `VERSION` release from GitHub.
fn apply_installed_release_notes(updates: &mut Updates, result: Option<ReleaseInfo>) {
    match result {
        Some(info) => {
            let notes = info.notes;
            let html_url = info.url;
            updates.installed_notes = InstalledNotesState::Loaded { notes: notes.clone(), url: html_url.clone() };
            if let Some(updated) = &mut updates.just_updated {
                if notes.is_some() {
                    updated.release_notes = notes.clone();
                }
                if html_url.is_some() {
                    updated.release_url = html_url.clone();
                }
            }
            if let Some(dialog) = &mut updates.dialog
                && dialog.kind == WhatsNewKind::Installed
            {
                dialog.loading = false;
                if let Some(notes) = notes {
                    dialog.notes = Some(notes);
                } else if dialog.notes.is_none() {
                    dialog.notes = non_empty_local_build_notes(dialog.previous.as_deref());
                }
                if let Some(html_url) = html_url {
                    dialog.url = html_url;
                }
            }
        }
        None => {
            updates.installed_notes = InstalledNotesState::Failed;
            if let Some(dialog) = &mut updates.dialog
                && dialog.kind == WhatsNewKind::Installed
            {
                dialog.loading = false;
                if dialog.notes.is_none() {
                    dialog.notes = non_empty_local_build_notes(dialog.previous.as_deref());
                }
            }
        }
    }
}

/// Fetch release notes for the installed `VERSION` tag from GitHub.
fn fetch_installed_release_notes(cx: &mut App) {
    if !mutate(cx, begin_installed_notes_fetch) {
        return;
    }
    let url = format!("{}/repos/{REPOSITORY}/releases/tags/v{VERSION}", github_api());
    let work = cx.background_executor().spawn(async move { fetch_text(&url).ok().and_then(|body| parse_release(&body)) });
    cx.spawn(async move |cx| {
        let info = work.await;
        cx.update(|cx| {
            mutate(cx, |updates| apply_installed_release_notes(updates, info));
        });
    })
    .detach();
}

/// Check quietly, off the UI thread: the state says "checking…", then what
/// was found.
pub fn check_now(cx: &mut App) {
    start_check(None, cx);
}

/// Interactive check invoked from the Help/App menu or Command Palette:
/// opens the update dialog immediately when an update is already available or
/// in progress; otherwise checks GitHub and either opens the update dialog or
/// shows a confirmation toast.
pub fn check_now_interactive(window: &Window, cx: &mut App) {
    if !matches!(install_state(cx), InstallState::Idle) || matches!(state(cx), UpdateState::Newer { .. }) {
        open_available_update(window, cx);
        return;
    }
    start_check(Some(window.window_handle()), cx);
}

fn start_check(interactive: Option<AnyWindowHandle>, cx: &mut App) {
    if state(cx) == UpdateState::Checking {
        if let Some(handle) = interactive {
            mutate(cx, |updates| updates.interactive_check = Some(handle));
        }
        return;
    }
    mutate(cx, |updates| {
        updates.state = UpdateState::Checking;
        if let Some(handle) = interactive {
            updates.interactive_check = Some(handle);
        }
    });
    let url = format!("{}/repos/{REPOSITORY}/releases/latest", github_api());
    // Gives up after `fetch_text`'s timeout, so "checking…" always ends.
    // Compute `InstallEnv` off the UI thread so `dir_is_writable` / `canonicalize`
    // never block the GPUI main thread.
    let work = cx.background_executor().spawn(async move {
        let next = match fetch_text(&url) {
            Ok(out) => found(VERSION, &out, SystemTime::now()),
            Err(err) => UpdateState::Failed(format!("Couldn't check for updates: {err}")),
        };
        let plan = match &next {
            UpdateState::Newer { version, assets, .. } => Some(install::plan_install(version, assets, &install::InstallEnv::current())),
            _ => None,
        };
        (next, plan)
    });
    cx.spawn(async move |cx| {
        let (next, plan) = work.await;
        cx.update(|cx| {
            remember_state_with_plan(next.clone(), plan, cx);
            let Some(handle) = mutate(cx, |updates| updates.interactive_check.take()) else {
                return;
            };
            match next {
                UpdateState::Newer { .. } => {
                    if handle.update(cx, |_, window, cx| open_available_update(window, cx)).is_err()
                        && let Some(fallback) = cx.active_window().or_else(|| crate::projects::project_windows(cx).into_iter().next())
                    {
                        let _ = fallback.update(cx, |_, window, cx| open_available_update(window, cx));
                    }
                }
                UpdateState::UpToDate { .. } => {
                    notify_update_toast(handle, crate::project::NoticeLevel::Info, format!("Dove {VERSION} is up to date"), cx);
                }
                UpdateState::Failed(err) => {
                    notify_update_toast(handle, crate::project::NoticeLevel::Error, err, cx);
                }
                UpdateState::Unknown | UpdateState::Checking => {}
            }
        });
    })
    .detach();
}

fn notify_update_toast(preferred: AnyWindowHandle, level: crate::project::NoticeLevel, text: String, cx: &mut App) {
    let projects = crate::projects::project_windows(cx);
    let target = if projects.contains(&preferred) {
        Some(preferred)
    } else {
        cx.active_window().filter(|w| projects.contains(w)).or_else(|| projects.first().copied())
    };
    if let Some(window) = target {
        let _ = window.update(cx, |_, window, cx| crate::workspace::notify(window, cx, level, text));
    }
}

/// The state in a few words, after this build's version: "0.1.4 · up to
/// date", "Dove 0.1.6 is out".
pub fn summary(cx: &App) -> String {
    summary_of(&state(cx))
}

fn summary_of(state: &UpdateState) -> String {
    match state {
        UpdateState::Unknown => VERSION.to_string(),
        UpdateState::Checking => format!("{VERSION} · checking…"),
        UpdateState::UpToDate { .. } => format!("{VERSION} · up to date"),
        UpdateState::Newer { version, .. } => format!("Dove {version} is out"),
        UpdateState::Failed(_) => format!("{VERSION} · couldn't check"),
    }
}

/// Render the one-time "Updated" corner banner right after an upgrade/rebuild.
/// Rendered below shell popups and hidden while the modal or a notification
/// banner is visible in `window`.
pub fn banner_overlay(window: &Window, cx: &App) -> Option<AnyElement> {
    let updates = cx.try_global::<Updates>()?;
    if updates.dialog.as_ref().is_some_and(|dialog| dialog.window == window.window_handle()) {
        return None;
    }
    if cx.windows().len() > 1 && !window.is_window_active() {
        return None;
    }
    if crate::notify::banner::is_open(window, cx) {
        return None;
    }
    let updated = updates.just_updated.as_ref()?;
    Some(render_updated_banner(updated, cx))
}

/// Render the What's new / Update available modal when open in `window`.
pub fn dialog_overlay(window: &Window, cx: &App) -> Option<AnyElement> {
    let dialog = cx.try_global::<Updates>()?.dialog.as_ref().filter(|dialog| dialog.window == window.window_handle())?;
    Some(render_dialog(dialog, cx))
}

fn render_updated_banner(updated: &JustUpdated, cx: &App) -> AnyElement {
    let t = tokens(cx);
    let headline = updated.headline();
    let subtitle = updated.subtitle();
    let card = div()
        .id("update-landed-banner")
        .control(accesskit::Role::Button, format!("{headline}, {subtitle}"), &t)
        .aria_live(accesskit::Live::Polite)
        .occlude()
        .flex()
        .items_center()
        .gap(px(10.))
        .py(px(10.))
        .pl(px(12.))
        .pr(px(10.))
        .max_w(px(520.))
        .bg(t.raised_bg)
        .border_1()
        .border_color(with_alpha(t.blue, 0x66))
        .rounded(px(10.))
        .shadow(vec![t.drop_shadow(10., 28., 0x90)])
        .cursor_pointer()
        .on_click(|_, window, cx| open_whats_new(window, cx))
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(28.))
                .rounded(px(7.))
                .bg(with_alpha(t.blue, 0x1f))
                .child(Icon::new(IconName::Sparkles).size(px(14.)).text_color(t.blue)),
        )
        .child(
            div()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .truncate()
                        .text_size(px(12.5))
                        .line_height(px(16.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text)
                        .child(headline),
                )
                .child(div().truncate().text_size(px(12.)).line_height(px(15.)).text_color(t.text_secondary).child(subtitle)),
        )
        .child(Btn::new("update-banner-whats-new", "What's new").primary().on_click(|_, window, cx| open_whats_new(window, cx)))
        .child(
            div()
                .id("update-banner-dismiss")
                .control(accesskit::Role::Button, "Dismiss update notice", &t)
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(24.))
                .rounded(px(5.))
                .cursor_pointer()
                .hover(|this| this.bg(t.surface_hover))
                .on_click(|_, _, cx| {
                    cx.stop_propagation();
                    dismiss_just_updated(cx);
                })
                .child(Icon::new(IconName::X).size(px(14.)).text_color(t.text_muted)),
        );
    div().absolute().top(super::top_bar::HEIGHT + px(12.)).right(px(16.)).child(card).into_any_element()
}

fn render_install_status(dialog: &WhatsNew, cx: &App, t: &Tokens) -> Option<AnyElement> {
    if dialog.kind != WhatsNewKind::Available {
        return None;
    }
    let state = install_state(cx);
    let plan = install_plan(cx);
    match state {
        InstallState::Downloading { version, downloaded, total } => {
            let pct = total.filter(|&n| n > 0).map(|n| ((downloaded as f64 / n as f64).clamp(0.0, 1.0) * 100.0) as f32);
            let progress = install::format_bytes_progress(downloaded, total);
            let label = match pct {
                Some(pct) => format!("Downloading Dove {version}\u{2026} {progress} ({:.0}%)", pct),
                None => format!("Downloading Dove {version}\u{2026} {progress}"),
            };
            Some(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .px(px(20.))
                    .py(px(10.))
                    .border_t_1()
                    .border_color(t.border_subtle)
                    .bg(t.surface_subtle)
                    .child(div().text_size(px(12.)).text_color(t.text_secondary).child(label))
                    .child(
                        div()
                            .w_full()
                            .h(px(4.))
                            .rounded(px(2.))
                            .bg(t.surface_active)
                            .overflow_hidden()
                            .child(div().h_full().w(relative(pct.unwrap_or(15.0) / 100.0)).rounded(px(2.)).bg(t.blue)),
                    )
                    .into_any_element(),
            )
        }
        InstallState::Ready(staged) => Some(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(20.))
                .py(px(10.))
                .border_t_1()
                .border_color(t.border_subtle)
                .bg(with_alpha(t.green, 0x10))
                .child(Icon::new(IconName::CircleCheck).size(px(14.)).text_color(t.green))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(t.text)
                        .child(format!("Dove {} is downloaded and SHA-256 verified.", staged.version)),
                )
                .into_any_element(),
        ),
        InstallState::Applying { version } => Some(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(20.))
                .py(px(10.))
                .border_t_1()
                .border_color(t.border_subtle)
                .bg(t.surface_subtle)
                .child(Icon::new(IconName::RefreshCw).size(px(13.)).text_color(t.blue))
                .child(div().text_size(px(12.)).text_color(t.text_secondary).child(format!("Applying Dove {version}\u{2026}")))
                .into_any_element(),
        ),
        InstallState::Failed { error, .. } => Some(
            div()
                .flex()
                .items_start()
                .gap(px(8.))
                .px(px(20.))
                .py(px(10.))
                .border_t_1()
                .border_color(t.border_subtle)
                .bg(with_alpha(t.yellow, 0x12))
                .child(Icon::new(IconName::TriangleAlert).size(px(14.)).text_color(t.yellow))
                .child(div().flex_1().min_w_0().text_size(px(12.)).line_height(px(16.)).text_color(t.text_secondary).child(error))
                .into_any_element(),
        ),
        InstallState::Idle => match plan {
            Some(install::InstallPlan::Manual { reason }) => Some(
                div()
                    .px(px(20.))
                    .py(px(10.))
                    .border_t_1()
                    .border_color(t.border_subtle)
                    .bg(t.surface_subtle)
                    .child(div().text_size(px(12.)).line_height(px(16.)).text_color(t.text_muted).child(reason))
                    .into_any_element(),
            ),
            _ => None,
        },
    }
}

fn render_dialog_footer(dialog: &WhatsNew, url: String, cx: &App, t: &Tokens) -> AnyElement {
    let mut actions: Vec<AnyElement> = Vec::new();
    if dialog.kind == WhatsNewKind::Available {
        let state = install_state(cx);
        let plan = install_plan(cx);
        match state {
            InstallState::Downloading { .. } => {
                actions.push(
                    kit::outline_button("whats-new-cancel-download", "Cancel download", t, |_, cx| cancel_update(cx)).into_any_element(),
                );
                actions.push(
                    kit::outline_button("whats-new-github", "Open on GitHub", t, move |_, cx| {
                        cx.open_url(&url);
                    })
                    .into_any_element(),
                );
            }
            InstallState::Ready(staged) => {
                actions.push(kit::outline_button("whats-new-done", "Later", t, |_, cx| close_dialog(cx)).into_any_element());
                actions.push(
                    kit::outline_button("whats-new-github", "Open on GitHub", t, move |_, cx| {
                        cx.open_url(&url);
                    })
                    .into_any_element(),
                );
                actions.push(
                    kit::primary_button("whats-new-restart", staged.kind.restart_label(), t, |_, cx| {
                        apply_staged(cx);
                    })
                    .into_any_element(),
                );
            }
            InstallState::Applying { .. } => {
                actions.push(kit::outline_button("whats-new-done", "Close", t, |_, cx| close_dialog(cx)).into_any_element());
            }
            InstallState::Idle | InstallState::Failed { .. } => {
                actions.push(kit::outline_button("whats-new-done", "Close", t, |_, cx| close_dialog(cx)).into_any_element());
                if matches!(plan, Some(install::InstallPlan::Ready { .. })) {
                    let is_retry = matches!(state, InstallState::Failed { .. });
                    let primary_label = if is_retry { "Retry update" } else { "Update now" };
                    actions.push(
                        kit::outline_button("whats-new-github", "Open on GitHub", t, move |_, cx| {
                            cx.open_url(&url);
                        })
                        .into_any_element(),
                    );
                    actions.push(
                        kit::primary_button("whats-new-install", primary_label, t, |_, cx| {
                            start_update(cx);
                        })
                        .into_any_element(),
                    );
                } else {
                    actions.push(
                        kit::primary_button("whats-new-github", dialog.link_label, t, move |_, cx| {
                            cx.open_url(&url);
                            close_dialog(cx);
                        })
                        .into_any_element(),
                    );
                }
            }
        }
    } else {
        actions.push(kit::outline_button("whats-new-done", "Close", t, |_, cx| close_dialog(cx)).into_any_element());
        actions.push(
            kit::primary_button("whats-new-github", dialog.link_label, t, move |_, cx| {
                cx.open_url(&url);
                close_dialog(cx);
            })
            .into_any_element(),
        );
    }

    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_end()
        .gap(px(8.))
        .w_full()
        .px(px(20.))
        .py(px(12.))
        .border_t_1()
        .border_color(t.border_subtle)
        .children(actions)
        .into_any_element()
}

fn render_dialog(dialog: &WhatsNew, cx: &App) -> AnyElement {
    let t = tokens(cx);
    let url = dialog.url.clone();
    let body_content: AnyElement = if dialog.loading {
        div().py(px(16.)).text_size(px(12.5)).text_color(t.text_muted).child("Loading release notes\u{2026}").into_any_element()
    } else if let Some(notes) = &dialog.notes {
        render_notes(notes, &t)
    } else {
        div()
            .py(px(8.))
            .text_size(px(12.5))
            .line_height(px(18.))
            .text_color(t.text_secondary)
            .child("No release notes were included for this build. Open GitHub to inspect the full changelog.")
            .into_any_element()
    };

    let card = div()
        .id("whats-new-dialog")
        .w_full()
        .max_w(px(540.))
        .max_h_full()
        .rounded(px(14.))
        .bg(t.raised_bg)
        .border_1()
        .border_color(t.border_default)
        .shadow(vec![t.drop_shadow(20., 50., 0xc0)])
        .overflow_hidden()
        .occlude()
        .flex()
        .flex_col()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_key_down(|event: &KeyDownEvent, _, cx| {
            if event.keystroke.key == "escape" && !event.keystroke.modifiers.modified() {
                cx.stop_propagation();
                close_dialog(cx);
            }
        })
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(12.))
                .w_full()
                .px(px(20.))
                .py(px(16.))
                .border_b_1()
                .border_color(t.border_subtle)
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .size(px(36.))
                        .rounded(px(9.))
                        .bg(with_alpha(t.blue, 0x1f))
                        .child(
                            Icon::new(if dialog.kind == WhatsNewKind::Available { IconName::CircleArrowUp } else { IconName::Sparkles })
                                .size(px(18.))
                                .text_color(t.blue),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(px(15.))
                                .line_height(px(19.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.text)
                                .child(dialog.title.clone()),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_size(px(12.))
                                .line_height(px(15.))
                                .text_color(t.text_muted)
                                .child(dialog.subtitle.clone()),
                        ),
                )
                .child(
                    div()
                        .id("whats-new-close")
                        .control(accesskit::Role::Button, "Close", &t)
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .size(px(26.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .hover(|this| this.bg(t.surface_hover))
                        .on_click(|_, _, cx| close_dialog(cx))
                        .child(Icon::new(IconName::X).size(px(15.)).text_color(t.text_secondary)),
                ),
        )
        .child(div().id("whats-new-body").flex_1().min_h_0().overflow_y_scroll().px(px(20.)).py(px(16.)).child(body_content))
        .children(render_install_status(dialog, cx, &t))
        .child(render_dialog_footer(dialog, url, cx, &t));

    div()
        .id("whats-new-backdrop")
        .absolute()
        .top(super::top_bar::HEIGHT)
        .left_0()
        .right_0()
        .bottom_0()
        .px(px(16.))
        .pt(px(56.))
        .pb(px(16.))
        .bg(t.scrim)
        .flex()
        .justify_center()
        .items_start()
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| close_dialog(cx))
        .child(card)
        .into_any_element()
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum InlineSpanKind {
    Bold,
    Code,
    Link(Option<String>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ParsedInline {
    text: String,
    spans: Vec<(std::ops::Range<usize>, InlineSpanKind)>,
}

/// Strip a `#`..`######` ATX markdown heading prefix and return `(level, title)`.
fn strip_heading(line: &str) -> Option<(usize, &str)> {
    let level = line.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&level) {
        return None;
    }
    let title = line[level..].strip_prefix(' ')?.trim();
    (!title.is_empty()).then_some((level, title))
}

/// Find the byte offset of the `)` closing a markdown link URL, allowing
/// balanced parentheses inside the URL (e.g. `https://.../Rust_(lang)`).
fn find_link_end(rest: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (ix, ch) in rest.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' if depth == 0 => return Some(ix),
            ')' => depth -= 1,
            '\n' => return None,
            _ => {}
        }
    }
    None
}

/// Parse inline `**bold**`, `` `code` ``, and `[label](url)` spans out of a
/// markdown line, returning plain display text and byte-range highlight spans.
fn parse_inline_markdown(input: &str) -> ParsedInline {
    let mut text = String::with_capacity(input.len());
    let mut spans = Vec::new();
    let mut rest = input;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix("**")
            && let Some(end) = after.find("**")
            && end > 0
        {
            let start = text.len();
            text.push_str(&after[..end]);
            spans.push((start..text.len(), InlineSpanKind::Bold));
            rest = &after[end + 2..];
            continue;
        }
        if let Some(after) = rest.strip_prefix('`')
            && let Some(end) = after.find('`')
            && end > 0
        {
            let start = text.len();
            text.push_str(&after[..end]);
            spans.push((start..text.len(), InlineSpanKind::Code));
            rest = &after[end + 1..];
            continue;
        }
        if let Some(after) = rest.strip_prefix('[')
            && let Some(split) = after.find("](")
            && split > 0
            && !after[..split].contains(['[', '\n'])
            && let Some(url_end) = find_link_end(&after[split + 2..])
            && url_end > 0
        {
            let label = &after[..split];
            let url = after[split + 2..split + 2 + url_end].trim();
            if !url.contains(char::is_whitespace) {
                let start = text.len();
                text.push_str(label);
                let safe_url = url.starts_with("https://").then(|| url.to_owned());
                spans.push((start..text.len(), InlineSpanKind::Link(safe_url)));
                rest = &after[split + 2 + url_end + 1..];
                continue;
            }
        }
        let ch = rest.chars().next().unwrap();
        text.push(ch);
        rest = &rest[ch.len_utf8()..];
    }
    ParsedInline { text, spans }
}

fn render_inline(row_ix: usize, input: &str, t: &Tokens) -> AnyElement {
    let parsed = parse_inline_markdown(input);
    if parsed.spans.is_empty() {
        return parsed.text.into_any_element();
    }
    let mut highlights = Vec::with_capacity(parsed.spans.len());
    let mut link_ranges = Vec::new();
    let mut link_urls = Vec::new();
    for (range, kind) in parsed.spans {
        let style = match kind {
            InlineSpanKind::Bold => HighlightStyle { font_weight: Some(FontWeight::SEMIBOLD), color: Some(t.text), ..Default::default() },
            InlineSpanKind::Code => HighlightStyle { background_color: Some(t.border_subtle), color: Some(t.text), ..Default::default() },
            InlineSpanKind::Link(url) => {
                if let Some(url) = url {
                    link_ranges.push(range.clone());
                    link_urls.push(url);
                }
                HighlightStyle {
                    color: Some(t.blue),
                    underline: Some(UnderlineStyle { thickness: px(1.), color: Some(with_alpha(t.blue, 0x80)), wavy: false }),
                    ..Default::default()
                }
            }
        };
        highlights.push((range, style));
    }
    let styled = StyledText::new(parsed.text).with_highlights(highlights);
    if link_ranges.is_empty() {
        styled.into_any_element()
    } else {
        InteractiveText::new(("whats-new-note", row_ix), styled)
            .on_click(link_ranges, move |ix, _, cx| {
                if let Some(url) = link_urls.get(ix) {
                    cx.open_url(url);
                }
            })
            .into_any_element()
    }
}

/// Format plain markdown release notes into headings, bullet rows, and paragraphs.
fn render_notes(notes: &str, t: &Tokens) -> AnyElement {
    let mut rows: Vec<AnyElement> = Vec::new();
    for (row_ix, raw) in notes.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() {
            rows.push(div().h(px(6.)).into_any_element());
            continue;
        }
        if let Some((level, heading)) = strip_heading(line) {
            let size = if level <= 3 { px(13.) } else { px(12.5) };
            let pad_top = if level <= 3 { px(4.) } else { px(2.) };
            rows.push(
                div()
                    .pt(pad_top)
                    .text_size(size)
                    .line_height(px(18.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text)
                    .child(render_inline(row_ix, heading, t))
                    .into_any_element(),
            );
        } else if let Some(bullet) = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) {
            rows.push(
                div()
                    .flex()
                    .items_start()
                    .gap(px(8.))
                    .pl(px(4.))
                    .child(div().text_size(px(12.5)).line_height(px(18.)).text_color(t.text_muted).child("\u{2022}"))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(12.5))
                            .line_height(px(18.))
                            .text_color(t.text_secondary)
                            .child(render_inline(row_ix, bullet.trim(), t)),
                    )
                    .into_any_element(),
            );
        } else {
            rows.push(
                div()
                    .text_size(px(12.5))
                    .line_height(px(18.))
                    .text_color(t.text_secondary)
                    .child(render_inline(row_ix, line, t))
                    .into_any_element(),
            );
        }
    }
    div().flex().flex_col().gap(px(4.)).children(rows).into_any_element()
}

/// Live update state for `dove-ctl state` under `DOVE_AUTOMATION=1`.
#[cfg(automation)]
pub fn automation_state(cx: &App) -> serde_json::Value {
    let updates = cx.try_global::<Updates>();
    let install_status = match install_state(cx) {
        InstallState::Idle => serde_json::json!({ "status": "idle" }),
        InstallState::Downloading { version, downloaded, total } => {
            serde_json::json!({ "status": "downloading", "version": version, "downloaded": downloaded, "total": total })
        }
        InstallState::Ready(staged) => serde_json::json!({ "status": "ready", "version": staged.version }),
        InstallState::Applying { version } => serde_json::json!({ "status": "applying", "version": version }),
        InstallState::Failed { version, error } => serde_json::json!({ "status": "failed", "version": version, "error": error }),
    };
    serde_json::json!({
        "version": VERSION,
        "commit": COMMIT,
        "has_attention": has_attention(cx),
        "newer_version": newer_version(cx),
        "summary": summary(cx),
        "can_install_in_app": can_install_in_app(cx),
        "install": install_status,
        "just_updated": updates.and_then(|u| u.just_updated.as_ref()).map(|j| serde_json::json!({
            "headline": j.headline(),
            "subtitle": j.subtitle(),
            "previous": j.previous,
            "current": j.current,
            "version_changed": j.version_changed,
            "has_notes": j.release_notes.is_some(),
        })),
        "dialog": updates.and_then(|u| u.dialog.as_ref()).map(|d| serde_json::json!({
            "title": d.title,
            "subtitle": d.subtitle,
            "loading": d.loading,
            "has_notes": d.notes.is_some(),
            "url": d.url,
        })),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    // Not gpui's `test` (the glob brings it): the standard one.
    use std::prelude::rust_2024::test;

    const RELEASE: &str = r###"{"tag_name":"v0.1.10","name":"dove 0.1.10","body":"## Highlights\n- Faster startup\n- Better updates","html_url":"https://github.com/doveide/dove/releases/tag/v0.1.10","draft":false,"prerelease":false}"###;

    #[test]
    fn the_newest_release_is_compared_by_number_not_text() {
        let info = parse_release(RELEASE).unwrap();
        assert_eq!(info.version, "0.1.10");
        assert_eq!(info.notes.as_deref(), Some("## Highlights\n- Faster startup\n- Better updates"));
        assert_eq!(info.url.as_deref(), Some("https://github.com/doveide/dove/releases/tag/v0.1.10"));
        assert_eq!(parse_release(""), None);
        assert!(parse("0.1.10") > parse("0.1.4"));
    }

    #[test]
    fn the_remembered_check_says_what_it_found() {
        let now = SystemTime::now();
        assert_eq!(
            found("0.1.4", RELEASE, now),
            UpdateState::Newer {
                version: "0.1.10".to_string(),
                checked: now,
                notes: Some("## Highlights\n- Faster startup\n- Better updates".to_string()),
                url: Some("https://github.com/doveide/dove/releases/tag/v0.1.10".to_string()),
                assets: Vec::new(),
            }
        );
        assert_eq!(found("0.1.10", RELEASE, now), UpdateState::UpToDate { checked: now });
        assert!(matches!(found("0.1.4", "", now), UpdateState::Failed(_)));
        assert_eq!(summary_of(&UpdateState::UpToDate { checked: now }), format!("{VERSION} · up to date"));
        assert_eq!(
            summary_of(&UpdateState::Newer { version: "0.1.10".into(), checked: now, notes: None, url: None, assets: Vec::new() }),
            "Dove 0.1.10 is out"
        );
    }

    #[test]
    fn a_pre_release_build_learns_of_its_release() {
        let now = SystemTime::now();
        let release = |tag: &str| format!(r#"{{"tag_name":"{tag}"}}"#);
        assert_eq!(
            found("0.2.0-beta.1", &release("v0.2.0"), now),
            UpdateState::Newer { version: "0.2.0".to_string(), checked: now, notes: None, url: None, assets: Vec::new() }
        );
        assert_eq!(found("0.2.0-beta.1", &release("v0.1.9"), now), UpdateState::UpToDate { checked: now });
        assert_eq!(found("0.2.0", &release("v0.2.0"), now), UpdateState::UpToDate { checked: now });
        assert_eq!(parse("0.2.0+abc"), Some(((0, 2, 0), true)));
    }

    #[test]
    fn parse_release_restricts_html_url_to_dove_repo() {
        let foreign = r#"{"tag_name":"v0.1.10","body":"Notes","html_url":"https://evil.example/doveide/dove/releases/tag/v0.1.10"}"#;
        let info = parse_release(foreign).unwrap();
        assert_eq!(info.url, None);

        let insecure = r#"{"tag_name":"v0.1.10","body":"Notes","html_url":"http://github.com/doveide/dove/releases/tag/v0.1.10"}"#;
        let info = parse_release(insecure).unwrap();
        assert_eq!(info.url, None);

        let other_repo = r#"{"tag_name":"v0.1.10","body":"Notes","html_url":"https://github.com/other/repo/releases/tag/v0.1.10"}"#;
        let info = parse_release(other_repo).unwrap();
        assert_eq!(info.url, None);

        let valid = parse_release(RELEASE).unwrap();
        assert_eq!(valid.url.as_deref(), Some("https://github.com/doveide/dove/releases/tag/v0.1.10"));
    }

    #[test]
    fn parse_release_filters_assets_to_dove_release_downloads() {
        let json = r#"{
            "tag_name": "v0.2.0",
            "assets": [
                {"name": "dove-0.2.0-x64-setup.exe", "size": 40000000, "digest": "sha256:8b747875b66c4ee72f541b601c338478fec59d30b9e85c338e2a7d68f7c1db8c", "browser_download_url": "https://github.com/doveide/dove/releases/download/v0.2.0/dove-0.2.0-x64-setup.exe"},
                {"name": "evil.exe", "size": 100, "browser_download_url": "https://evil.example/evil.exe"},
                {"name": "../escape.zip", "size": 100, "browser_download_url": "https://github.com/doveide/dove/releases/download/v0.2.0/escape.zip"},
                {"name": "traverse.zip", "size": 100, "browser_download_url": "https://github.com/doveide/dove/releases/download/../../other/repo/traverse.zip"},
                {"name": "SHA256SUMS", "size": 900, "browser_download_url": "https://github.com/doveide/dove/releases/download/v0.2.0/SHA256SUMS"}
            ]
        }"#;
        let info = parse_release(json).unwrap();
        assert_eq!(info.assets.len(), 2);
        assert_eq!(info.assets[0].name, "dove-0.2.0-x64-setup.exe");
        assert_eq!(info.assets[0].size, 40_000_000);
        assert_eq!(info.assets[0].digest.as_deref(), Some("sha256:8b747875b66c4ee72f541b601c338478fec59d30b9e85c338e2a7d68f7c1db8c"));
        assert_eq!(info.assets[1].name, "SHA256SUMS");
    }

    #[test]
    fn top_bar_pill_and_gear_row_reflect_full_update_lifecycle() {
        let now = SystemTime::now();
        let asset = install::ReleaseAsset {
            name: "dove-0.2.0-x64.zip".into(),
            url: "https://github.com/doveide/dove/releases/download/v0.2.0/dove-0.2.0-x64.zip".into(),
            size: 10_000_000,
            digest: None,
        };
        let newer = UpdateState::Newer { version: "0.2.0".into(), checked: now, notes: None, url: None, assets: vec![asset.clone()] };
        let up_to_date = UpdateState::UpToDate { checked: now };

        // Up to date -> no pill, gear shows standard check row.
        assert_eq!(top_bar_pill_of(&up_to_date, &InstallState::Idle), None);
        let row = gear_row_of(&up_to_date, &InstallState::Idle, false);
        assert_eq!(row.label, "Check for updates");
        assert_eq!(row.tone, None);

        // Newer release available -> blue pill and highlighted gear CTA.
        let pill = top_bar_pill_of(&newer, &InstallState::Idle).unwrap();
        assert_eq!(pill.label, "Update 0.2.0");
        assert_eq!(pill.tone, UpdatePillTone::Accent);
        assert!(!pill.applies_directly);
        let row = gear_row_of(&newer, &InstallState::Idle, true);
        assert_eq!(row.label, "Update to Dove 0.2.0");
        assert_eq!(row.detail, "ready to install");
        assert_eq!(row.tone, Some(UpdatePillTone::Accent));

        // Downloading -> percentage progress in pill and gear.
        let dl = InstallState::Downloading { version: "0.2.0".into(), downloaded: 4_200_000, total: Some(10_000_000) };
        let pill = top_bar_pill_of(&newer, &dl).unwrap();
        assert_eq!(pill.label, "Updating 42%");
        assert!(!pill.applies_directly);
        let row = gear_row_of(&newer, &dl, true);
        assert_eq!(row.detail, "42%");
        assert_eq!(row.tone, Some(UpdatePillTone::Accent));

        // Staged & ready -> green pill applying directly on click.
        let staged = install::StagedUpdate {
            version: "0.2.0".into(),
            kind: install::InstallKind::WindowsZip { asset, target_exe: std::path::PathBuf::from("dove.exe") },
            staged_file: std::path::PathBuf::from("staged.zip"),
        };
        let ready = InstallState::Ready(staged);
        let pill = top_bar_pill_of(&newer, &ready).unwrap();
        assert_eq!(pill.label, "Restart to update");
        assert_eq!(pill.tone, UpdatePillTone::Ready);
        assert!(pill.applies_directly);
        let row = gear_row_of(&newer, &ready, true);
        assert_eq!(row.label, "Restart to update");
        assert_eq!(row.tone, Some(UpdatePillTone::Ready));

        // Failed -> warning pill and retry row.
        let failed = InstallState::Failed { version: "0.2.0".into(), error: "network reset".into() };
        let pill = top_bar_pill_of(&newer, &failed).unwrap();
        assert_eq!(pill.label, "Update failed");
        assert_eq!(pill.tone, UpdatePillTone::Warning);
        let row = gear_row_of(&newer, &failed, true);
        assert_eq!(row.label, "Update failed");
        assert_eq!(row.detail, "retry Dove 0.2.0");
        assert_eq!(row.tone, Some(UpdatePillTone::Warning));
    }

    #[test]
    fn rechecking_for_updates_preserves_ready_install_state() {
        let cx = gpui_test::TestAppContext::single();
        let staged = install::StagedUpdate {
            version: "0.2.0".into(),
            kind: install::InstallKind::LinuxTarball {
                asset: install::ReleaseAsset {
                    name: "dove-0.2.0-linux-x86_64.tar.gz".into(),
                    url: "https://github.com/doveide/dove/releases/download/v0.2.0/dove-0.2.0-linux-x86_64.tar.gz".into(),
                    size: 100,
                    digest: None,
                },
                target_exe: std::path::PathBuf::from("/home/me/.local/bin/dove"),
            },
            staged_file: std::path::PathBuf::from("/tmp/dove-0.2.0-linux-x86_64.tar.gz"),
        };
        cx.update(|cx| {
            cx.set_global(Updates {
                state: UpdateState::Newer {
                    version: "0.2.0".into(),
                    checked: SystemTime::now(),
                    notes: None,
                    url: None,
                    assets: Vec::new(),
                },
                install_state: InstallState::Ready(staged.clone()),
                ..Updates::default()
            });
            // Opening Settings triggers `check_now` -> `Checking`; must not wipe `Ready`.
            remember_state(UpdateState::Checking, cx);
            assert_eq!(install_state(cx), InstallState::Ready(staged.clone()));

            // Same newer version confirmed -> still `Ready`.
            remember_state(
                UpdateState::Newer { version: "0.2.0".into(), checked: SystemTime::now(), notes: None, url: None, assets: Vec::new() },
                cx,
            );
            assert_eq!(install_state(cx), InstallState::Ready(staged));

            // A newer release `0.3.0` supersedes `0.2.0` -> resets to `Idle`.
            remember_state(
                UpdateState::Newer { version: "0.3.0".into(), checked: SystemTime::now(), notes: None, url: None, assets: Vec::new() },
                cx,
            );
            assert_eq!(install_state(cx), InstallState::Idle);
        });
    }

    #[test]
    fn launch_detects_version_upgrades_and_local_rebuilds_once() {
        // First time recording a build: silent, no false "updated" banner.
        let mut seen = None;
        assert_eq!(detect_update_for(&mut seen, "0.1.3+aaa1111", "Initial", "2026-12-10"), None);
        assert_eq!(seen.as_deref(), Some("0.1.3+aaa1111"));

        // Same build on next start: nothing new.
        assert_eq!(detect_update_for(&mut seen, "0.1.3+aaa1111", "Initial", "2026-12-10"), None);

        // Same version, new commit: display the short revision but remember the full build ID.
        let current = "0.1.3+a5244e13edcf2fa7fe1351383c206b0c330e2226";
        let rebuilt = detect_update_for(&mut seen, current, "Add update badge", "2026-12-11").unwrap();
        assert!(!rebuilt.version_changed);
        assert_eq!(rebuilt.headline(), "Updated Dove (a5244e13)");
        assert_eq!(rebuilt.subtitle(), "Add update badge");
        assert_eq!(seen.as_deref(), Some(current));

        // Version upgrade: reports the new version and previous version.
        let upgraded = detect_update_for(&mut seen, "0.1.4+ccc3333", "dove 0.1.4", "2026-12-12").unwrap();
        assert!(upgraded.version_changed);
        assert_eq!(upgraded.headline(), "Updated to Dove 0.1.4");
        assert_eq!(upgraded.subtitle(), "Upgraded from 0.1.3");
        assert_eq!(seen.as_deref(), Some("0.1.4+ccc3333"));
    }

    #[test]
    fn downgrades_are_not_shown_as_upgrades() {
        // Rolling back 0.2.0 -> 0.1.4 stamps last_seen without showing an upgrade banner.
        let mut seen = Some("0.2.0+ddd4444".to_owned());
        assert_eq!(detect_update_for(&mut seen, "0.1.4+ccc3333", "Rollback", "2026-12-12"), None);
        assert_eq!(seen.as_deref(), Some("0.1.4+ccc3333"));

        // Upgrading back to 0.2.0 afterward is detected normally.
        let upgraded = detect_update_for(&mut seen, "0.2.0+eee5555", "dove 0.2.0", "2026-12-13").unwrap();
        assert!(upgraded.version_changed);
        assert_eq!(upgraded.headline(), "Updated to Dove 0.2.0");
        assert_eq!(upgraded.subtitle(), "Upgraded from 0.1.4");

        // Rolling back from a release to its pre-release is also a downgrade.
        let mut release_seen = Some("0.2.0".to_owned());
        assert_eq!(detect_update_for(&mut release_seen, "0.2.0-beta.1", "Beta", "2026-12-13"), None);
        assert_eq!(release_seen.as_deref(), Some("0.2.0-beta.1"));
    }

    #[test]
    fn startup_prefetch_respects_check_updates_opt_out() {
        let upgraded = JustUpdated::from_builds("0.1.3+aaa".into(), "0.1.4+bbb".into(), "Release", "2026-12-12");
        let rebuilt = JustUpdated::from_builds("0.1.4+aaa".into(), "0.1.4+bbb".into(), "Rebuild", "2026-12-12");

        assert!(should_prefetch_release_notes(Some(&upgraded), true));
        assert!(!should_prefetch_release_notes(Some(&upgraded), false));
        assert!(!should_prefetch_release_notes(Some(&rebuilt), true));
        assert!(!should_prefetch_release_notes(None, true));

        let cx = gpui_test::TestAppContext::single();
        cx.update(|cx| {
            cx.set_global(Updates::default());
            set_just_updated_with_check(Some(upgraded), false, cx);
            assert!(just_updated(cx).is_some());
            assert_eq!(cx.global::<Updates>().installed_notes, InstalledNotesState::NotFetched);
        });
    }

    #[test]
    fn installed_notes_state_prevents_duplicates_and_retries_failures() {
        struct EmptyView;
        impl Render for EmptyView {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div()
            }
        }

        let cx = gpui_test::TestAppContext::single();
        let window = cx.update(|cx| cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| EmptyView)).expect("test window"));
        let handle = AnyWindowHandle::from(window);

        let mut updates = Updates::default();
        // 1. Startup prefetch starts -> Loading; duplicate fetch prevented.
        assert!(begin_installed_notes_fetch(&mut updates));
        assert_eq!(updates.installed_notes, InstalledNotesState::Loading);
        assert!(!begin_installed_notes_fetch(&mut updates), "in-flight fetch must not duplicate");

        // 2. Clicking What's new while prefetch is in flight shows loading without spawning a second fetch.
        updates.just_updated = Some(JustUpdated::from_builds("0.1.3+aaa".into(), "0.1.4+bbb".into(), "Release", "2026-12-12"));
        assert!(!prepare_whats_new(&mut updates, handle));
        let dialog = updates.dialog.as_ref().unwrap();
        assert!(dialog.loading);

        // 3. Transient error transitions to Failed and falls back to local build notes.
        apply_installed_release_notes(&mut updates, None);
        assert_eq!(updates.installed_notes, InstalledNotesState::Failed);
        let dialog = updates.dialog.as_ref().unwrap();
        assert!(!dialog.loading);
        assert!(dialog.notes.as_deref().is_some_and(|n| n.contains("0.1.3+aaa")));

        // 4. Reopening What's new after Failed triggers a retry.
        updates.dialog = None;
        assert!(prepare_whats_new(&mut updates, handle), "Failed state should allow retry");
        assert!(begin_installed_notes_fetch(&mut updates));
        assert_eq!(updates.installed_notes, InstalledNotesState::Loading);

        // 5. Retry succeeds with release notes -> Loaded, no further refetches.
        apply_installed_release_notes(
            &mut updates,
            Some(ReleaseInfo {
                version: VERSION.to_owned(),
                notes: Some("## Highlights\n- Fixed".to_owned()),
                url: Some(format!("{RELEASES}/tag/v{VERSION}")),
                assets: Vec::new(),
            }),
        );
        assert!(matches!(updates.installed_notes, InstalledNotesState::Loaded { notes: Some(_), .. }));
        assert!(!begin_installed_notes_fetch(&mut updates), "Loaded state must not refetch");
        assert_eq!(updates.dialog.as_ref().unwrap().notes.as_deref(), Some("## Highlights\n- Fixed"));

        // 6. Loaded with empty release body still falls back to local build notes on later clicks.
        updates.installed_notes = InstalledNotesState::Loaded { notes: None, url: None };
        updates.dialog = None;
        assert!(!prepare_whats_new(&mut updates, handle));
        assert!(!updates.dialog.as_ref().unwrap().loading);
        assert_eq!(updates.dialog.as_ref().unwrap().notes, non_empty_local_build_notes(None));
    }

    #[test]
    fn markdown_headings_and_inline_spans_parse_cleanly() {
        assert_eq!(strip_heading("# Top"), Some((1, "Top")));
        assert_eq!(strip_heading("## Highlights"), Some((2, "Highlights")));
        assert_eq!(strip_heading("### Fixes"), Some((3, "Fixes")));
        assert_eq!(strip_heading("#### Details"), Some((4, "Details")));
        assert_eq!(strip_heading("#hashtag"), None);
        assert_eq!(strip_heading("####### too deep"), None);

        let parsed = parse_inline_markdown("Added **bold** and `code` in [#538](https://github.com/doveide/dove/pull/538) — done");
        assert_eq!(parsed.text, "Added bold and code in #538 — done");
        assert_eq!(parsed.spans.len(), 3);
        assert_eq!(&parsed.text[parsed.spans[0].0.clone()], "bold");
        assert_eq!(parsed.spans[0].1, InlineSpanKind::Bold);
        assert_eq!(&parsed.text[parsed.spans[1].0.clone()], "code");
        assert_eq!(parsed.spans[1].1, InlineSpanKind::Code);
        assert_eq!(&parsed.text[parsed.spans[2].0.clone()], "#538");
        assert_eq!(parsed.spans[2].1, InlineSpanKind::Link(Some("https://github.com/doveide/dove/pull/538".to_owned())));

        let unsafe_link = parse_inline_markdown("See [notes](javascript:alert(1))");
        assert_eq!(unsafe_link.text, "See notes");
        assert_eq!(unsafe_link.spans, vec![(4..9, InlineSpanKind::Link(None))]);
    }

    #[test]
    fn build_id_and_meta_distinguish_packaged_revisions_from_local_builds() {
        assert_eq!(build_id("0.1.3", "a5244e13"), "0.1.3+a5244e13");
        let revision = "a5244e13edcf2fa7fe1351383c206b0c330e2226";
        assert_eq!(build_id("0.1.3", "local build"), "0.1.3");
        assert_eq!(build_id("0.1.3", revision), format!("0.1.3+{revision}"));
        assert_eq!(build_meta_of(revision, "2026-12-11").as_deref(), Some("a5244e13 \u{b7} 2026-12-11"));
        assert_eq!(build_meta_of("abc1234", "").as_deref(), Some("abc1234"));
        assert_eq!(build_meta_of("local build", ""), None);
    }

    #[test]
    fn update_global_notifies_observers_and_drives_banner_and_dialog() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        struct EmptyView;
        impl Render for EmptyView {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div()
            }
        }

        let cx = gpui_test::TestAppContext::single();
        let notifications = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&notifications);
        let (window_a, window_b, _sub) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(crate::theme::ThemeKey::dark(), cx);
            cx.set_global(Updates::default());
            let sub = cx.observe_global::<Updates>(move |_| {
                counter.fetch_add(1, Ordering::SeqCst);
            });
            let a = cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| EmptyView)).expect("window a");
            let b = cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| EmptyView)).expect("window b");
            (AnyWindowHandle::from(a), AnyWindowHandle::from(b), sub)
        });
        cx.run_until_parked();
        notifications.store(0, Ordering::SeqCst);

        cx.update(|cx| {
            // 1. Newer release arrives -> badge & attention light up.
            remember_state(
                UpdateState::Newer {
                    version: "0.2.0".into(),
                    checked: SystemTime::now(),
                    notes: Some("## Highlights\n- New badge".into()),
                    url: Some("https://github.com/doveide/dove/releases/tag/v0.2.0".into()),
                    assets: Vec::new(),
                },
                cx,
            );
            assert!(has_attention(cx));
            assert_eq!(newer_version(cx).as_deref(), Some("0.2.0"));
            assert_eq!(gear_note(cx).as_deref(), Some("Dove 0.2.0 is out"));
        });
        cx.run_until_parked();
        assert!(notifications.load(Ordering::SeqCst) >= 1, "global observer fired after update");

        cx.update(|cx| {
            // 2. Open available update modal in window A -> only window A shows it, not window B.
            window_a
                .update(cx, |_, window, cx| {
                    open_available_update(window, cx);
                    assert!(dialog_open(window, cx));
                    assert!(dialog_overlay(window, cx).is_some());
                })
                .unwrap();
            window_b
                .update(cx, |_, window, cx| {
                    assert!(!dialog_open(window, cx), "modal must not leak into other windows");
                    assert!(dialog_overlay(window, cx).is_none());
                })
                .unwrap();
            let dialog = cx.global::<Updates>().dialog.as_ref().unwrap();
            assert_eq!(dialog.title, "Dove 0.2.0 is available");
            assert_eq!(dialog.notes.as_deref(), Some("## Highlights\n- New badge"));
            close_dialog(cx);
            window_a.update(cx, |_, window, cx| assert!(!dialog_open(window, cx))).unwrap();

            // 3. Startup local rebuild banner -> open What's new dismisses banner & populates local build notes.
            let rebuilt = JustUpdated::from_builds(
                "0.1.3+00000000112233445566778899aabbccddeeff00".into(),
                "0.1.3+a5244e13edcf2fa7fe1351383c206b0c330e2226".into(),
                "",
                "2026-12-11",
            );
            set_just_updated_with_check(Some(rebuilt), false, cx);
            assert!(just_updated(cx).is_some());
            window_a
                .update(cx, |_, window, cx| {
                    open_whats_new(window, cx);
                    assert!(dialog_open(window, cx));
                })
                .unwrap();
            assert!(just_updated(cx).is_none(), "opening What's new clears the corner banner");
            let dialog = cx.global::<Updates>().dialog.as_ref().unwrap();
            assert_eq!(dialog.title, "Updated Dove (a5244e13)");
            assert_eq!(dialog.subtitle, "Rebuilt from 00000000");
            assert_eq!(dialog.notes.as_deref().and_then(|notes| notes.lines().last()), Some("- Previous build: 0.1.3+00000000"));
            close_dialog(cx);
            window_a.update(cx, |_, window, cx| assert!(!dialog_open(window, cx))).unwrap();

            // 4. Dismissing the banner clears it without opening the modal.
            let rebuilt2 = JustUpdated::from_builds("0.1.3+00000000".into(), "0.1.3+a5244e13".into(), "Add update badge", "2026-12-11");
            set_just_updated_with_check(Some(rebuilt2), false, cx);
            dismiss_just_updated(cx);
            assert!(just_updated(cx).is_none());
            window_a.update(cx, |_, window, cx| assert!(!dialog_open(window, cx))).unwrap();

            // 5. `check_now_interactive` opens the available-update modal immediately when a newer release is already known.
            window_a
                .update(cx, |_, window, cx| {
                    check_now_interactive(window, cx);
                    assert!(dialog_open(window, cx));
                })
                .unwrap();
            assert_eq!(cx.global::<Updates>().dialog.as_ref().unwrap().title, "Dove 0.2.0 is available");
            close_dialog(cx);

            // 6. Clicking an in-progress download pill while a background re-check sets `Checking`
            //    must still open the available-update modal (not fall back to "What's new").
            mutate(cx, |updates| {
                updates.state = UpdateState::Checking;
                updates.install_state = InstallState::Downloading { version: "0.2.0".into(), downloaded: 1024, total: Some(4096) };
            });
            window_a
                .update(cx, |_, window, cx| {
                    open_available_update(window, cx);
                    assert!(dialog_open(window, cx));
                })
                .unwrap();
            let dialog = cx.global::<Updates>().dialog.as_ref().unwrap();
            assert_eq!(dialog.kind, WhatsNewKind::Available);
            assert_eq!(dialog.title, "Dove 0.2.0 is available");
            close_dialog(cx);

            // 7. Interactive check while already `Checking` attaches the target window instead of spawning a duplicate request.
            mutate(cx, |updates| {
                updates.state = UpdateState::Checking;
                updates.install_state = InstallState::Idle;
                updates.interactive_check = None;
            });
            window_a
                .update(cx, |_, window, cx| {
                    check_now_interactive(window, cx);
                })
                .unwrap();
            assert_eq!(cx.global::<Updates>().interactive_check, Some(window_a));
        });
    }
}
