//! Shared logic and menu/action builders for choosing which flow is the
//! default team for new tasks (per project or across all projects).
//!
//! Used by Settings › Agents, the composer's flow chip and `+ Context › Flow`,
//! the Flow editor (header and Flow tab), and Agents › Flows cards so every
//! surface agrees on which flows can run from chat, how defaults resolve, and
//! how `flows/index.json` is updated.

use std::{
    io,
    path::{Path, PathBuf},
    rc::Rc,
};

use dove_flow::{
    BUILTIN_ID, Flow, FlowId,
    store::{FlowStore, Index, project_key},
};
use gpui_kit::assets::IconName;
use gpui_kit::*;

use super::data::{DEFAULT_TEAM, FlowRef};
use crate::{
    flow_triggers::{FlowLibrary, LibraryFlow},
    kit::MenuItem,
    project::NoticeLevel,
    workspace::notify,
};

/// Callback invoked after a default-team write succeeds (e.g. clearing a
/// temporary per-task flow override in the new-task composer).
pub type OnChanged = Rc<dyn Fn(&mut Window, &mut App)>;

/// How a flow relates to the current default-team settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DefaultState {
    /// New tasks in the active project (or globally with no project) start on
    /// this flow.
    pub used_here: bool,
    /// Explicitly pinned for the active project (an override in
    /// `index.projects`).
    pub project_override: bool,
    /// The global default (`All projects`).
    pub global_default: bool,
}

/// Badge drawn on a card on the Flows page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardBadge {
    /// Used for new tasks here (following the global default or with no
    /// project open).
    UsedHere,
    /// Explicitly overridden for this project.
    UsedHereProjectOnly,
    /// The global default, while another flow overrides this project.
    DefaultElsewhere,
}

impl CardBadge {
    pub fn label(self) -> &'static str {
        match self {
            CardBadge::UsedHere => "used for new tasks",
            CardBadge::UsedHereProjectOnly => "used for new tasks · this project",
            CardBadge::DefaultElsewhere => "default elsewhere",
        }
    }

    pub fn active(self) -> bool {
        matches!(self, CardBadge::UsedHere | CardBadge::UsedHereProjectOnly)
    }
}

/// One candidate flow in a default-team picker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DefaultOption {
    pub id: FlowId,
    pub name: String,
    /// `true` for a project-local flow in `.dove/flows/*.json`.
    pub project_only: bool,
    /// Why a chat cannot run it (`None` when runnable).
    pub refused: Option<String>,
}

/// Compute `id`'s default-team state against `index` and `project_key`.
pub fn status_of(id: &FlowId, index: &Index, project_key: Option<&str>) -> DefaultState {
    let global_id = index.effective_default();
    let effective_id = index.effective_for(project_key);
    let project_override = project_key.and_then(|key| index.project_override(key)).is_some_and(|over| over == id);
    DefaultState { used_here: effective_id == *id, project_override, global_default: global_id == *id }
}

/// The badge a card on Agents › Flows shows for `state`.
pub fn card_badge(state: DefaultState) -> Option<CardBadge> {
    if state.used_here {
        Some(if state.project_override { CardBadge::UsedHereProjectOnly } else { CardBadge::UsedHere })
    } else if state.global_default {
        Some(CardBadge::DefaultElsewhere)
    } else {
        None
    }
}

/// Label and active styling for the Flow editor's header default-team button.
pub fn editor_button_label(state: DefaultState) -> (&'static str, bool) {
    if state.used_here && state.project_override {
        ("Default · this project", true)
    } else if state.used_here {
        ("Default team", true)
    } else if state.global_default {
        ("Default · other projects", false)
    } else {
        ("Use as default", false)
    }
}

/// Why a parsed flow cannot be used as the default team for new tasks (`None`
/// when runnable from chat).
pub fn flow_refusal(flow: Option<&Flow>) -> Option<String> {
    let Some(flow) = flow else { return Some("couldn't open".into()) };
    if dove_flow::validate::chat_problem(flow).is_some() {
        return Some("no On prompt".into());
    }
    let errors = dove_flow::validate(flow).iter().filter(|problem| problem.severity == dove_flow::Severity::Error).count();
    match errors {
        0 => None,
        1 => Some("1 problem".into()),
        n => Some(format!("{n} problems")),
    }
}

/// Why a library entry cannot be used as the default team for new tasks.
pub fn library_refusal(saved: &LibraryFlow) -> Option<String> {
    if saved.flow.is_none() {
        Some("couldn't open".into())
    } else if !saved.chat {
        Some("no On prompt".into())
    } else if saved.errors == 1 {
        Some("1 problem".into())
    } else if saved.errors > 1 {
        Some(format!("{} problems", saved.errors))
    } else {
        None
    }
}

