//! Settings › Agents (frame "Dove IDE · Settings · Agents"): what agents may
//! do without asking, by kind of action (the agent runtime asks, allows or
//! refuses each call by it: `dove_agent::permissions`), the commands that
//! never ask, the team (each role's model and what it is told, roles of
//! your own), context and how many tasks work at once, when to tell you,
//! then guards and the desktop dock (flows are Agents › Flows). The runtime's
//! settings are written to its config at once (`crate::ai::sync_agent_config`).

use gpui_kit::assets::IconName;

use crate::{
    ai::{embedded, ids, refresh_agent_state, ui},
    settings::registry::{Choice, Confirm, Control, Def, Hue, Page, PageDef, Setting},
};

pub const PAGE: PageDef = PageDef {
    id: Page::Agents,
    title: "Agents",
    subtitle: "What agents may do without asking, how many work at once, and when to tell you.",
    icon: IconName::Bot,
    settings: SETTINGS,
};

const SECTION: &str = "What agents may do";

const fn ask(description: &'static str) -> Choice {
    Choice::new(Def::Str("ask"), "Ask").desc(description).icon(IconName::Eye, Hue::Yellow)
}

const fn allow(description: &'static str) -> Choice {
    Choice::new(Def::Str("allow"), "Allow").desc(description).icon(IconName::Check, Hue::Green)
}

const fn never(description: &'static str) -> Choice {
    Choice::new(Def::Str("deny"), "Never").desc(description).icon(IconName::X, Hue::Red)
}

const EDIT: &[Choice] = &[
    ask("The agent waits for you. You see the change first."),
    allow("Edits land without asking. They still wait for you to Keep them."),
    never("The agent can't change files; it tells you what to change."),
];

const RUN: &[Choice] = &[
    ask("The agent waits for you. You see the exact command first."),
    allow("Runs without asking. You can read what ran in the task's history."),
    never("The agent has to find another way, or asks you to run it."),
];

const DELETE_CONFIRM: Confirm = Confirm {
    title: "Let agents delete files without asking?",
    body: "Files an agent deletes with an edit come back with Undo on the task until you Keep its changes. Files a command deletes don't.",
    button: "Allow",
};

const DELETE: &[Choice] = &[
    ask("The agent waits for you. You see what it deletes first."),
    allow("Deletes without asking.").confirm(&DELETE_CONFIRM),
    never("The agent has to find another way, or asks you to delete it."),
];

const INTERNET: &[Choice] = &[
    ask("The agent waits for you. You see the address or the command first."),
    allow("Looks things up and downloads without asking."),
    never("The agent works with what is on this computer."),
];

const PUSH_CONFIRM: Confirm = Confirm {
    title: "Let agents push and publish without asking?",
    body: "Code pushed to a remote, pull requests and published packages are visible to others right away.",
    button: "Allow",
};

const PUSH: &[Choice] = &[
    ask("The agent waits for you. You see what it pushes or publishes first."),
    allow("Pushes and publishes without asking.").confirm(&PUSH_CONFIRM),
    never("The agent has to leave pushing and publishing to you."),
];

const COMPACT: &[Choice] = &[
    Choice::new(Def::Str("80"), "At 80%").desc("Earlier: more room for long answers."),
    Choice::new(Def::Str("90"), "At 90%"),
    Choice::new(Def::Str("95"), "At 95%").desc("Later: more of the conversation stays word for word."),
    Choice::new(Def::Str("off"), "Never").desc("A task stops when its context is full."),
];

const TEAM: &str = "The team";
const CONTEXT: &str = "Context";

/// Whether the user has roles of their own to list.
fn has_custom_roles(cx: &gpui_kit::App) -> bool {
    ui::has_custom_roles(cx)
}

/// Whether dove draws a desktop dock here.
fn dock_supported(_: &gpui_kit::App) -> bool {
    crate::desktop_dock::platform::supported()
}

/// Registry id for the desktop dock's user preferences (without monitor geometry).
pub const DOCK_SETTINGS_ID: &str = "desktop_dock.settings";

fn never_shown(_: &gpui_kit::App) -> bool {
    false
}

