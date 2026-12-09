//! Keyboard help over the window:
//!
//! - Ctrl / (frame "Keyboard · Ctrl / shows the keys for where you are"):
//!   the keys for the area you are in, and those that work everywhere, read
//!   from the keymap (a key changed in Settings › Keyboard shortcuts shows
//!   as changed). Type to find one; Enter or a click runs it.
//! - Ctrl Shift N (sheet "Keyboard only, and screen readers", "Jump to what
//!   needs you"): every request waiting on you; Enter goes there, Alt A
//!   allows it.

use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    input::{Escape, Input, InputEvent, InputState, MoveDown, MoveUp},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    actions,
    agents::AgentSession,
    kit::{self, Control as _, Role},
    panes::agents_panel,
    tasks,
    theme::{Tokens, tokens, with_alpha},
};

/// Where Ctrl / was pressed: the keys it lists first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Editor,
    Terminal,
    Files,
    AgentsPanel,
    Board,
    Changes,
    Run,
    Elsewhere,
}

impl Place {
    /// The panel's title: "Keys for the editor".
    pub fn title(self) -> &'static str {
        match self {
            Place::Editor => "Keys for the editor",
            Place::Terminal => "Keys for the terminal",
            Place::Files => "Keys for Files",
            Place::AgentsPanel => "Keys for the agents panel",
            Place::Board => "Keys for the Agents board",
            Place::Changes => "Keys for Changes",
            Place::Run => "Keys for Run",
            Place::Elsewhere => "Keys for Dove",
        }
    }
}

type Make = fn() -> Box<dyn Action>;

