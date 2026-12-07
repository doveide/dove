//! Choosing the saved flow one task runs on, rather than the one the
//! project resolves to (Settings › Models & roles): the "Flow" row of the
//! "+" menu, in the new-task box (the task starts on it) and in a task's
//! chat box (`AgentSession::set_flow`: it runs on it from its next prompt).
//! Its submenu lists the default flow and the user's saved flows
//! ([`FlowLibrary`]), the one in use checked; a flow a chat can't run is
//! shown greyed with why.

use std::{rc::Rc, sync::Arc};

use dove_agents::FlowChoice;
use dove_flow::BUILTIN_ID;
use gpui_kit::assets::IconName;
use gpui_kit::*;

use crate::{
    flow_triggers::{FlowLibrary, LibraryFlow},
    kit::MenuItem,
};

/// The built-in flow's name in the menu.
const DEFAULT: &str = "Default";
/// The new-task box's row for "whatever the project runs".
const PROJECT: &str = "The project's flow";

/// What picking a row does: `None` is the project's flow.
pub(super) type OnPick = Rc<dyn Fn(Option<FlowChoice>, &mut Window, &mut App)>;

/// One flow the menu offers.
#[derive(Debug, PartialEq, Eq)]
struct Choice {
    id: Arc<str>,
    name: String,
    /// Why a chat can't run it.
    refused: Option<String>,
}

/// The default flow, then the saved ones as the library lists them.
fn choices(library: &[LibraryFlow]) -> Vec<Choice> {
    let mut out = vec![Choice { id: BUILTIN_ID.into(), name: DEFAULT.into(), refused: None }];
    out.extend(library.iter().map(|saved| Choice { id: saved.id.as_str().into(), name: saved.name.clone(), refused: refusal(saved) }));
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

/// The choice that runs flow `id`.
fn choice_of(id: &str) -> FlowChoice {
    if id == BUILTIN_ID { FlowChoice::Builtin } else { FlowChoice::Saved(id.into()) }
}

/// The flow id `choice` runs, for the menu's check (`None`: a file or a
/// Test run, which the menu doesn't list).
pub(super) fn id_of(choice: &FlowChoice) -> Option<&str> {
    match choice {
        FlowChoice::Builtin => Some(BUILTIN_ID),
        FlowChoice::Saved(id) => Some(id),
        FlowChoice::File(_) | FlowChoice::TestRun { .. } => None,
    }
}

/// The "Flow" row and its submenu. `current` is the flow in use (`None`:
/// the project's, or not known yet); `project` adds the project's flow as
/// the first choice (the new-task box, where nothing runs yet).
pub(super) fn flow_row(current: Option<&str>, project: bool, on_pick: OnPick, cx: &App) -> MenuItem {
    let library = FlowLibrary::global(cx);
    let choices = choices(library.as_ref().map_or(&[][..], |library| library.read(cx).flows()));
    let shown = match current {
        Some(id) => choices.iter().find(|choice| &*choice.id == id).map(|choice| choice.name.clone()),
        None => project.then(|| PROJECT.to_string()),
    };
    let mut items = Vec::with_capacity(choices.len() + 2);
    if project {
        let pick = on_pick.clone();
        items.push(MenuItem::new(PROJECT).check_icon(current.is_none()).on_select(move |window, cx| pick(None, window, cx)));
        items.push(MenuItem::separator());
    }
    items.extend(choices.into_iter().map(|choice| {
        let pick = on_pick.clone();
        let id = choice.id.clone();
        let row = MenuItem::new(choice.name).check_icon(current == Some(&*choice.id));
        match choice.refused {
            Some(why) => row.detail(why).disabled(true),
            None => row.on_select(move |window, cx| pick(Some(choice_of(&id)), window, cx)),
        }
    }));
    let row = MenuItem::new("Flow").icon(IconName::Workflow).submenu(items);
    match shown {
        Some(name) => row.detail(name),
        None => row,
    }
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
        let choices = choices(&library);
        let got: Vec<(&str, Option<&str>)> = choices.iter().map(|choice| (&*choice.id, choice.refused.as_deref())).collect();
        assert_eq!(
            got,
            [(BUILTIN_ID, None), ("review", None), ("nightly", Some("no On prompt")), ("broken", Some("2 problems")), ("gone", Some("couldn't open"))]
        );
        assert_eq!(choice_of(BUILTIN_ID), FlowChoice::Builtin);
        assert_eq!(choice_of("review"), FlowChoice::Saved("review".into()));
    }
}