/// All candidate default flows in display order: built-in `Default team`,
/// optionally the open project's `.dove/flows`, then the user's saved flows.
pub fn options(own: &[LibraryFlow], library: &[LibraryFlow], include_project: bool) -> Vec<DefaultOption> {
    let mut out = vec![DefaultOption { id: FlowId::new(BUILTIN_ID), name: DEFAULT_TEAM.into(), project_only: false, refused: None }];
    if include_project {
        out.extend(own.iter().map(|saved| DefaultOption {
            id: saved.id.clone(),
            name: saved.name.clone(),
            project_only: true,
            refused: library_refusal(saved),
        }));
    }
    out.extend(library.iter().map(|saved| DefaultOption {
        id: saved.id.clone(),
        name: saved.name.clone(),
        project_only: false,
        refused: library_refusal(saved),
    }));
    out
}

/// Human-readable display name for flow `id`.
pub fn resolve_name(id: &FlowId, own: &[LibraryFlow], library: &[LibraryFlow], root: Option<&Path>) -> String {
    if id.as_str() == BUILTIN_ID {
        return DEFAULT_TEAM.into();
    }
    if let Some(saved) = own.iter().chain(library).find(|saved| saved.id == *id) {
        return saved.name.clone();
    }
    if let Some(root) = root
        && let Some(path) = dove_flow::project::mapped_file(root, id).or_else(|| dove_flow::project::find(root, id))
        && let Ok(flow) = dove_flow::project::read(&path)
        && !flow.name.trim().is_empty()
    {
        return flow.name;
    }
    id.to_string()
}

/// Persist the default flow for `root` (or global default when `root` is
/// `None`) in `agent_dir` and return the updated index.
pub fn set_project_default_in(agent_dir: &Path, root: Option<&Path>, id: &FlowId) -> io::Result<Index> {
    let store = FlowStore::open(agent_dir);
    match root {
        Some(root) => store.set_project_default(&project_key(root), id)?,
        None => store.set_global_default(id, None)?,
    }
    Ok(store.index())
}

/// Remove `root`'s explicit project override in `agent_dir` and return the
/// updated index.
pub fn clear_project_override_in(agent_dir: &Path, root: &Path) -> io::Result<Index> {
    let store = FlowStore::open(agent_dir);
    store.set_project(&project_key(root), None)?;
    Ok(store.index())
}

/// Persist the global default flow (`All projects`) in `agent_dir`, optionally
/// clearing `clear_project`'s override, and return the updated index.
pub fn set_global_default_in(agent_dir: &Path, id: &FlowId, clear_project: Option<&Path>) -> io::Result<Index> {
    let store = FlowStore::open(agent_dir);
    let key = clear_project.map(project_key);
    store.set_global_default(id, key.as_deref())?;
    Ok(store.index())
}

fn finish_write(result: io::Result<Index>, window: &mut Window, cx: &mut App) -> bool {
    match result {
        Ok(index) => {
            FlowLibrary::set_index_global(index, cx);
            cx.refresh_windows();
            true
        }
        Err(error) => {
            notify(window, cx, NoticeLevel::Error, format!("That couldn't be saved: {error}"));
            false
        }
    }
}

/// Set the default flow for `root` (or globally when `root` is `None`).
pub fn set_project_default(root: Option<&Path>, id: &FlowId, window: &mut Window, cx: &mut App) -> bool {
    let Some(dir) = dove_agents::native::agent_dir() else { return false };
    finish_write(set_project_default_in(&dir, root, id), window, cx)
}

/// Clear the explicit override for `root` so it inherits the global default.
pub fn clear_project_override(root: &Path, window: &mut Window, cx: &mut App) -> bool {
    let Some(dir) = dove_agents::native::agent_dir() else { return false };
    finish_write(clear_project_override_in(&dir, root), window, cx)
}

/// Revert `state`'s default-team scope back to the built-in `Default team`
/// in `agent_dir`. Only clears `root`'s project override when `state` itself
/// is that project override so resetting the global default never wipes an
/// unrelated project pin.
pub fn reset_to_builtin_in(agent_dir: &Path, state: DefaultState, root: Option<&Path>) -> io::Result<Index> {
    let builtin = FlowId::new(BUILTIN_ID);
    if state.global_default {
        let clear_project = state.project_override.then_some(root).flatten();
        set_global_default_in(agent_dir, &builtin, clear_project)
    } else {
        set_project_default_in(agent_dir, root, &builtin)
    }
}