/// A group of keys: its title and its rows (what each does, its action).
struct GroupSpec {
    title: &'static str,
    rows: Vec<(&'static str, Make)>,
}

/// The groups of the left column (`place`'s own, then answering agents)
/// and of the right one (moving around, showing and hiding).
fn groups(place: Place) -> [Vec<GroupSpec>; 2] {
    let here = match place {
        Place::Editor => GroupSpec {
            title: "In the editor",
            rows: vec![
                ("Change these lines with AI", || Box::new(crate::panes::file::ChangeLines)),
                ("Quick fix", || Box::new(actions::QuickFix)),
                ("Go to definition", || Box::new(gpui_kit::component::input::GoToDefinition)),
                ("Rename everywhere", || Box::new(actions::RenameSymbol)),
                ("Find / replace in file", || Box::new(gpui_kit::component::input::Search)),
                ("Keep an agent's change", || Box::new(actions::KeepChanges)),
                ("Comment or uncomment lines", || Box::new(crate::panes::file::ToggleLineComment)),
            ],
        },
        Place::Terminal => GroupSpec {
            title: "In the terminal",
            rows: vec![
                ("New terminal", || Box::new(actions::NewTerminal)),
                ("Show or hide the terminal", || Box::new(actions::ToggleTerminalDock)),
                ("Terminal full height", || Box::new(actions::MaximizeBottomPanel)),
            ],
        },
        Place::Files => GroupSpec {
            title: "In Files",
            rows: vec![
                ("Reveal the file in front", || Box::new(actions::RevealInFiles)),
                ("Copy its path", || Box::new(actions::CopyPath)),
            ],
        },
        Place::AgentsPanel | Place::Board => GroupSpec {
            title: if place == Place::Board { "On the board" } else { "In the agents panel" },
            rows: vec![
                ("New task", || Box::new(actions::NewTask)),
                ("Open the chosen task", || Box::new(actions::OpenSelectedTask)),
                ("Allow what the chosen card asks", || Box::new(actions::AllowSelectedRequest)),
            ],
        },
        Place::Changes => GroupSpec {
            title: "In Changes",
            rows: vec![("Commit", || Box::new(actions::CommitStaged)), ("New branch", || Box::new(actions::NewBranch))],
        },
        Place::Run => GroupSpec {
            title: "In Run",
            rows: vec![
                ("Run", || Box::new(actions::RunProject)),
                ("Run the tests", || Box::new(actions::TestProject)),
                ("Run the failed tests again", || Box::new(actions::RerunFailedTests)),
                ("Check the project", || Box::new(actions::CheckProject)),
            ],
        },
        Place::Elsewhere => GroupSpec { title: "Here", rows: vec![("Settings", || Box::new(actions::OpenSettings))] },
    };
    let answer = GroupSpec {
        title: "Answer agents",
        rows: vec![
            ("Allow once", || Box::new(actions::AllowRequest)),
            ("Deny", || Box::new(actions::DenyRequest)),
            ("Allow for this task", || Box::new(actions::AlwaysAllowRequest)),
            ("Open what needs you", || Box::new(actions::JumpToNeedsYou)),
        ],
    };
    let move_around = GroupSpec {
        title: "Move around",
        rows: vec![
            ("Next area", || Box::new(actions::NextArea)),
            ("Previous area", || Box::new(actions::PreviousArea)),
            ("Code, Agents, Changes, Run", || Box::new(actions::ShowCodeView)),
            ("Find a file", || Box::new(actions::FileFinder)),
            ("Anything: files, commands, AI", || Box::new(actions::CommandPalette)),
        ],
    };
    let show = GroupSpec {
        title: "Show or hide",
        rows: vec![
            ("Files", || Box::new(actions::ToggleSidebar)),
            ("Agents panel", || Box::new(actions::ToggleAgentsPanel)),
            ("Terminal", || Box::new(actions::ToggleBottomPanel)),
            ("These keys", || Box::new(actions::ShowKeys)),
        ],
    };
    [vec![here, answer], vec![move_around, show]]
}

/// The four views' row shows its keys as one range: "Ctrl 1" → "Ctrl 1-4".
fn as_range(keys: &str) -> String {
    match keys.strip_suffix('1') {
        Some(head) if head.is_empty() || head.ends_with(' ') => format!("{head}1-4"),
        _ => keys.to_string(),
    }
}

/// Whether a row (what it does, its keys) answers `query`: every word of
/// it is in the one or the other, case aside.
fn matches(query: &str, label: &str, keys: &str) -> bool {
    let haystack = format!("{} {}", label.to_lowercase(), keys.to_lowercase());
    query.split_whitespace().all(|word| haystack.contains(&word.to_lowercase()))
}

/// One shown row.
struct Row {
    label: SharedString,
    keys: SharedString,
    make: Make,
}

/// The rows of a group, by column.
struct Group {
    title: &'static str,
    rows: Vec<Row>,
}

pub struct KeysOverlay {
    open: bool,
    place: Place,
    input: Entity<InputState>,
    /// Both columns' groups with every row that has keys.
    columns: [Vec<Group>; 2],
    selected: usize,
    restore_focus: Option<FocusHandle>,
    _subscription: Subscription,
}

impl KeysOverlay {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Type to find a key"));
        let subscription = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::Change => {
                this.selected = 0;
                cx.notify();
            }
            InputEvent::PressEnter { .. } => this.run_selected(window, cx),
            _ => {}
        });
        Self {
            open: false,
            place: Place::Elsewhere,
            input,
            columns: [Vec::new(), Vec::new()],
            selected: 0,
            restore_focus: None,
            _subscription: subscription,
        }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Open on the keys for `place`, or close when open on them already.
    pub fn toggle(&mut self, place: Place, window: &mut Window, cx: &mut Context<Self>) {
        if self.open {
            self.close(window, cx);
            return;
        }
        self.columns = groups(place).map(|column| {
            column
                .into_iter()
                .map(|group| Group {
                    title: group.title,
                    rows: group
                        .rows
                        .into_iter()
                        .filter_map(|(label, make)| {
                            // A Ctrl K chord (the line comment's) too.
                            let keys = crate::palette::keys_for(make().as_ref(), cx)?;
                            let keys = if label.starts_with("Code, Agents") { as_range(&keys) } else { keys.to_string() };
                            Some(Row { label: label.into(), keys: keys.into(), make })
                        })
                        .collect(),
                })
                .filter(|group| !group.rows.is_empty())
                .collect()
        });
        self.place = place;
        self.open = true;
        self.selected = 0;
        self.restore_focus = window.focused(cx);
        self.input.update(cx, |input, cx| input.set_value("", window, cx));
        self.input.read(cx).focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !std::mem::replace(&mut self.open, false) {
            return;
        }
        if let Some(focus) = self.restore_focus.take() {
            focus.focus(window, cx);
        }
        cx.notify();
    }

    /// The rows the query leaves, column by column, with each one's place
    /// in the order Up and Down walk.
    fn shown(&self, cx: &App) -> [Vec<(&'static str, Vec<&Row>)>; 2] {
        let query = self.input.read(cx).value().to_string();
        /// A column's groups with the rows `query` leaves, the empty ones
        /// left out.
        fn column<'a>(groups: &'a [Group], query: &str) -> Vec<(&'static str, Vec<&'a Row>)> {
            groups
                .iter()
                .map(|group| (group.title, group.rows.iter().filter(|row| matches(query, &row.label, &row.keys)).collect::<Vec<_>>()))
                .filter(|(_, rows)| !rows.is_empty())
                .collect()
        }
        [column(&self.columns[0], &query), column(&self.columns[1], &query)]
    }

    fn flat(&self, cx: &App) -> Vec<Make> {
        self.shown(cx).iter().flat_map(|column| column.iter().flat_map(|(_, rows)| rows.iter().map(|row| row.make))).collect()
    }

    fn select_by(&mut self, delta: isize, cx: &mut Context<Self>) {
        let count = self.flat(cx).len() as isize;
        if count > 0 {
            self.selected = (self.selected as isize + delta).rem_euclid(count) as usize;
            cx.notify();
        }
    }

    fn run_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(make) = self.flat(cx).get(self.selected).copied() {
            self.run(make, window, cx);
        }
    }

    /// Close, so the keys reach where you were, then run `make`'s action.
    fn run(&mut self, make: Make, window: &mut Window, cx: &mut Context<Self>) {
        self.close(window, cx);
        window.defer(cx, move |window, cx| window.dispatch_action(make(), cx));
    }
}

