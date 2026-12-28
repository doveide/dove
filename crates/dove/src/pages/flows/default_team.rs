//! Shared logic and menu/action builders for choosing which flow is the
//! default flow for new tasks (per project or across all projects).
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
    BUILTIN_ID, Flow, FlowId, OFF_ID,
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

/// Callback invoked after a default-flow write succeeds (e.g. clearing a
/// temporary per-task flow override in the new-task composer).
pub type OnChanged = Rc<dyn Fn(&mut Window, &mut App)>;

/// "No flow" display label in default-flow pickers and badges.
pub const NO_FLOW: &str = dove_flow::default::OFF_NAME;

/// The default flow of the open project, and that of every project without
/// one of its own: the same words in every menu, badge and button. They say
/// "for …", never "Default team", which is the built-in flow's name.
pub const DEFAULT_HERE: &str = "Default for this project";
pub const DEFAULT_ALL: &str = "Default for all projects";
/// Drops the project's own default.
pub const FOLLOW_ALL: &str = "Follow default for all projects";
/// How wide a menu with these rows is.
pub const MENU_W: f32 = 340.;

/// The one-click action that makes a flow the default: the open project's,
/// or with none open every project's.
pub fn use_as_default(in_project: bool) -> &'static str {
    if in_project { "Use as default for this project" } else { "Use as default for all projects" }
}

/// A flow's name as a menu row's detail, cut to what fits after the label.
pub fn short_name(name: &str) -> String {
    const MAX: usize = 18;
    if name.chars().count() <= MAX {
        return name.to_owned();
    }
    let head: String = name.chars().take(MAX - 1).collect();
    format!("{}…", head.trim_end())
}

/// How a flow relates to the current default-flow settings.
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
            CardBadge::UsedHere | CardBadge::DefaultElsewhere => DEFAULT_ALL,
            CardBadge::UsedHereProjectOnly => DEFAULT_HERE,
        }
    }

    pub fn active(self) -> bool {
        matches!(self, CardBadge::UsedHere | CardBadge::UsedHereProjectOnly)
    }
}

/// One candidate flow in a default-flow picker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DefaultOption {
    pub id: FlowId,
    pub name: String,
    /// `true` for a project-local flow in `.dove/flows/*.json`.
    pub project_only: bool,
    /// Why a chat cannot run it (`None` when runnable).
    pub refused: Option<String>,
}

/// Compute `id`'s default-flow state against `index` and `project_key`.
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

/// Label and active styling for the Flow editor's header default-flow button.
pub fn editor_button_label(state: DefaultState) -> (&'static str, bool) {
    if state.used_here && state.project_override {
        (DEFAULT_HERE, true)
    } else if state.used_here {
        (DEFAULT_ALL, true)
    } else if state.global_default {
        (DEFAULT_ALL, false)
    } else {
        ("Use as default", false)
    }
}

/// Why a parsed flow cannot be used as the default flow for new tasks (`None`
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

/// Why a library entry cannot be used as the default flow for new tasks.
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

