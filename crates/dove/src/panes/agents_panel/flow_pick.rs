//! Choosing the saved flow one task runs on, rather than the one the
//! project resolves to (Settings › Models & roles): the "Flow" row of the
//! "+" menu, in the new-task box (the task starts on it) and in a task's
//! chat box (`AgentSession::set_flow`: it runs on it from its next prompt).
//! Its submenu lists the default flow and the user's saved flows
//! ([`FlowLibrary`]), the one in use checked; a flow a chat can't run is
//! shown greyed with why.

use std::{
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use dove_agents::FlowChoice;
use dove_flow::{BUILTIN_ID, OFF_ID};
use gpui_kit::assets::IconName;
use gpui_kit::*;

use crate::{
    flow_triggers::{FlowLibrary, LibraryFlow},
    kit::MenuItem,
    pages::flows::default_team,
};

/// The "No flow" choice's name in menus and on the Agents tab's flow chip.
pub(super) const NO_FLOW: &str = dove_flow::default::OFF_NAME;
/// The built-in flow's name in the menu and on the Agents tab's flow chip.
const DEFAULT: &str = "Default team";
/// The new-task box's row for "whatever the project runs": its default, not
/// the built-in [`DEFAULT`].
const PROJECT: &str = "The default flow";

/// What picking a row does: `None` is the project's flow.
pub(super) type OnPick = Rc<dyn Fn(Option<FlowChoice>, &mut Window, &mut App)>;

/// One flow the menu offers.
#[derive(Debug, PartialEq, Eq)]
struct Choice {
    id: Arc<str>,
    /// The flow's own id inside its file (for project flows, where `id` is
    /// `project:<slug>` while `FlowEvent::Loaded` names the file's UUID).
    flow_id: Option<Arc<str>>,
    name: String,
    /// Why a chat can't run it.
    refused: Option<String>,
}

impl Choice {
    fn matches(&self, id: &str) -> bool {
        &*self.id == id || self.flow_id.as_deref() == Some(id)
    }
}

/// "No flow" (single solo agent), then the default flow, then the project's
/// own (`.dove/flows`), then the user's saved ones, as the library lists them.
fn choices(library: &[LibraryFlow], own: &[LibraryFlow]) -> Vec<Choice> {
    let mut out = vec![
        Choice { id: OFF_ID.into(), flow_id: None, name: NO_FLOW.into(), refused: None },
        Choice { id: BUILTIN_ID.into(), flow_id: None, name: DEFAULT.into(), refused: None },
    ];
    out.extend(own.iter().chain(library).map(|saved| Choice {
        id: saved.id.as_str().into(),
        flow_id: saved.flow.as_ref().map(|flow| flow.id.as_str().into()),
        name: saved.name.clone(),
        refused: refusal(saved),
    }));
    out
}

/// Why a chat can't run `saved` (`validate::chat_problem`), if it can't.
fn refusal(saved: &LibraryFlow) -> Option<String> {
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

/// The choice that runs flow `id`: a project flow (`project:<slug>`) runs
/// its file in `root`.
fn choice_of(id: &str, root: Option<&Path>) -> FlowChoice {
    let slug = dove_flow::project::referenced(&dove_flow::model::FlowId::new(id)).map(str::to_owned);
    match (slug, root) {
        _ if id == OFF_ID => FlowChoice::Off,
        _ if id == BUILTIN_ID => FlowChoice::Builtin,
        (Some(slug), Some(root)) => {
            FlowChoice::File(dove_flow::project::dir(root).join(format!("{slug}.{}", dove_flow::project::EXTENSION)))
        }
        _ => FlowChoice::Saved(id.into()),
    }
}

/// The flow id `choice` runs, for the menu's check (a project flow's file:
/// its `project:<slug>`; `None`: another file or a Test run, which the
/// menu doesn't list).
pub(super) fn id_of(choice: &FlowChoice) -> Option<String> {
    match choice {
        FlowChoice::Off => Some(OFF_ID.to_owned()),
        FlowChoice::Builtin => Some(BUILTIN_ID.to_owned()),
        FlowChoice::Saved(id) => Some(id.to_string()),
        FlowChoice::File(path) if dove_flow::project::is_flow_file(path) => Some(dove_flow::project::reference(path).to_string()),
        FlowChoice::File(_) | FlowChoice::TestRun { .. } => None,
    }
}

/// The window's project, whose own flows the menu lists.
fn project_root(cx: &App) -> Option<PathBuf> {
    let project = cx.try_global::<crate::panes::PaneDeps>()?.project.read(cx);
    (!project.is_none()).then(|| project.root().to_path_buf())
}

/// The menu's flows: the user's and the window's project's own.
fn listed(cx: &App) -> (Vec<Choice>, Option<PathBuf>) {
    let root = project_root(cx);
    let Some(library) = FlowLibrary::global(cx) else { return (choices(&[], &[]), root) };
    let library = library.read(cx);
    let own = root.as_deref().map_or(&[][..], |root| library.project_flows(root));
    (choices(library.flows(), own), root)
}

/// The "Flow" row's detail text: the flow in use, or `"Current → Next"`
/// while a switch to another flow waits for the current turn to end.
fn row_detail(choices: &[Choice], current: Option<&str>, pending: Option<&str>, project: Option<&SharedString>) -> Option<String> {
    let cur = current.and_then(|id| choices.iter().find(|choice| choice.matches(id)));
    let next = pending.and_then(|id| choices.iter().find(|choice| choice.matches(id)));
    match (cur, next) {
        (Some(cur), Some(next)) if cur.id != next.id => Some(format!("{} → {}", cur.name, next.name)),
        (Some(cur), _) => Some(cur.name.clone()),
        (None, Some(next)) if project.is_none() => Some(next.name.clone()),
        (None, _) => project.map(|_| PROJECT.to_string()),
    }
}

/// The "Flow" row and its submenu. `current` is the flow in use (`None`:
/// the project's, or not known yet); `pending`, a flow queued to take effect
/// after the current turn; `project`, the name of the flow the project runs,
/// adds "The default flow" as the first choice (the new-task box, where
/// nothing runs yet).
pub(super) fn flow_row(
    current: Option<&str>,
    pending: Option<&str>,
    project: Option<SharedString>,
    on_pick: OnPick,
    on_default_changed: Option<default_team::OnChanged>,
    cx: &App,
) -> MenuItem {
    let (choices, root) = listed(cx);
    let shown = row_detail(&choices, current, pending, project.as_ref());
    let mut submenu = flow_items(current, pending, project, on_pick, cx);
    submenu.extend(default_team_items(current, root, on_default_changed, cx));
    let row = MenuItem::new("Flow").icon(IconName::Workflow).submenu_width(default_team::MENU_W).submenu(submenu);
    match shown {
        Some(name) => row.detail(name),
        None => row,
    }
}

/// Resolve `picked` (either `BUILTIN_ID`, a `project:<slug>` / user id, or
/// a `.dove/flows` internal UUID as passed by `TaskView`) into the canonical
/// id + display name if it is runnable and not already the active default.
fn promotable_default(
    picked: Option<&str>,
    active_id: &dove_flow::FlowId,
    own: &[LibraryFlow],
    flows: &[LibraryFlow],
    root: Option<&Path>,
) -> Option<(dove_flow::FlowId, String)> {
    let picked_id = picked?;
    let canonical = if picked_id == OFF_ID {
        dove_flow::FlowId::new(OFF_ID)
    } else if picked_id == BUILTIN_ID {
        dove_flow::FlowId::new(BUILTIN_ID)
    } else {
        let saved = own
            .iter()
            .chain(flows)
            .find(|saved| saved.id.as_str() == picked_id)
            .or_else(|| own.iter().chain(flows).find(|saved| saved.flow.as_ref().is_some_and(|flow| flow.id.as_str() == picked_id)))?;
        if default_team::library_refusal(saved).is_some() {
            return None;
        }
        saved.id.clone()
    };
    if canonical == *active_id {
        return None;
    }
    let name = default_team::resolve_name(&canonical, own, flows, root);
    Some((canonical, name))
}

/// Menu rows appended under the per-task flow choices to switch the default
/// flow (for this project or all projects) or jump to **Agents › Flows**.
pub(super) fn default_team_items(
    picked: Option<&str>,
    root: Option<PathBuf>,
    on_changed: Option<default_team::OnChanged>,
    cx: &App,
) -> Vec<MenuItem> {
    let mut items = vec![MenuItem::separator()];
    let (index, own, flows) = default_team::library_snapshot(root.as_deref(), cx);
    let key = root.as_deref().map(dove_flow::store::project_key);
    let active_id = index.effective_for(key.as_deref());
    let active_name = default_team::resolve_name(&active_id, &own, &flows, root.as_deref());
    let global_name = default_team::resolve_name(&index.effective_default(), &own, &flows, root.as_deref());

    // When a specific runnable flow is picked in the composer or running in a
    // task and differs from the current project default, offer one-click promotion.
    if let Some((promote_id, name)) = promotable_default(picked, &active_id, &own, &flows, root.as_deref()) {
        let label = default_team::use_as_default(root.is_some());
        let root_for_promote = root.clone();
        let on_changed = on_changed.clone();
        items.push(MenuItem::new(label).icon(IconName::Workflow).detail(default_team::short_name(&name)).on_select(move |window, cx| {
            if default_team::set_project_default(root_for_promote.as_deref(), &promote_id, window, cx)
                && let Some(cb) = &on_changed
            {
                cb(window, cx);
            }
        }));
    }

    if root.is_some() {
        items.push(
            MenuItem::new(default_team::DEFAULT_HERE).detail(active_name).submenu_width(320.).submenu(default_team::project_menu_items(
                root.clone(),
                on_changed.clone(),
                cx,
            )),
        );
    }
    items.push(
        MenuItem::new(default_team::DEFAULT_ALL)
            .detail(global_name)
            .submenu_width(320.)
            .submenu(default_team::global_menu_items(on_changed, cx)),
    );
    items.push(MenuItem::separator());
    items.push(MenuItem::new("Edit flows").on_select(crate::pages::flows::open));
    items
}

/// One row of the flow menu, before it is a [`MenuItem`].
#[derive(Debug, PartialEq, Eq)]
struct Row {
    /// The flow picking it runs; `None`: the project's.
    id: Option<Arc<str>>,
    name: String,
    /// The flow the project runs, why a chat can't run this one, or
    /// `"after this turn"` while a switch waits for the turn to end.
    detail: Option<String>,
    checked: bool,
    refused: bool,
}

/// The menu's rows, `current` checked (`None`: the project's flow) and
/// `pending` marked `"after this turn"` when it differs from `current`.
/// With `project`, the name of the flow the project runs (what the chip says
/// while nothing is picked), "The default flow" comes first and names it.
fn rows(choices: Vec<Choice>, current: Option<&str>, pending: Option<&str>, project: Option<SharedString>) -> Vec<Row> {
    let project = project.map(|runs| Row {
        id: None,
        name: PROJECT.into(),
        detail: Some(runs.to_string()),
        checked: current.is_none(),
        refused: false,
    });
    let saved = choices.into_iter().map(|choice| {
        let checked = current.is_some_and(|id| choice.matches(id));
        let queued = !checked && pending.is_some_and(|id| choice.matches(id));
        let detail = choice
            .refused
            .clone()
            .or_else(|| queued.then(|| "after this turn".into()))
            .or_else(|| (&*choice.id == OFF_ID).then(|| "single agent".into()));
        Row { checked, refused: choice.refused.is_some(), detail, id: Some(choice.id), name: choice.name }
    });
    project.into_iter().chain(saved).collect()
}

/// The flows to pick from, the one in use checked: the Flow row's
/// submenu, and the menu of the Agents tab's flow chip. `pending` and
/// `project`: as [`flow_row`]'s.
pub(super) fn flow_items(
    current: Option<&str>,
    pending: Option<&str>,
    project: Option<SharedString>,
    on_pick: OnPick,
    cx: &App,
) -> Vec<MenuItem> {
    let (choices, root) = listed(cx);
    let mut items = Vec::with_capacity(choices.len() + 2);
    for row in rows(choices, current, pending, project) {
        let pick = on_pick.clone();
        let mut item = MenuItem::new(row.name).check_icon(row.checked);
        if let Some(detail) = row.detail {
            item = item.detail(detail);
        }
        match row.id {
            None => {
                items.push(item.on_select(move |window, cx| pick(None, window, cx)));
                items.push(MenuItem::separator());
            }
            Some(_) if row.refused => items.push(item.disabled(true)),
            Some(id) => {
                let root = root.clone();
                items.push(item.on_select(move |window, cx| pick(Some(choice_of(&id, root.as_deref())), window, cx)));
            }
        }
    }
    items
}

/// Whether a task started in `cwd` with `picked` will run with flow turned off.
pub(super) fn is_flow_off(picked: Option<&FlowChoice>, cwd: &Path, cx: &App) -> bool {
    match picked {
        Some(choice) => id_of(choice).as_deref() == Some(OFF_ID),
        None => FlowLibrary::global(cx).and_then(|library| library.read(cx).resolved(cwd).cloned()).is_some_and(|id| id.as_str() == OFF_ID),
    }
}

/// The name of the flow a task started in `cwd` runs: the picked one, else
/// the one the project resolves to (its mapping, else the default), else
/// the built-in "Default team".
pub(super) fn flow_name(picked: Option<&FlowChoice>, cwd: &Path, cx: &App) -> SharedString {
    let library = FlowLibrary::global(cx);
    let library = library.as_ref().map(|library| library.read(cx));
    let id = match picked {
        Some(choice) => id_of(choice),
        None => library.and_then(|library| library.resolved(cwd)).map(|id| id.as_str().to_string()),
    };
    let own = library.map_or(&[][..], |library| {
        let by_cwd = library.project_flows(cwd);
        if !by_cwd.is_empty() { by_cwd } else { project_root(cx).as_deref().map_or(&[][..], |root| library.project_flows(root)) }
    });
    let flows = library.map_or(&[][..], |library| library.flows());
    let file_fallback = match picked {
        Some(FlowChoice::File(path)) => dove_flow::project::read(path).ok().map(|flow| flow.name),
        _ => None,
    };
    named_with_disk(id.as_deref(), own, flows, Some(cwd), file_fallback).into()
}

/// What flow `id` is called (`None` or the built-in: "Default team"; a
/// project flow not yet in `own`: read from `cwd` or `file_fallback`; else
/// its id).
fn named_with_disk(
    id: Option<&str>,
    own: &[LibraryFlow],
    library: &[LibraryFlow],
    cwd: Option<&Path>,
    file_fallback: Option<String>,
) -> String {
    match id {
        None => DEFAULT.into(),
        Some(id) if id == OFF_ID => NO_FLOW.into(),
        Some(id) if id == BUILTIN_ID => DEFAULT.into(),
        Some(id) => {
            if let Some(saved) = own.iter().chain(library).find(|saved| saved.id.as_str() == id) {
                return saved.name.clone();
            }
            if let Some(name) = file_fallback.filter(|name| !name.trim().is_empty()) {
                return name;
            }
            if let Some(root) = cwd {
                let flow_id = dove_flow::model::FlowId::new(id);
                if let Some(path) = dove_flow::project::mapped_file(root, &flow_id).or_else(|| dove_flow::project::find(root, &flow_id))
                    && let Ok(flow) = dove_flow::project::read(&path)
                    && !flow.name.trim().is_empty()
                {
                    return flow.name;
                }
            }
            id.to_string()
        }
    }
}

/// What flow `id` is called (`None` or the built-in: "Default team"; a
/// flow no longer listed: its id).
#[cfg(test)]
fn named(id: Option<&str>, own: &[LibraryFlow], library: &[LibraryFlow]) -> String {
    named_with_disk(id, own, library, None, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    fn saved(id: &str, name: &str, chat: bool, errors: usize, opens: bool) -> LibraryFlow {
        let file = include_str!("../../../../dove-flow/tests/fixtures/research-build.dove-flow");
        let flow = opens.then(|| Arc::new(dove_flow::parse(file).unwrap()));
        LibraryFlow { id: dove_flow::model::FlowId::new(id), name: name.into(), errors, flow, chat }
    }

    /// The default comes first; each flow a chat can't run says why, and
    /// a pick runs the built-in or the saved flow by its id.
    #[test]
    fn flows_a_chat_cannot_run_say_why() {
        let library = [
            saved("review", "Review first", true, 0, true),
            saved("nightly", "Nightly", false, 0, true),
            saved("broken", "Broken", true, 2, true),
            saved("gone", "Gone", true, 1, false),
        ];
        let choices = choices(&library, &[]);
        let got: Vec<(&str, Option<&str>)> = choices.iter().map(|choice| (&*choice.id, choice.refused.as_deref())).collect();
        assert_eq!(
            got,
            [
                (OFF_ID, None),
                (BUILTIN_ID, None),
                ("review", None),
                ("nightly", Some("no On prompt")),
                ("broken", Some("2 problems")),
                ("gone", Some("couldn't open"))
            ]
        );
        assert_eq!(choice_of(OFF_ID, None), FlowChoice::Off);
        assert_eq!(id_of(&FlowChoice::Off).as_deref(), Some(OFF_ID));
        assert_eq!(choice_of(BUILTIN_ID, None), FlowChoice::Builtin);
        assert_eq!(choice_of("review", None), FlowChoice::Saved("review".into()));
    }

    /// The project's own flows come before the user's, and a pick runs the
    /// project's file.
    #[test]
    fn project_flows_run_their_file() {
        let own = [saved("project:triage", "Triage new issues", true, 0, true)];
        let library = [saved("review", "Review first", true, 0, true)];
        let ids: Vec<String> = choices(&library, &own).iter().map(|choice| choice.id.to_string()).collect();
        assert_eq!(ids, [OFF_ID, BUILTIN_ID, "project:triage", "review"]);
        let root = Path::new("work");
        let choice = choice_of("project:triage", Some(root));
        assert_eq!(choice, FlowChoice::File(root.join(".dove").join("flows").join("triage.json")));
        assert_eq!(id_of(&choice).as_deref(), Some("project:triage"));
        assert_eq!(named(Some("project:triage"), &own, &library), "Triage new issues");
    }

    /// The chip names the built-in "Default team", "No flow", a saved flow by
    /// its name, and one deleted since by its id rather than as the default.
    #[test]
    fn chip_names_the_flow() {
        let library = [saved("review", "Review first", true, 0, true)];
        assert_eq!(named(None, &[], &library), DEFAULT);
        assert_eq!(named(Some(OFF_ID), &[], &library), NO_FLOW);
        assert_eq!(named(Some(BUILTIN_ID), &[], &library), DEFAULT);
        assert_eq!(named(Some("review"), &[], &library), "Review first");
        assert_eq!(named(Some("gone"), &[], &library), "gone");
    }

    /// Nothing picked, the chip names the flow the project runs, and the
    /// menu's checked row, "The default flow", names the same; once one
    /// is picked, its row is the only one checked.
    #[test]
    fn the_chip_and_its_menu_agree() {
        let library = [saved("review", "Review first", true, 0, true)];
        let chip = named(None, &[], &library);
        let checked = |current: Option<&str>| -> Vec<(String, Option<String>)> {
            rows(choices(&library, &[]), current, None, Some(chip.clone().into()))
                .into_iter()
                .filter(|row| row.checked)
                .map(|row| (row.name, row.detail))
                .collect()
        };
        assert_eq!(checked(None), [(PROJECT.to_string(), Some(DEFAULT.to_string()))]);
        assert_eq!(checked(Some(OFF_ID)), [(NO_FLOW.to_string(), Some("single agent".to_string()))]);
        assert_eq!(checked(Some(BUILTIN_ID)), [(DEFAULT.to_string(), None)]);
        assert_eq!(checked(Some("review")), [("Review first".to_string(), None)]);
        // A task's own box lists no project row.
        assert!(rows(choices(&library, &[]), None, None, None).iter().all(|row| row.id.is_some() && !row.checked));
    }

    /// When a project flow isn't yet cached in `own` (for example right after
    /// switching projects), its name is read from the project's `.dove/flows`
    /// file rather than falling back to the raw `project:<slug>` id.
    #[test]
    fn project_flow_chip_reads_name_from_disk_before_library_refreshes() {
        let uniq = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
        let root = std::env::temp_dir().join(format!("dove-flow-pick-{}-{uniq}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let mut flow = dove_flow::default_flow(&[], false);
        flow.name = "Planner fan-out".into();
        let path = dove_flow::project::create(&root, &flow).unwrap();
        let id = dove_flow::project::reference(&path);
        assert_eq!(named_with_disk(Some(id.as_str()), &[], &[], Some(&root), None), "Planner fan-out");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A flow switch queued during a turn shows `Current → Next` on the Flow
    /// row and marks the queued target with `"after this turn"` in the submenu,
    /// while keeping the currently running flow checked. Project flows match
    /// both their `project:<slug>` reference and their file's internal UUID.
    #[test]
    fn pending_flow_shows_transition_on_row_and_after_this_turn_in_menu() {
        let own = [saved("project:triage", "Triage new issues", true, 0, true)];
        let project_uuid = own[0].flow.as_ref().unwrap().id.as_str().to_string();
        let library = [saved("review", "Review first", true, 0, true)];
        let list = choices(&library, &own);

        assert_eq!(row_detail(&list, Some(BUILTIN_ID), Some("review"), None), Some("Default team → Review first".into()));
        assert_eq!(row_detail(&list, Some(BUILTIN_ID), Some(OFF_ID), None), Some("Default team → No flow".into()));
        assert_eq!(row_detail(&list, Some(OFF_ID), Some(BUILTIN_ID), None), Some("No flow → Default team".into()));
        assert_eq!(row_detail(&list, Some(OFF_ID), None, None), Some("No flow".into()));
        assert_eq!(row_detail(&list, Some(BUILTIN_ID), Some(BUILTIN_ID), None), Some("Default team".into()));
        assert_eq!(row_detail(&list, Some(&project_uuid), Some("project:triage"), None), Some("Triage new issues".into()));
        assert_eq!(row_detail(&list, Some(&project_uuid), Some("review"), None), Some("Triage new issues → Review first".into()));

        let menu = rows(list, Some(BUILTIN_ID), Some("review"), None);
        let summary: Vec<(&str, bool, Option<&str>)> =
            menu.iter().map(|row| (row.name.as_str(), row.checked, row.detail.as_deref())).collect();
        assert_eq!(
            summary,
            [
                ("No flow", false, Some("single agent")),
                ("Default team", true, None),
                ("Triage new issues", false, None),
                ("Review first", false, Some("after this turn")),
            ]
        );

        let pending_off = rows(choices(&library, &own), Some(BUILTIN_ID), Some(OFF_ID), None);
        assert_eq!(pending_off[0].detail.as_deref(), Some("after this turn"), "pending No flow replaces 'single agent'");
    }

    #[test]
    fn promotable_default_matches_project_flows_by_reference_and_internal_uuid() {
        let own = [saved("project:triage", "Triage new issues", true, 0, true), saved("project:nightly", "Nightly", false, 0, true)];
        let project_uuid = own[0].flow.as_ref().unwrap().id.as_str().to_string();
        let flows = [saved("review", "Review first", true, 0, true)];
        let builtin = dove_flow::FlowId::new(BUILTIN_ID);
        let off = dove_flow::FlowId::new(OFF_ID);
        let project_ref = dove_flow::FlowId::new("project:triage");

        // NewTask passes `project:triage`; TaskView passes the file's internal UUID.
        assert_eq!(
            promotable_default(Some("project:triage"), &builtin, &own, &flows, None),
            Some((project_ref.clone(), "Triage new issues".into()))
        );
        assert_eq!(
            promotable_default(Some(&project_uuid), &builtin, &own, &flows, None),
            Some((project_ref.clone(), "Triage new issues".into()))
        );
        // Once active as project:triage, neither the ref nor the raw UUID offers promotion.
        assert_eq!(promotable_default(Some("project:triage"), &project_ref, &own, &flows, None), None);
        assert_eq!(promotable_default(Some(&project_uuid), &project_ref, &own, &flows, None), None);
        // Non-chat flows are refused, while No flow, built-in and user flows work.
        assert_eq!(promotable_default(Some("project:nightly"), &builtin, &own, &flows, None), None);
        assert_eq!(promotable_default(Some(OFF_ID), &builtin, &own, &flows, None), Some((off.clone(), NO_FLOW.into())));
        assert_eq!(promotable_default(Some(OFF_ID), &off, &own, &flows, None), None);
        assert_eq!(promotable_default(Some(BUILTIN_ID), &project_ref, &own, &flows, None), Some((builtin.clone(), DEFAULT.into())));
        assert_eq!(
            promotable_default(Some("review"), &builtin, &own, &flows, None),
            Some((dove_flow::FlowId::new("review"), "Review first".into()))
        );
    }
}