/// A key's chips: "Ctrl" and "I" each on its own plate.
fn chips(keys: &SharedString, t: &Tokens) -> Div {
    div().flex().flex_none().items_center().gap(px(3.)).children(keys.split(' ').map(|key| {
        div()
            .flex_none()
            .py(px(1.))
            .px(px(6.))
            .rounded(px(4.))
            .bg(t.veil(0x12))
            .font_family(t.mono_font.clone())
            .text_size(px(10.5))
            .text_color(t.text_muted)
            .child(SharedString::from(key.to_string()))
    }))
}

impl Render for KeysOverlay {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.open {
            return Empty.into_any_element();
        }
        let t = tokens(cx);
        let shown = self.shown(cx);
        let mut index = 0;
        let columns = shown.into_iter().enumerate().map(|(column, groups)| {
            div().flex().flex_col().flex_1().min_w_0().gap(px(16.)).children(groups.into_iter().map(|(title, rows)| {
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(div().pb(px(4.)).child(kit::section_label(title, t.text_muted)))
                    .children(rows.into_iter().map(|row| {
                        let ix = index;
                        index += 1;
                        let on = ix == self.selected;
                        let make = row.make;
                        div()
                            .id(("keys-row", column * 1000 + ix))
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(8.))
                            .h(px(28.))
                            .px(px(10.))
                            .rounded(px(6.))
                            .cursor_pointer()
                            .when(on, |this| this.bg(with_alpha(t.blue, 0x29)))
                            .role(accesskit::Role::ListItem)
                            .aria_label(format!("{}, {}", row.label, row.keys))
                            .aria_selected(on)
                            .when(on, |this| this.aria_active_descendant())
                            .on_mouse_move(cx.listener(move |this, _, _, cx| {
                                if this.selected != ix {
                                    this.selected = ix;
                                    cx.notify();
                                }
                            }))
                            .on_click(cx.listener(move |this, _, window, cx| this.run(make, window, cx)))
                            .child(div().flex_1().min_w_0().truncate().text_size(px(12.5)).text_color(t.text).child(row.label.clone()))
                            .child(chips(&row.keys, &t))
                    }))
            }))
        });
        let columns: Vec<_> = columns.collect();
        let nothing = index == 0;
        let panel = div()
            .id("dove-keys")
            .key_context("DoveKeys")
            .flex()
            .flex_col()
            .w(px(760.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(t.veil(0x1f))
            .rounded(px(14.))
            .shadow(vec![t.drop_shadow(20., 50., 0xc0)])
            .overflow_hidden()
            .occlude()
            .role(accesskit::Role::Dialog)
            .aria_label(self.place.title())
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                cx.stop_propagation();
                this.select_by(-1, cx);
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                cx.stop_propagation();
                this.select_by(1, cx);
            }))
            .on_action(cx.listener(|this, _: &Escape, window, cx| this.close(window, cx)))
            .on_action(cx.listener(|this, _: &actions::ShowKeys, window, cx| this.close(window, cx)))
            .on_mouse_down_out(cx.listener(|this, _, window, cx| this.close(window, cx)))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(10.))
                    .h(px(52.))
                    .pl(px(18.))
                    .pr(px(14.))
                    .border_b_1()
                    .border_color(t.veil(0x0f))
                    .child(Icon::new(IconName::Keyboard).size(px(15.)).text_color(t.text_secondary))
                    .child(div().text_size(px(14.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(self.place.title()))
                    .child(div().text_size(px(12.5)).text_color(t.text_muted).child("and everywhere"))
                    .child(div().flex_1())
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(7.))
                            .w(px(240.))
                            .h(px(32.))
                            .px(px(10.))
                            .rounded(px(7.))
                            .bg(t.input_bg)
                            .border_1()
                            .border_color(t.veil(0x1a))
                            .child(Icon::new(IconName::Search).size(px(14.)).text_color(t.text_faint))
                            .child(div().flex_1().min_w_0().child(Input::new(&self.input).appearance(false).px_0().text_size(px(12.5)))),
                    )
                    .child(
                        div()
                            .id("keys-close")
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(22.))
                            .rounded(px(5.))
                            .cursor_pointer()
                            .hover(|this| this.bg(t.veil(0x0d)))
                            .control(accesskit::Role::Button, "Close", &t)
                            .on_click(cx.listener(|this, _, window, cx| this.close(window, cx)))
                            .child(Icon::new(IconName::X).size(px(16.)).text_color(t.text_muted)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap(px(24.))
                    .pt(px(16.))
                    .pb(px(16.))
                    .px(px(18.))
                    .when(nothing, |this| {
                        this.child(div().py(px(14.)).text_size(px(12.5)).text_color(t.text_muted).child("No key does that. Try other words."))
                    })
                    .children(columns),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(8.))
                    .pt(px(11.))
                    .pb(px(11.))
                    .px(px(18.))
                    .border_t_1()
                    .border_color(t.veil(0x12))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(11.5))
                            .text_color(t.text_muted)
                            .child("Every key can be changed in Settings › Keyboard shortcuts. Using VS Code keys? Pick them there."),
                    )
                    .child(
                        div()
                            .id("keys-open-shortcuts")
                            .flex_none()
                            .text_size(px(12.))
                            .text_color(t.blue)
                            .cursor_pointer()
                            .hover(|this| this.underline())
                            .control(accesskit::Role::Link, "Open shortcuts", &t)
                            .on_click(cx.listener(|this, _, window, cx| this.run(|| Box::new(actions::OpenKeyboardShortcuts), window, cx)))
                            .child("Open shortcuts"),
                    ),
            );
        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .child(panel)
            .into_any_element()
    }
}