/// Set the global default flow for every project without an override.
pub fn set_global_default(id: &FlowId, clear_project: Option<&Path>, window: &mut Window, cx: &mut App) -> bool {
    let Some(dir) = dove_agents::native::agent_dir() else { return false };
    finish_write(set_global_default_in(&dir, id, clear_project), window, cx)
}

/// Snapshot of `(index, own_flows, user_flows)` from [`FlowLibrary`].
pub fn library_snapshot(root: Option<&Path>, cx: &App) -> (Index, Vec<LibraryFlow>, Vec<LibraryFlow>) {
    let Some(library) = FlowLibrary::global(cx) else {
        return (Index::default(), Vec::new(), Vec::new());
    };
    let library = library.read(cx);
    let own = root.map_or_else(Vec::new, |root| library.project_flows(root).to_vec());
    (library.index().clone(), own, library.flows().to_vec())
}

/// Display name of the current effective flow for `root` (or global).
pub fn active_default_name(root: Option<&Path>, cx: &App) -> String {
    let (index, own, flows) = library_snapshot(root, cx);
    let key = root.map(project_key);
    let id = index.effective_for(key.as_deref());
    resolve_name(&id, &own, &flows, root)
}

/// Display name of the current global default (`All projects`).
pub fn global_default_name(root: Option<&Path>, cx: &App) -> String {
    let (index, own, flows) = library_snapshot(root, cx);
    let id = index.effective_default();
    resolve_name(&id, &own, &flows, root)
}

/// Submenu items for choosing the default flow for `root` (this project).
pub fn project_menu_items(root: Option<PathBuf>, on_changed: Option<OnChanged>, cx: &App) -> Vec<MenuItem> {
    let (index, own, flows) = library_snapshot(root.as_deref(), cx);
    let key = root.as_deref().map(project_key);
    let active_id = index.effective_for(key.as_deref());
    let has_override = key.as_deref().and_then(|key| index.project_override(key)).is_some();
    let global_name = resolve_name(&index.effective_default(), &own, &flows, root.as_deref());

    let mut items = Vec::new();
    if let (Some(root_path), true) = (root.clone(), has_override) {
        let on_changed = on_changed.clone();
        items.push(MenuItem::new("Follow all-projects default").detail(global_name).on_select(move |window, cx| {
            if clear_project_override(&root_path, window, cx)
                && let Some(cb) = &on_changed
            {
                cb(window, cx);
            }
        }));
        items.push(MenuItem::separator());
    }
    for opt in options(&own, &flows, root.is_some()) {
        let checked = opt.id == active_id;
        let mut item = MenuItem::new(opt.name).check_icon(checked);
        if let Some(reason) = opt.refused {
            item = item.detail(reason).disabled(true);
        } else {
            if opt.project_only {
                item = item.detail("this project");
            }
            let root = root.clone();
            let id = opt.id;
            let on_changed = on_changed.clone();
            item = item.on_select(move |window, cx| {
                if set_project_default(root.as_deref(), &id, window, cx)
                    && let Some(cb) = &on_changed
                {
                    cb(window, cx);
                }
            });
        }
        items.push(item);
    }
    items
}

/// Submenu items for choosing the default flow for all projects.
pub fn global_menu_items(clear_project: Option<PathBuf>, on_changed: Option<OnChanged>, cx: &App) -> Vec<MenuItem> {
    let (index, _own, flows) = library_snapshot(clear_project.as_deref(), cx);
    let global_id = index.effective_default();

    let mut items = Vec::new();
    for opt in options(&[], &flows, false) {
        let checked = opt.id == global_id;
        let mut item = MenuItem::new(opt.name).check_icon(checked);
        if let Some(reason) = opt.refused {
            item = item.detail(reason).disabled(true);
        } else {
            let clear_project = clear_project.clone();
            let id = opt.id;
            let on_changed = on_changed.clone();
            item = item.on_select(move |window, cx| {
                if set_global_default(&id, clear_project.as_deref(), window, cx)
                    && let Some(cb) = &on_changed
                {
                    cb(window, cx);
                }
            });
        }
        items.push(item);
    }
    items
}