pub const SETTINGS: &[Setting] = &[
    Setting::new("agents.allow.header", Page::Agents, SECTION, "New tasks start in", Def::Null, Control::Header(ui::permissions_header))
        .words("always allow ask new tasks permission"),
    Setting::new(ids::ALLOW_EDIT, Page::Agents, SECTION, "Edit files", Def::Str("allow"), Control::Select(EDIT))
        .desc("Changes still wait for you to Keep them.")
        .words("permissions approve ask allow write")
        .icon(IconName::Pencil)
        .project()
        .on_change(refresh_agent_state),
    Setting::new(ids::ALLOW_RUN, Page::Agents, SECTION, "Run commands", Def::Str("ask"), Control::Select(RUN))
        .desc("Commands below never ask.")
        .words("permissions approve terminal shell bash")
        .icon(IconName::SquareTerminal)
        .project()
        .on_change(refresh_agent_state),
    Setting::new(ids::ALLOW_DELETE, Page::Agents, SECTION, "Delete files", Def::Str("ask"), Control::Select(DELETE))
        .words("permissions approve remove rm")
        .icon(IconName::Trash)
        .project()
        .on_change(refresh_agent_state),
    Setting::new(ids::ALLOW_INTERNET, Page::Agents, SECTION, "Use the internet", Def::Str("ask"), Control::Select(INTERNET))
        .desc("Look things up, download packages.")
        .words("permissions web network download install")
        .icon(IconName::Globe)
        .project()
        .on_change(refresh_agent_state),
    Setting::new(ids::ALLOW_PUSH, Page::Agents, SECTION, "Push or publish", Def::Str("ask"), Control::Select(PUSH))
        .desc("Git pushes, pull requests and publishing packages.")
        .words("permissions git push publish release pr")
        .icon(IconName::ArrowUp)
        .project()
        .on_change(refresh_agent_state),
    Setting::new(
        "agents.allow.note",
        Page::Agents,
        SECTION,
        "",
        Def::Null,
        Control::Note("Always allow in a task's chat skips Ask for that task only, and keeps a record of what ran."),
    ),
    Setting::new(
        "agents.rules.header",
        Page::Agents,
        "Commands that never ask",
        "Commands that never ask",
        Def::Null,
        Control::Header(rules_link),
    )
    .words("permission rules always allow never websites"),
    Setting::new(
        ids::ALLOWED_COMMANDS,
        Page::Agents,
        "Commands that never ask",
        "Allowed commands",
        Def::Strs(&[]),
        Control::Chips { add: "cargo test *" },
    )
    .desc("Exact commands or patterns.")
    .words("allow list whitelist commands patterns")
    .project()
    .adds()
    .on_change(refresh_agent_state),
    Setting::new("agents.team.header", Page::Agents, TEAM, "The team", Def::Null, Control::Header(ui::team_header)),
    Setting::new("agents.team.default_flow", Page::Agents, TEAM, "Default flow", Def::Null, Control::Block(ui::team_default_flow))
        .desc("The flow new tasks start on.")
        .words("default team flow workflow switch use for new tasks agents in this project all projects every project")
        .project(),
    Setting::new("agents.team.lead", Page::Agents, TEAM, "Lead", Def::Null, Control::Block(ui::team_role))
        .words("team roles model plans lead"),
    Setting::new("agents.team.worker", Page::Agents, TEAM, "Worker", Def::Null, Control::Block(ui::team_role))
        .words("team roles model writes code"),
    Setting::new("agents.team.reviewer", Page::Agents, TEAM, "Reviewer", Def::Null, Control::Block(ui::team_role))
        .words("team roles model review checks"),
    Setting::new("agents.team.runner", Page::Agents, TEAM, "Tester", Def::Null, Control::Block(ui::team_role))
        .words("team roles model tests"),
    Setting::new("agents.team.custom", Page::Agents, TEAM, "Roles of your own", Def::Null, Control::Block(ui::team_custom))
        .words("team roles custom agents")
        .when(has_custom_roles),
    Setting::new("agents.team.add", Page::Agents, TEAM, "Add a role", Def::Null, Control::Block(ui::team_add))
        .words("team roles new custom agent"),
    Setting::new(
        "agents.team.hold_review",
        Page::Agents,
        TEAM,
        crate::settings::review_hold::HOLD_REVIEW,
        Def::Null,
        Control::Custom(hold_review),
    )
    .desc("A worker with its own copy of the project waits in Needs you until you merge or discard its change.")
    .words("isolation merge review worktree held changes flock workers"),
    Setting::new(
        "agents.team.note",
        Page::Agents,
        TEAM,
        "",
        Def::Null,
        Control::Note("Want exact control over who does what, in which order, and what each one sees? Build a flow in Agents › Flows."),
    ),
    Setting::new(
        ids::CONTEXT_WARNING,
        Page::Agents,
        CONTEXT,
        "Warn me when context reaches",
        Def::Int(80),
        Control::Number { min: 50., max: 99., step: 5., unit: "%" },
    )
    .words("context full almost warning ring"),
    Setting::new(ids::COMPACT, Page::Agents, CONTEXT, "Compact automatically", Def::Str("90"), Control::Select(COMPACT))
        .desc("Summarises older messages; the plan and decisions are kept.")
        .words("context compaction summarise")
        .on_change(refresh_agent_state),
    Setting::new(
        ids::TASKS_AT_ONCE,
        Page::Agents,
        CONTEXT,
        "Tasks at once",
        Def::Int(5),
        Control::Number { min: 1., max: 20., step: 1., unit: "" },
    )
    .desc("More tasks wait in Working until one finishes.")
    .words("parallel concurrent limit queue"),
    Setting::new(ids::RESUME, Page::Agents, CONTEXT, "Resume interrupted tasks", Def::Bool(false), Control::Toggle)
        .desc("A task cut off when Dove closed goes on by itself when Dove opens again.")
        .words("restart reopen continue crash")
        .legacy("/resume_interrupted_agents"),
    Setting::new(
        "agents.sessions.manage",
        Page::Agents,
        CONTEXT,
        "External sessions & backups",
        Def::Null,
        Control::Custom(sessions_actions),
    )
    .desc("Import from Pi, Claude Code, Codex, or OpenCode, or back up Dove history.")
    .words("import sessions pi claude codex opencode backup export restore migrate"),
    Setting::new("agents.guards", Page::Agents, "", "Guards", Def::Null, Control::Block(embedded::guards))
        .words("guards conflicts teammates protect files pause continue nudge timeout"),
    Setting::new("agents.dock", Page::Agents, "", "Desktop dock", Def::Null, Control::Block(embedded::dock))
        .words("desktop dock notifications toasts")
        .when(dock_supported),
    Setting::new(DOCK_SETTINGS_ID, Page::Agents, "", "Desktop dock preferences", Def::Null, Control::Note(""))
        .legacy("/desktop_dock")
        .when(never_shown),
    Setting::new(ids::APPROVAL_MODE, Page::Agents, SECTION, "Default approval mode", Def::Str("yolo"), Control::Note(""))
        .on_change(refresh_agent_state)
        .when(never_shown),
    Setting::new(ids::ISOLATION_MERGE, Page::Agents, TEAM, "Isolated agent merge mode", Def::Str("patch"), Control::Note(""))
        .when(never_shown),
    Setting::new(ids::ROLES, Page::Agents, TEAM, "Role model selectors", Def::Null, Control::Note(""))
        .on_change(refresh_agent_state)
        .when(never_shown),
];