/// A request that waits on you, as the jump list shows it.
struct Waiting {
    role: Role,
    label: SharedString,
    task: SharedString,
    session: Entity<AgentSession>,
    request: Arc<str>,
}

fn waiting(cx: &App) -> Vec<Waiting> {
    tasks::tasks(cx)
        .into_iter()
        .filter_map(|task| {
            let request = task.request.clone()?;
            let role = task.agents.iter().find(|agent| agent.activity.as_ref() == "needs you").map_or(Role::Ai, |agent| agent.role);
            Some(Waiting {
                role,
                label: request.paused().unwrap_or_else(|| crate::palette::request_label(role, &request)).into(),
                task: task.title.clone(),
                session: task.session.clone(),
                request: request.id,
            })
        })
        .collect()
}

/// Ctrl Shift N: what needs you, to go to or allow.
pub struct NeedsJump {
    open: bool,
    focus: FocusHandle,
    selected: usize,
    /// The requests as last drawn, each by its task and id: the selection
    /// answers the one it highlights, whatever came or went since.
    drawn: Vec<(EntityId, Arc<str>)>,
    restore_focus: Option<FocusHandle>,
}

impl NeedsJump {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self { open: false, focus: cx.focus_handle(), selected: 0, drawn: Vec::new(), restore_focus: None }
    }

    pub fn toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open {
            self.close(window, cx);
            return;
        }
        self.open = true;
        self.selected = 0;
        self.restore_focus = window.focused(cx);
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !std::mem::replace(&mut self.open, false) {
            return;
        }
        if let Some(focus) = self.restore_focus.take() {
            focus.focus(window, cx);
        }
        cx.notify();
    }

    fn go(&mut self, request: Option<(EntityId, Arc<str>)>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = request.and_then(|request| find(request, cx)) else { return };
        self.close(window, cx);
        agents_panel::show_request(row.session, row.request, window, cx);
    }

    fn allow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.drawn.get(self.selected).cloned().and_then(|request| find(request, cx)) else { return };
        tasks::answer(&row.session, &row.request, tasks::Answer::Allow, cx);
        if waiting(cx).len() <= 1 {
            self.close(window, cx);
        }
        self.selected = 0;
        cx.notify();
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let count = waiting(cx).len();
        match event.keystroke.key.as_str() {
            "escape" => self.close(window, cx),
            "up" if count > 0 => self.selected = (self.selected + count - 1) % count,
            "down" if count > 0 => self.selected = (self.selected + 1) % count,
            "enter" => self.go(self.drawn.get(self.selected).cloned(), window, cx),
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }
}