/// Menu items for the Flow editor's header button and Flow tab control for the
/// currently open flow `at`.
pub fn flow_editor_menu_items(
    at: &FlowRef,
    flow: Option<&Flow>,
    root: Option<PathBuf>,
    on_changed: Option<OnChanged>,
    cx: &App,
) -> Vec<MenuItem> {
    let (index, own, flows) = library_snapshot(root.as_deref(), cx);
    let key = root.as_deref().map(project_key);
    let id = at.index_id();
    let state = status_of(&id, &index, key.as_deref());
    let refusal = flow_refusal(flow);
    let global_id = index.effective_default();
    let global_name = resolve_name(&global_id, &own, &flows, root.as_deref());

    let mut items = Vec::new();
    if let Some(root_path) = root.clone() {
        let mut item = MenuItem::new("Use for new tasks in this project").check_icon(state.used_here);
        if let Some(reason) = refusal.clone() {
            item = item.detail(reason).disabled(true);
        } else {
            let id = id.clone();
            let on_changed = on_changed.clone();
            item = item.on_select(move |window, cx| {
                if set_project_default(Some(&root_path), &id, window, cx)
                    && let Some(cb) = &on_changed
                {
                    cb(window, cx);
                }
            });
        }
        items.push(item);
        if state.project_override && global_id.as_str() != BUILTIN_ID {
            let root_path = root.clone().unwrap();
            let on_changed = on_changed.clone();
            items.push(MenuItem::new("Follow all-projects default").detail(global_name).on_select(move |window, cx| {
                if clear_project_override(&root_path, window, cx)
                    && let Some(cb) = &on_changed
                {
                    cb(window, cx);
                }
            }));
        }
    }
    if at.for_every_project() {
        let mut item = MenuItem::new("Use in every project").check_icon(state.global_default);
        if let Some(reason) = refusal {
            item = item.detail(reason).disabled(true);
        } else {
            let id = id.clone();
            let root = root.clone();
            let on_changed = on_changed.clone();
            item = item.on_select(move |window, cx| {
                if set_global_default(&id, root.as_deref(), window, cx)
                    && let Some(cb) = &on_changed
                {
                    cb(window, cx);
                }
            });
        }
        items.push(item);
    } else {
        items.push(MenuItem::new("Use in every project").detail("project flow only").disabled(true));
    }

    if (state.used_here || state.global_default) && id.as_str() != BUILTIN_ID {
        items.push(MenuItem::separator());
        let root = root.clone();
        let on_changed = on_changed.clone();
        items.push(MenuItem::new("Back to built-in Default team").icon(IconName::Bot).on_select(move |window, cx| {
            let Some(dir) = dove_agents::native::agent_dir() else { return };
            if finish_write(reset_to_builtin_in(&dir, state, root.as_deref()), window, cx)
                && let Some(cb) = &on_changed
            {
                cb(window, cx);
            }
        }));
    }
    items
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;
    use std::sync::Arc;

    use super::*;

    fn valid_flow(name: &str) -> Flow {
        let mut flow = dove_flow::default_flow(&dove_flow::default::bundled(), false);
        flow.name = name.into();
        flow
    }

    fn saved(id: &str, name: &str, chat: bool, errors: usize, opens: bool) -> LibraryFlow {
        let flow = opens.then(|| Arc::new(valid_flow(name)));
        LibraryFlow { id: FlowId::new(id), name: name.into(), errors, flow, chat }
    }

    #[test]
    fn status_and_badges_distinguish_global_and_project_defaults() {
        let builtin = FlowId::new(BUILTIN_ID);
        let flow_a = FlowId::new("flow-a");
        let flow_b = FlowId::new("flow-b");
        let mut index = Index::default();

        // Initially built-in Default team is active everywhere.
        let s = status_of(&builtin, &index, Some("/repo"));
        assert_eq!(s, DefaultState { used_here: true, project_override: false, global_default: true });
        assert_eq!(card_badge(s), Some(CardBadge::UsedHere));
        assert_eq!(editor_button_label(s), ("Default team", true));

        // Project overrides to flow_a while global stays built-in.
        index.projects.insert("/repo".into(), flow_a.clone());
        let s_a = status_of(&flow_a, &index, Some("/repo"));
        assert_eq!(s_a, DefaultState { used_here: true, project_override: true, global_default: false });
        assert_eq!(card_badge(s_a), Some(CardBadge::UsedHereProjectOnly));
        assert_eq!(editor_button_label(s_a), ("Default · this project", true));

        let s_builtin = status_of(&builtin, &index, Some("/repo"));
        assert_eq!(s_builtin, DefaultState { used_here: false, project_override: false, global_default: true });
        assert_eq!(card_badge(s_builtin), Some(CardBadge::DefaultElsewhere));
        assert_eq!(editor_button_label(s_builtin), ("Default · other projects", false));

        // Unselected flow has no badge and "Use as default" button.
        let s_b = status_of(&flow_b, &index, Some("/repo"));
        assert_eq!(s_b, DefaultState { used_here: false, project_override: false, global_default: false });
        assert_eq!(card_badge(s_b), None);
        assert_eq!(editor_button_label(s_b), ("Use as default", false));
    }

    #[test]
    fn options_order_builtin_project_then_user_and_flag_unrunnable_flows() {
        let own = [saved("project:web", "Web team", true, 0, true), saved("project:nightly", "Nightly", false, 0, true)];
        let user = [
            saved("solo", "Solo + reviewer", true, 0, true),
            saved("broken", "Broken", true, 2, true),
            saved("bad", "Bad", true, 0, false),
        ];

        let with_project = options(&own, &user, true);
        let summary: Vec<(&str, &str, bool, Option<&str>)> =
            with_project.iter().map(|o| (o.id.as_str(), o.name.as_str(), o.project_only, o.refused.as_deref())).collect();
        assert_eq!(
            summary,
            [
                (BUILTIN_ID, DEFAULT_TEAM, false, None),
                ("project:web", "Web team", true, None),
                ("project:nightly", "Nightly", true, Some("no On prompt")),
                ("solo", "Solo + reviewer", false, None),
                ("broken", "Broken", false, Some("2 problems")),
                ("bad", "Bad", false, Some("couldn't open")),
            ]
        );

        let global_only = options(&own, &user, false);
        assert!(global_only.iter().all(|o| !o.project_only));
        assert_eq!(global_only.len(), 4);
    }

    #[test]
    fn flow_refusal_rejects_non_chat_and_broken_flows() {
        assert_eq!(flow_refusal(None), Some("couldn't open".into()));
        assert_eq!(flow_refusal(Some(&valid_flow("Good"))), None);
        let nightly = dove_flow::gallery::gallery("nightly-updates").unwrap();
        assert_eq!(flow_refusal(Some(&nightly)), Some("no On prompt".into()));
    }

    #[test]
    fn persistence_round_trips_project_global_and_clear_override() {
        let uniq = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
        let root_tmp = std::env::temp_dir().join(format!("dove-default-team-{}-{uniq}", std::process::id()));
        let agent_dir = root_tmp.join("agent");
        let repo_a = root_tmp.join("repo-a");
        let repo_b = root_tmp.join("repo-b");
        std::fs::create_dir_all(&repo_a).unwrap();
        std::fs::create_dir_all(&repo_b).unwrap();

        let flow_a = FlowId::new("flow-a");
        let flow_b = FlowId::new("flow-b");
        let builtin = FlowId::new(BUILTIN_ID);

        // Set project A to flow_a.
        let idx = set_project_default_in(&agent_dir, Some(&repo_a), &flow_a).unwrap();
        assert_eq!(idx.effective_for(Some(&project_key(&repo_a))), flow_a);
        assert_eq!(idx.effective_for(Some(&project_key(&repo_b))), builtin);

        // Set global default to flow_b without clearing repo_a: repo_a keeps its override, repo_b follows global.
        let idx = set_global_default_in(&agent_dir, &flow_b, None).unwrap();
        assert_eq!(idx.effective_for(Some(&project_key(&repo_a))), flow_a);
        assert_eq!(idx.effective_for(Some(&project_key(&repo_b))), flow_b);

        // Clearing repo_a's override makes it inherit flow_b.
        let idx = clear_project_override_in(&agent_dir, &repo_a).unwrap();
        assert_eq!(idx.effective_for(Some(&project_key(&repo_a))), flow_b);
        assert_eq!(idx.project_override(&project_key(&repo_a)), None);

        // Pinning repo_a back to built-in, then setting global to flow_a with clear_project=repo_a clears the pin.
        let idx = set_project_default_in(&agent_dir, Some(&repo_a), &builtin).unwrap();
        assert_eq!(idx.project_override(&project_key(&repo_a)), Some(&builtin));
        let idx = set_global_default_in(&agent_dir, &flow_a, Some(&repo_a)).unwrap();
        assert_eq!(idx.project_override(&project_key(&repo_a)), None);
        assert_eq!(idx.effective_for(Some(&project_key(&repo_a))), flow_a);

        // Resetting global flow_a back to built-in while repo_a overrides to flow_b must keep repo_a's override.
        let idx = set_project_default_in(&agent_dir, Some(&repo_a), &flow_b).unwrap();
        let state_a = status_of(&flow_a, &idx, Some(&project_key(&repo_a)));
        assert_eq!(state_a, DefaultState { used_here: false, project_override: false, global_default: true });
        let idx = reset_to_builtin_in(&agent_dir, state_a, Some(&repo_a)).unwrap();
        assert_eq!(idx.effective_default(), builtin);
        assert_eq!(idx.project_override(&project_key(&repo_a)), Some(&flow_b));

        let _ = std::fs::remove_dir_all(&root_tmp);
    }
}