/// Flock's `isolation.merge` setting, kept in the agents' `config.json`.
fn hold_review(_: &crate::settings::store::RowCx, _: &mut gpui_kit::Window, cx: &mut gpui_kit::App) -> gpui_kit::AnyElement {
    use crate::settings::review_hold::{holding_for_review, save_hold_review};
    use gpui_kit::IntoElement as _;
    let t = crate::theme::tokens(cx);
    crate::kit::toggle("agents.team.hold_review", holding_for_review(), &t, |on, window, cx| {
        save_hold_review(on, window, cx);
        cx.refresh_windows();
    })
    .into_any_element()
}

/// "Import…" and "Backup…" buttons in Settings › Agents.
fn sessions_actions(_: &crate::settings::store::RowCx, _: &mut gpui_kit::Window, cx: &mut gpui_kit::App) -> gpui_kit::AnyElement {
    use gpui_kit::component::h_flex;
    use gpui_kit::*;
    let t = crate::theme::tokens(cx);
    let btn = |id: &'static str, label: &'static str, action: Box<dyn gpui_kit::Action>| {
        div()
            .id(id)
            .px(px(10.))
            .py(px(4.))
            .rounded(px(6.))
            .border_1()
            .border_color(t.surface_step(0.133))
            .bg(t.surface_step(0.047))
            .hover(|this| this.bg(t.surface_active))
            .cursor_pointer()
            .text_size(px(12.))
            .text_color(t.text)
            .on_click(move |_, window, cx| window.dispatch_action(action.boxed_clone(), cx))
            .child(label)
    };
    h_flex()
        .gap(px(6.))
        .child(btn("settings-sessions-import", "Import…", Box::new(crate::actions::ImportSessions)))
        .child(btn("settings-sessions-backup", "Backup…", Box::new(crate::actions::BackupSessions)))
        .into_any_element()
}

/// "Commands that never ask", and the way to every rule: "All permission
/// rules ›".
fn rules_link(_: &crate::settings::store::RowCx, _: &mut gpui_kit::Window, cx: &mut gpui_kit::App) -> gpui_kit::AnyElement {
    use gpui_kit::component::{Icon, h_flex};
    use gpui_kit::*;
    let t = crate::theme::tokens(cx);
    h_flex()
        .w_full()
        .gap(px(8.))
        .px(px(4.))
        .child(
            div()
                .text_size(px(12.5))
                .line_height(px(15.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.text_secondary)
                .child("Commands that never ask"),
        )
        .child(div().flex_1())
        .child(
            h_flex()
                .id("agents-all-rules")
                .gap(px(4.))
                .cursor_pointer()
                .child(Icon::new(IconName::ChevronRight).size(px(12.)).text_color(t.blue))
                .child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.blue).child("All permission rules"))
                .on_click(|_, _, cx| {
                    crate::pages::settings::rules::open_here(cx);
                }),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_permission_offers_ask_allow_and_never() {
        for choices in [EDIT, RUN, DELETE, INTERNET, PUSH] {
            let values: Vec<_> = choices.iter().map(|choice| choice.value).collect();
            assert_eq!(values, [Def::Str("ask"), Def::Str("allow"), Def::Str("deny")]);
        }
        assert!(DELETE[1].confirm.is_some(), "deleting without asking needs a second click");
        assert!(PUSH[1].confirm.is_some(), "pushing without asking needs a second click");
    }
}