/// The waiting request `request` (its task and id), while it waits.
fn find((session, request): (EntityId, Arc<str>), cx: &App) -> Option<Waiting> {
    waiting(cx).into_iter().find(|row| row.session.entity_id() == session && row.request == request)
}

impl Render for NeedsJump {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.open {
            return Empty.into_any_element();
        }
        let t = tokens(cx);
        let rows = waiting(cx);
        self.drawn = rows.iter().map(|row| (row.session.entity_id(), row.request.clone())).collect();
        let keys = crate::palette::keys_for(&actions::JumpToNeedsYou, cx);
        let allow_keys = crate::palette::keys_for(&actions::AllowRequest, cx).unwrap_or_else(|| "Alt A".into());
        let hint = |keys: SharedString, label: &'static str| {
            div()
                .flex()
                .items_center()
                .gap(px(5.))
                .child(chips(&keys, &t))
                .child(div().text_size(px(11.)).text_color(t.text_muted).child(label))
        };
        let count = rows.len();
        let panel = kit::popover(&t)
            .id("dove-needs-you")
            .key_context(actions::NEEDS_YOU_CONTEXT)
            .track_focus(&self.focus)
            .w(px(420.))
            .occlude()
            .role(accesskit::Role::Dialog)
            .aria_label(if count == 1 { "1 request needs you".to_string() } else { format!("{count} requests need you") })
            .on_key_down(cx.listener(Self::key_down))
            .on_action(cx.listener(|this, _: &actions::AllowRequest, window, cx| this.allow(window, cx)))
            .on_action(cx.listener(|this, _: &actions::JumpToNeedsYou, window, cx| this.close(window, cx)))
            .on_mouse_down_out(cx.listener(|this, _, window, cx| this.close(window, cx)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .pt(px(10.))
                    .pb(px(6.))
                    .px(px(12.))
                    .child(kit::dot(t.yellow))
                    .child(div().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).text_color(t.text).child("Needs you"))
                    .child(div().text_size(px(12.)).text_color(t.text_muted).child(count.to_string()))
                    .child(div().flex_1())
                    .children(keys.map(|keys| chips(&keys, &t))),
            )
            .when(rows.is_empty(), |this| {
                this.child(div().px(px(12.)).py(px(10.)).text_size(px(12.5)).text_color(t.text_muted).child("Nothing needs you now."))
            })
            .children(rows.into_iter().enumerate().map(|(ix, row)| {
                let on = ix == self.selected;
                div()
                    .id(("needs-you-row", ix))
                    .flex()
                    .items_center()
                    .gap(px(9.))
                    .h(px(30.))
                    .mx(px(5.))
                    .px(px(8.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .when(on, |this| this.bg(with_alpha(t.blue, 0x29)))
                    .role(accesskit::Role::ListItem)
                    .aria_label(format!("{}, in {}", row.label, row.task))
                    .aria_selected(on)
                    .when(on, |this| this.aria_active_descendant())
                    .on_mouse_move(cx.listener(move |this, _, _, cx| {
                        if this.selected != ix {
                            this.selected = ix;
                            cx.notify();
                        }
                    }))
                    .on_click(cx.listener({
                        let request = (row.session.entity_id(), row.request.clone());
                        move |this, _, window, cx| this.go(Some(request.clone()), window, cx)
                    }))
                    .child(kit::role_icon(row.role, 14., &t))
                    .child(div().flex_none().text_size(px(12.5)).text_color(t.text).child(row.label))
                    .child(div().flex_1())
                    .child(div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(row.task))
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .mt(px(5.))
                    .py(px(7.))
                    .px(px(12.))
                    .bg(t.shade(0x2e))
                    .child(hint("Enter".into(), "go there"))
                    .child(hint(allow_keys, "allow"))
                    .child(hint("Esc".into(), "close")),
            );
        div()
            .absolute()
            .top(crate::shell::top_bar::HEIGHT + px(8.))
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(panel)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn the_four_views_show_their_keys_as_one_range() {
        assert_eq!(as_range("Ctrl 1"), "Ctrl 1-4");
        assert_eq!(as_range("Cmd 1"), "Cmd 1-4");
        assert_eq!(as_range("Ctrl F11"), "Ctrl F11", "a key that only ends in 1 stays");
    }

    #[test]
    fn a_query_finds_keys_by_what_they_do_or_their_keys() {
        assert!(matches("", "Quick fix", "Ctrl ."), "nothing typed keeps every row");
        assert!(matches("fix", "Quick fix", "Ctrl ."));
        assert!(matches("QUICK", "Quick fix", "Ctrl ."), "case aside");
        assert!(matches("f12", "Go to definition", "F12"), "by its keys");
        assert!(matches("go def", "Go to definition", "F12"), "every word somewhere");
        assert!(!matches("go rename", "Go to definition", "F12"));
    }

    #[test]
    fn every_place_lists_its_own_keys_then_answering_and_moving_around() {
        for place in [Place::Editor, Place::Terminal, Place::Files, Place::AgentsPanel, Place::Board, Place::Changes, Place::Run, Place::Elsewhere] {
            let [left, right] = groups(place);
            assert_eq!(left.len(), 2, "{place:?}: its own group and Answer agents");
            assert_eq!(left[1].title, "Answer agents");
            assert_eq!(right.iter().map(|group| group.title).collect::<Vec<_>>(), ["Move around", "Show or hide"]);
            assert!(left[0].rows.iter().all(|(label, _)| !label.is_empty()));
        }
        assert_eq!(groups(Place::Editor)[0][0].title, "In the editor");
        assert_eq!(Place::Editor.title(), "Keys for the editor");
    }
}