/// All candidate default flows in display order: `No flow`, built-in `Default team`,
/// optionally the open project's `.dove/flows`, then the user's saved flows.
pub fn options(own: &[LibraryFlow], library: &[LibraryFlow], include_project: bool) -> Vec<DefaultOption> {
    let mut out = vec![
        DefaultOption { id: FlowId::new(OFF_ID), name: NO_FLOW.into(), project_only: false, refused: None },
        DefaultOption { id: FlowId::new(BUILTIN_ID), name: DEFAULT_TEAM.into(), project_only: false, refused: None },
    ];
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
    if id.as_str() == OFF_ID {
        return NO_FLOW.into();
    }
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
/// `None`) in `agent_dir` and return the updated index. A flow that already is
/// `root`'s default changes nothing: writing it again would drop the project's
/// own default when it is also the global one.
pub fn set_project_default_in(agent_dir: &Path, root: Option<&Path>, id: &FlowId) -> io::Result<Index> {
    let store = FlowStore::open(agent_dir);
    match root.map(project_key) {
        Some(key) if store.index().effective_for(Some(&key)) == *id => {}
        Some(key) => store.set_project_default(&key, id)?,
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

/// Revert `state`'s default-flow scope back to the built-in `Default team`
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

/// Set the global default flow for every project without an override. The
/// open project's own default stays.
pub fn set_global_default(id: &FlowId, window: &mut Window, cx: &mut App) -> bool {
    let Some(dir) = dove_agents::native::agent_dir() else { return false };
    finish_write(set_global_default_in(&dir, id, None), window, cx)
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
        items.push(MenuItem::new(FOLLOW_ALL).detail(short_name(&global_name)).on_select(move |window, cx| {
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
            if opt.id.as_str() == OFF_ID {
                item = item.detail("single agent");
            } else if opt.project_only {
                item = item.detail("this project");
            }
            if !checked {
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
        }
        items.push(item);
    }
    items
}

/// Submenu items for choosing the default flow for all projects.
pub fn global_menu_items(on_changed: Option<OnChanged>, cx: &App) -> Vec<MenuItem> {
    let (index, _own, flows) = library_snapshot(None, cx);
    let global_id = index.effective_default();

    let mut items = Vec::new();
    for opt in options(&[], &flows, false) {
        let checked = opt.id == global_id;
        let mut item = MenuItem::new(opt.name).check_icon(checked);
        if let Some(reason) = opt.refused {
            item = item.detail(reason).disabled(true);
        } else {
            if opt.id.as_str() == OFF_ID {
                item = item.detail("single agent");
            }
            if !checked {
                let id = opt.id;
                let on_changed = on_changed.clone();
                item = item.on_select(move |window, cx| {
                    if set_global_default(&id, window, cx)
                        && let Some(cb) = &on_changed
                    {
                        cb(window, cx);
                    }
                });
            }
        }
        items.push(item);
    }
    items
}

/// What choosing a [`DefaultRow`] does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DefaultAction {
    /// The flow is the open project's default.
    Here,
    /// The open project drops its own default.
    Follow,
    /// The flow is every project's default.
    All,
}

/// Persist `action` for the flow `id` in `agent_dir` and return the updated
/// index. Each scope is set on its own: a new default for all projects leaves
/// `root`'s own default as it is.
fn apply_in(agent_dir: &Path, action: DefaultAction, root: Option<&Path>, id: &FlowId) -> io::Result<Index> {
    match (action, root) {
        (DefaultAction::Follow, Some(root)) => clear_project_override_in(agent_dir, root),
        (DefaultAction::Follow, None) => Ok(FlowStore::open(agent_dir).index()),
        (DefaultAction::Here, root) => set_project_default_in(agent_dir, root, id),
        (DefaultAction::All, _) => set_global_default_in(agent_dir, id, None),
    }
}

/// One row of [`default_menu_items`], before it is a [`MenuItem`].
#[derive(Debug, PartialEq, Eq)]
struct DefaultRow {
    label: &'static str,
    /// Why the flow can't be this default, else the flow that is it now
    /// (`None` when it is this one: the row is checked).
    detail: Option<String>,
    checked: bool,
    disabled: bool,
    action: DefaultAction,
}

/// The rows that make one flow the default. `here_name` is the open
/// project's default now (`None`: no project), `all_name` that of all
/// projects; `every_project`, whether the flow can be the latter.
fn default_rows(
    state: DefaultState,
    refusal: Option<String>,
    every_project: bool,
    here_name: Option<&str>,
    all_name: &str,
) -> Vec<DefaultRow> {
    let row = |label, checked: bool, now: &str, refusal: Option<String>, action| DefaultRow {
        label,
        checked,
        disabled: refusal.is_some(),
        detail: refusal.or_else(|| (!checked).then(|| short_name(now))),
        action,
    };
    let mut rows = Vec::new();
    if let Some(here_name) = here_name {
        rows.push(row(DEFAULT_HERE, state.used_here, here_name, refusal.clone(), DefaultAction::Here));
        if state.project_override {
            rows.push(row(FOLLOW_ALL, false, all_name, None, DefaultAction::Follow));
        }
    }
    let refusal = if every_project { refusal } else { Some("project flow only".into()) };
    rows.push(row(DEFAULT_ALL, state.global_default, all_name, refusal, DefaultAction::All));
    rows
}

/// Menu items that make the flow `at` the default for this project or all
/// projects, the one in use checked: a flow card's ⋯ menu and the Flow
/// editor's. Choosing a checked row changes nothing. `refusal`: why a chat
/// can't run it.
pub fn default_menu_items(
    at: &FlowRef,
    refusal: Option<String>,
    root: Option<PathBuf>,
    on_changed: Option<OnChanged>,
    cx: &App,
) -> Vec<MenuItem> {
    let (index, own, flows) = library_snapshot(root.as_deref(), cx);
    let key = root.as_deref().map(project_key);
    let id = at.index_id();
    let state = status_of(&id, &index, key.as_deref());
    let name = |id: &FlowId| resolve_name(id, &own, &flows, root.as_deref());
    let here_name = key.as_deref().map(|key| name(&index.effective_for(Some(key))));
    let all_name = name(&index.effective_default());

    default_rows(state, refusal, at.for_every_project(), here_name.as_deref(), &all_name)
        .into_iter()
        .map(|row| {
            let mut item = MenuItem::new(row.label).check_icon(row.checked);
            if let Some(detail) = row.detail {
                item = item.detail(detail);
            }
            if row.disabled {
                return item.disabled(true);
            }
            if row.checked {
                return item;
            }
            let (id, root, on_changed) = (id.clone(), root.clone(), on_changed.clone());
            item.on_select(move |window, cx| {
                let Some(dir) = dove_agents::native::agent_dir() else { return };
                if finish_write(apply_in(&dir, row.action, root.as_deref(), &id), window, cx)
                    && let Some(cb) = &on_changed
                {
                    cb(window, cx);
                }
            })
        })
        .collect()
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
    let (index, _, _) = library_snapshot(root.as_deref(), cx);
    let key = root.as_deref().map(project_key);
    let id = at.index_id();
    let state = status_of(&id, &index, key.as_deref());
    let mut items = default_menu_items(at, flow_refusal(flow), root.clone(), on_changed.clone(), cx);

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
        assert_eq!(CardBadge::UsedHere.label(), "Default for all projects");
        assert_eq!(editor_button_label(s), ("Default for all projects", true));

        // Project overrides to flow_a while global stays built-in.
        index.projects.insert("/repo".into(), flow_a.clone());
        let s_a = status_of(&flow_a, &index, Some("/repo"));
        assert_eq!(s_a, DefaultState { used_here: true, project_override: true, global_default: false });
        assert_eq!(card_badge(s_a), Some(CardBadge::UsedHereProjectOnly));
        assert_eq!(CardBadge::UsedHereProjectOnly.label(), "Default for this project");
        assert_eq!(editor_button_label(s_a), ("Default for this project", true));

        let s_builtin = status_of(&builtin, &index, Some("/repo"));
        assert_eq!(s_builtin, DefaultState { used_here: false, project_override: false, global_default: true });
        assert_eq!(card_badge(s_builtin), Some(CardBadge::DefaultElsewhere));
        assert_eq!(CardBadge::DefaultElsewhere.label(), "Default for all projects");
        assert!(!CardBadge::DefaultElsewhere.active());
        assert_eq!(editor_button_label(s_builtin), ("Default for all projects", false));

        // Unselected flow has no badge and a "Use as default" button.
        let s_b = status_of(&flow_b, &index, Some("/repo"));
        assert_eq!(s_b, DefaultState { used_here: false, project_override: false, global_default: false });
        assert_eq!(card_badge(s_b), None);
        assert_eq!(editor_button_label(s_b), ("Use as default", false));
    }

    /// The rows as (label, detail, checked, disabled).
    fn shown(rows: &[DefaultRow]) -> Vec<(&str, Option<&str>, bool, bool)> {
        rows.iter().map(|row| (row.label, row.detail.as_deref(), row.checked, row.disabled)).collect()
    }

    #[test]
    fn menu_rows_say_the_scope_and_mark_the_default_in_use() {
        let state = |used_here, project_override, global_default| DefaultState { used_here, project_override, global_default };
        let none = state(false, false, false);

        // Not the default: each row names the flow that is.
        assert_eq!(
            shown(&default_rows(none, None, true, Some("Web team"), "Solo")),
            [("Default for this project", Some("Web team"), false, false), ("Default for all projects", Some("Solo"), false, false)]
        );
        // The default everywhere: both checked.
        assert_eq!(
            shown(&default_rows(state(true, false, true), None, true, Some("Solo"), "Solo")),
            [("Default for this project", None, true, false), ("Default for all projects", None, true, false)]
        );
        // This project's own default can be dropped again.
        assert_eq!(
            shown(&default_rows(state(true, true, false), None, true, Some("Web team"), "Solo")),
            [
                ("Default for this project", None, true, false),
                ("Follow default for all projects", Some("Solo"), false, false),
                ("Default for all projects", Some("Solo"), false, false),
            ]
        );
        // With no project open there is one scope.
        assert_eq!(shown(&default_rows(none, None, true, None, "Solo")), [("Default for all projects", Some("Solo"), false, false)]);
    }

    #[test]
    fn menu_rows_say_why_a_flow_cant_be_the_default() {
        let state = DefaultState { used_here: false, project_override: false, global_default: false };
        assert_eq!(
            shown(&default_rows(state, Some("no On prompt".into()), true, Some("Solo"), "Solo")),
            [
                ("Default for this project", Some("no On prompt"), false, true),
                ("Default for all projects", Some("no On prompt"), false, true),
            ]
        );
        // A `.dove/flows` flow can only be its project's.
        assert_eq!(
            shown(&default_rows(state, None, false, Some("Solo"), "Solo")),
            [
                ("Default for this project", Some("Solo"), false, false),
                ("Default for all projects", Some("project flow only"), false, true)
            ]
        );
        // A default that broke since can still be dropped.
        let broken = DefaultState { used_here: true, project_override: true, global_default: false };
        assert_eq!(
            shown(&default_rows(broken, Some("2 problems".into()), true, Some("Web team"), "Solo")),
            [
                ("Default for this project", Some("2 problems"), true, true),
                ("Follow default for all projects", Some("Solo"), false, false),
                ("Default for all projects", Some("2 problems"), false, true),
            ]
        );
    }

    #[test]
    fn long_names_are_cut_to_fit_a_menu_row() {
        assert_eq!(short_name("Solo + reviewer"), "Solo + reviewer");
        assert_eq!(short_name("Plan, build and review"), "Plan, build and r…");
        assert_eq!(short_name("Überprüfung für äl"), "Überprüfung für äl");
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
                (OFF_ID, NO_FLOW, false, None),
                (BUILTIN_ID, DEFAULT_TEAM, false, None),
                ("project:web", "Web team", true, None),
                ("project:nightly", "Nightly", true, Some("no On prompt")),
                ("solo", "Solo + reviewer", false, None),
                ("broken", "Broken", false, Some("2 problems")),
                ("bad", "Bad", false, Some("couldn't open")),
            ]
        );
        assert_eq!(resolve_name(&FlowId::new(OFF_ID), &own, &user, None), NO_FLOW);

        let global_only = options(&own, &user, false);
        assert!(global_only.iter().all(|o| !o.project_only));
        assert_eq!(global_only.len(), 5);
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

    #[test]
    fn each_scopes_default_is_set_without_touching_the_other() {
        let uniq = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
        let root_tmp = std::env::temp_dir().join(format!("dove-default-scopes-{}-{uniq}", std::process::id()));
        let agent_dir = root_tmp.join("agent");
        let repo = root_tmp.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let key = project_key(&repo);
        let (own, other) = (FlowId::new("own"), FlowId::new("other"));
        let apply = |action, id: &FlowId| apply_in(&agent_dir, action, Some(&repo), id).unwrap();

        // The project's own default survives a new default for all projects.
        apply(DefaultAction::Here, &own);
        let index = apply(DefaultAction::All, &other);
        assert_eq!(index.effective_default(), other);
        assert_eq!(index.project_override(&key), Some(&own));

        // Also when both are the same flow, and when that flow, now checked
        // in both rows, is chosen again.
        for action in [DefaultAction::All, DefaultAction::All, DefaultAction::Here] {
            let index = apply(action, &own);
            assert_eq!(index.effective_default(), own);
            assert_eq!(index.project_override(&key), Some(&own));
        }

        // Only following drops it.
        let index = apply(DefaultAction::Follow, &own);
        assert_eq!(index.project_override(&key), None);
        assert_eq!(index.effective_default(), own);

        let _ = std::fs::remove_dir_all(&root_tmp);
    }
}
