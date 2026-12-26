//! Keyboard only, and screen readers (sheet "Keyboard only, and screen
//! readers", frame "Keyboard · Ctrl / shows the keys for where you are"):
//!
//! - F6 and Shift F6 move between the areas (Files, the editor, the
//!   terminal, the agents panel, the top bar); the area keyboard focus
//!   lands in is ringed in the accent colour and named for a moment.
//! - Ctrl / shows the keys for the area you are in (`crate::keys`), Ctrl
//!   Shift N what needs you; Alt A and Alt D answer the request in view,
//!   Alt W opens its Always allow menu.
//! - Agents' progress is read out to Narrator or NVDA through a polite live
//!   region, as much as Settings › Appearance › Read agents' progress asks.

use std::collections::HashMap;

use gpui_kit::component::dock::{PaneNode, PaneRef};

use crate::keys::{KeysOverlay, NeedsJump, Place};

use super::*;

/// The bounds of `target` inside `node` when `node` occupies `bounds`.
fn node_bounds(node: &PaneNode, target: NodeId, bounds: Bounds<Pixels>) -> Option<Bounds<Pixels>> {
    if node.id() == target {
        return Some(bounds);
    }
    let PaneRef::Split { axis, children, sizes, .. } = node.kind() else {
        return None;
    };
    let total_axis = if axis == Axis::Horizontal { bounds.size.width } else { bounds.size.height };
    let known: Pixels = sizes.iter().flatten().copied().fold(px(0.), |a, b| a + b);
    let missing = sizes.iter().filter(|size| size.is_none()).count();
    let fallback = if missing > 0 { ((total_axis - known) / missing as f32).max(px(0.)) } else { px(0.) };
    let sum: Pixels = sizes.iter().map(|size| size.unwrap_or(fallback)).fold(px(0.), |a, b| a + b);
    if sum <= px(0.) || children.is_empty() {
        return None;
    }
    let mut offset = px(0.);
    for (child, slot) in children.iter().zip(sizes.iter()) {
        let frac = f32::from(slot.unwrap_or(fallback)) / f32::from(sum);
        let extent = total_axis * frac;
        let child_bounds = if axis == Axis::Horizontal {
            Bounds::new(point(bounds.origin.x + offset, bounds.origin.y), size(extent, bounds.size.height))
        } else {
            Bounds::new(point(bounds.origin.x, bounds.origin.y + offset), size(bounds.size.width, extent))
        };
        if let Some(found) = node_bounds(child, target, child_bounds) {
            return Some(found);
        }
        offset += extent;
    }
    None
}

/// How long the ring stays on an area F6 moved to.
const AREA_FLASH: Duration = Duration::from_millis(1400);

/// An area F6 moves between, in its order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Area {
    Files,
    /// The editor, or in another view the view itself.
    Editor,
    Terminal,
    Agents,
    TopBar,
}

impl Area {
    const ORDER: [Area; 5] = [Area::Files, Area::Editor, Area::Terminal, Area::Agents, Area::TopBar];

    fn label(self) -> &'static str {
        match self {
            Area::Files => "Files",
            Area::Editor => "Editor",
            Area::Terminal => "Terminal",
            Area::Agents => "Agents panel",
            Area::TopBar => "Top bar",
        }
    }
}

/// The area after (or before) `from` among those `shown`, round the end;
/// from nowhere, the editor's.
fn step_area(from: Option<Area>, forward: bool, shown: &[Area]) -> Option<Area> {
    let order: Vec<Area> = Area::ORDER.into_iter().filter(|area| shown.contains(area)).collect();
    let Some(at) = from.and_then(|from| order.iter().position(|area| *area == from)) else {
        return order.iter().copied().find(|area| *area == Area::Editor).or_else(|| order.first().copied());
    };
    let count = order.len();
    Some(order[if forward { (at + 1) % count } else { (at + count - 1) % count }])
}

/// How much of the agents' progress is read out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReadOut {
    Everything,
    Needs,
    Nothing,
}

fn read_out() -> ReadOut {
    match crate::settings::store::get::<String>("appearance.read_progress", None).as_str() {
        "everything" => ReadOut::Everything,
        "nothing" => ReadOut::Nothing,
        _ => ReadOut::Needs,
    }
}

/// A task as the read-out last saw it: its column and finished steps.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Seen {
    column: tasks::Column,
    done: usize,
}

/// How a request that came is answered by key: `allow` (Alt A) when its
/// card is the one the agents panel shows, else `jump` (Ctrl Shift N) to
/// list it first, since Alt A answers only the request on screen.
fn request_hint(shown: bool, allow: &str, jump: &str) -> String {
    if shown { format!("{allow} to allow") } else { format!("{jump} to answer") }
}

/// What a change of a task between two looks says out loud, if anything
/// at `level`: a request that came ("Reviewer needs you: …" and `hint`,
/// [`request_hint`]), a step finished, the task ready to review.
fn announcement(title: &str, before: Seen, now: Seen, request: Option<&str>, hint: &str, level: ReadOut) -> Option<String> {
    if level == ReadOut::Nothing {
        return None;
    }
    if now.column == tasks::Column::NeedsYou && before.column != tasks::Column::NeedsYou {
        let request = request.unwrap_or("a question");
        return Some(format!("{title} needs you: {request}. {hint}."));
    }
    if level != ReadOut::Everything {
        return None;
    }
    if now.column == tasks::Column::ReadyToReview && before.column != tasks::Column::ReadyToReview {
        return Some(format!("{title} is ready to review."));
    }
    (now.done > before.done).then(|| format!("{title}: step {} done.", now.done))
}

/// The keyboard's state in the workspace.
#[derive(Default)]
pub(super) struct State {
    keys: Option<Entity<KeysOverlay>>,
    jump: Option<Entity<NeedsJump>>,
    /// The area F6 moved to, and when.
    flash: Option<(Area, Instant)>,
    top_bar: Option<FocusHandle>,
    /// What the read-out saw of each task, and what it said last.
    seen: HashMap<EntityId, Seen>,
    said: SharedString,
    looked: bool,
}

impl Workspace {
    /// The top bar as an area F6 reaches: a tab group whose first control
    /// takes the focus.
    pub(super) fn top_bar_region(&mut self, bar: impl IntoElement, cx: &mut Context<Self>) -> AnyElement {
        let focus = self.keys.top_bar.get_or_insert_with(|| cx.focus_handle()).clone();
        div()
            .id("dove-top-bar-area")
            .track_focus(&focus)
            .tab_group()
            .tab_stop(false)
            .role(accesskit::Role::Banner)
            .aria_label("Top bar")
            .child(bar)
            .into_any_element()
    }

    /// The panel of the Code view's `area`, docked or railed.
    fn area_focus(&self, area: Area, cx: &App) -> Option<FocusHandle> {
        match area {
            Area::Files => self.code_part_focus(true, cx),
            Area::Agents => self.code_part_focus(false, cx),
            Area::Terminal => {
                self.active_terminal.as_ref().and_then(WeakEntity::upgrade).map(|terminal| terminal.read(cx).focus_handle(cx))
            }
            Area::TopBar => self.keys.top_bar.clone(),
            Area::Editor => {
                if self.views.current() == ViewKind::Code {
                    self.active_file().map(|file| file.read(cx).focus_handle(cx))
                } else {
                    panels_in(self.dock_area.read(cx)).first().map(|panel| panel.focus_handle(cx))
                }
            }
        }
    }

    /// The areas there are now, in the view shown.
    fn areas(&self, cx: &App) -> Vec<Area> {
        if self.views.current() != ViewKind::Code {
            return vec![Area::Editor, Area::TopBar];
        }
        let layout = self.code_layout;
        let mut areas = Vec::new();
        if layout.sidebar {
            areas.push(Area::Files);
        }
        areas.push(Area::Editor);
        if self.dock_area.read(cx).is_dock_open(DockPlacement::Bottom)
            && self.active_terminal.as_ref().is_some_and(|terminal| terminal.upgrade().is_some())
        {
            areas.push(Area::Terminal);
        }
        if layout.agents_panel {
            areas.push(Area::Agents);
        }
        areas.push(Area::TopBar);
        areas
    }

    /// The area keyboard focus is in.
    pub(super) fn current_area(&self, window: &Window, cx: &App) -> Option<Area> {
        [Area::TopBar, Area::Files, Area::Agents, Area::Terminal, Area::Editor]
            .into_iter()
            .find(|area| self.area_focus(*area, cx).is_some_and(|focus| focus.contains_focused(window, cx)))
    }

    /// F6 and Shift F6. While a debug session runs, F6 pauses it (its key
    /// before F6 moved between areas).
    pub(super) fn move_area(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if forward && crate::panes::debug::activity(cx).is_some() {
            window.dispatch_action(Box::new(crate::panes::debug::PauseDebugging), cx);
            return;
        }
        let Some(area) = step_area(self.current_area(window, cx), forward, &self.areas(cx)) else { return };
        self.focus_area(area, window, cx);
    }

    pub(super) fn focus_area(&mut self, area: Area, window: &mut Window, cx: &mut Context<Self>) {
        if self.views.current() == ViewKind::Code && matches!(area, Area::Files | Area::Editor | Area::Terminal) {
            self.restore_agents_size(window, cx);
        }
        let railed = match area {
            Area::Files => self.sidebar_railed(),
            Area::Agents => self.agents_railed(),
            _ => false,
        };
        // A rail's pane opens over the editor to take the focus.
        if railed {
            match area {
                Area::Files => self.open_sidebar_over(window, cx),
                _ if !self.agents_panel_in_sight(cx) => self.toggle_agents_over(window, cx),
                _ => {}
            }
        }
        if area == Area::Agents {
            self.uncover_agents(window, cx);
        }
        if area == Area::Editor
            && self.views.current() == ViewKind::Code
            && let Some(file) = self.active_file()
            && self.locate(PanelId::from(file.entity_id()), cx).is_some()
        {
            self.focus_panel(PanelId::from(file.entity_id()), window, cx);
        } else if let Some(focus) = self.area_focus(area, cx) {
            focus.focus(window, cx);
            if area == Area::TopBar {
                window.focus_next(cx);
            }
        }
        self.keys.flash = Some((area, Instant::now()));
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(AREA_FLASH).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
        cx.notify();
    }

    /// Where `area` is on screen, in the window.
    pub(super) fn area_bounds(&self, area: Area, window: &Window, cx: &App) -> Option<Bounds<Pixels>> {
        let viewport = window.viewport_size();
        if area == Area::TopBar {
            return Some(Bounds::new(point(px(0.), px(0.)), size(viewport.width, crate::shell::top_bar::HEIGHT)));
        }
        let dock = self.dock_area.read(cx);
        let all = dock.bounds();
        if self.views.current() != ViewKind::Code {
            return (area == Area::Editor).then_some(all);
        }
        let open = |placement| dock.has_dock(placement) && dock.is_dock_open(placement);
        let width = |placement| if open(placement) { dock.dock_size(placement).unwrap_or_default() } else { px(0.) };
        let (left, right, bottom) = (width(DockPlacement::Left), width(DockPlacement::Right), width(DockPlacement::Bottom));
        let beside = dock.arrangement().bottom_beside;
        let body_top = crate::shell::top_bar::HEIGHT + px(1.);
        let editor_bounds = {
            let (width, height) = if beside {
                (all.size.width - left - right - bottom, all.size.height)
            } else {
                (all.size.width - left - right, all.size.height - bottom)
            };
            Bounds::new(point(all.origin.x + left, all.origin.y), size(width, height))
        };
        match area {
            Area::Files if self.sidebar_railed() => Some(Bounds::new(
                point(crate::narrow::RAIL_WIDTH + px(1.), body_top),
                size(crate::narrow::SIDEBAR_OVER_WIDTH, all.size.height),
            )),
            Area::Agents if self.agents_railed() => Some(Bounds::new(
                point(viewport.width - crate::narrow::RAIL_WIDTH - px(1.) - crate::narrow::AGENTS_OVER_WIDTH, body_top),
                size(crate::narrow::AGENTS_OVER_WIDTH, all.size.height),
            )),
            Area::Agents if self.agents_maximized(cx) => Some(all),
            Area::Files => (left > px(0.)).then(|| Bounds::new(all.origin, size(left, all.size.height))),
            Area::Agents => {
                let (placement, node) = self.agents_location(cx)?;
                match placement {
                    DockPlacement::Center => {
                        dock.layout(DockPlacement::Center).and_then(|tree| node_bounds(tree.root(), node, editor_bounds))
                    }
                    DockPlacement::Left if left > px(0.) => dock
                        .layout(DockPlacement::Left)
                        .and_then(|tree| node_bounds(tree.root(), node, Bounds::new(all.origin, size(left, all.size.height)))),
                    DockPlacement::Right if right > px(0.) => {
                        Some(Bounds::new(point(all.right() - right, all.origin.y), size(right, all.size.height)))
                    }
                    _ => None,
                }
            }
            Area::Terminal if beside => Some(Bounds::new(point(all.right() - right - bottom, all.origin.y), size(bottom, all.size.height))),
            Area::Terminal => {
                Some(Bounds::new(point(all.origin.x + left, all.bottom() - bottom), size(all.size.width - left - right, bottom)))
            }
            Area::Editor => Some(editor_bounds),
            Area::TopBar => None,
        }
    }

    /// Ctrl /: the keys for where you are, the area ringed under them.
    pub(super) fn show_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let area = self.current_area(window, cx);
        let place = match self.views.current() {
            ViewKind::Agents => Place::Board,
            ViewKind::Changes => Place::Changes,
            ViewKind::Run => Place::Run,
            ViewKind::Code => match area {
                Some(Area::Files) => Place::Files,
                Some(Area::Terminal) => Place::Terminal,
                Some(Area::Agents) => Place::AgentsPanel,
                _ => Place::Editor,
            },
            _ => Place::Elsewhere,
        };
        let keys = self.keys.keys.get_or_insert_with(|| cx.new(|cx| KeysOverlay::new(window, cx))).clone();
        keys.update(cx, |keys, cx| keys.toggle(place, window, cx));
        if keys.read(cx).is_open() {
            self.keys.flash = Some((area.unwrap_or(Area::Editor), Instant::now()));
        }
        cx.notify();
    }

    /// Search inside the project's files for `text` in the sidebar's
    /// Search tab, its field focused (Ctrl Shift F, and Ctrl K's "Search
    /// inside files for …").
    pub(crate) fn search_files_for(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let root = self.root(cx);
        // The railed sidebar too, which no dock holds.
        if let Some(sidebar) = self.pin_files(&root, window, cx) {
            // After this update: the search reads this workspace (its open
            // files' unsaved edits), and Ctrl K's row runs this inside one.
            let text = text.to_owned();
            window.defer(cx, move |window, cx| sidebar.update(cx, |sidebar, cx| sidebar.search_for(&text, window, cx)));
        }
    }

    /// Ctrl Shift N.
    pub(super) fn jump_to_needs_you(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let jump = self.keys.jump.get_or_insert_with(|| cx.new(NeedsJump::new)).clone();
        jump.update(cx, |jump, cx| jump.toggle(window, cx));
    }

    /// Alt A, Alt D in the agents panel (its key context): answer the
    /// request of the task it shows (`approvals::answered_by_keys`). With
    /// none, the key goes on (it types on macOS).
    pub(super) fn answer_request(&mut self, answer: tasks::Answer, cx: &mut Context<Self>) {
        if let Some((session, id)) = crate::approvals::answered_by_keys(cx)
            && tasks::answer(&session, &id, answer, cx)
        {
            cx.notify();
        } else {
            cx.propagate();
        }
    }

    /// Alt W: that request's Always allow menu, its task shown, to pick
    /// how far it goes; another runtime's request (no card) takes its own
    /// Always allow.
    pub(super) fn always_allow_request(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((session, id)) = crate::approvals::answered_by_keys(cx) else {
            cx.propagate();
            return;
        };
        if crate::approvals::open_always(&session, &id, cx) {
            crate::panes::agents_panel::show_request(session, id, window, cx);
        } else {
            tasks::answer(&session, &id, tasks::Answer::AlwaysAllow, cx);
        }
        cx.notify();
    }

    /// What the keyboard draws over the window: the ring on the area F6
    /// moved to (or the keys are for), the keys, the jump list and the
    /// read-out's live region.
    pub(super) fn keyboard_layers(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = tokens(cx);
        let mut layers = Vec::new();
        let keys_open = self.keys.keys.as_ref().is_some_and(|keys| keys.read(cx).is_open());
        let ring = self.keys.flash.filter(|(_, at)| keys_open || at.elapsed() < AREA_FLASH).map(|(area, _)| area);
        if ring.is_none() {
            self.keys.flash = None;
        }
        if let Some(area) = ring
            && let Some(bounds) = self.area_bounds(area, window, cx)
        {
            let on_accent = if t.dark { t.mark_bg } else { t.on_primary };
            layers.push(
                div()
                    .absolute()
                    .left(bounds.origin.x)
                    .top(bounds.origin.y)
                    .w(bounds.size.width)
                    .h(bounds.size.height)
                    .border_2()
                    .border_color(t.accent)
                    .rounded(px(4.))
                    .child(
                        div()
                            .absolute()
                            .left(px(6.))
                            .bottom(px(6.))
                            .flex()
                            .items_center()
                            .gap(px(5.))
                            .pt(px(2.))
                            .pb(px(2.))
                            .pl(px(6.))
                            .pr(px(7.))
                            .rounded(px(5.))
                            .bg(t.accent)
                            .child(gpui_kit::component::Icon::new(gpui_kit::assets::IconName::Keyboard).size(px(12.)).text_color(on_accent))
                            .child(div().text_size(px(11.5)).font_weight(FontWeight::MEDIUM).text_color(on_accent).child(area.label())),
                    )
                    .into_any_element(),
            );
        }
        layers.extend(self.keys.keys.clone().map(|keys| keys.into_any_element()));
        layers.extend(self.keys.jump.clone().map(|jump| jump.into_any_element()));
        layers.push(self.announcer(cx));
        layers
    }

    /// The read-out: a polite live region saying the latest change of the
    /// agents' tasks that Settings asks to hear.
    fn announcer(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let level = read_out();
        if level != ReadOut::Nothing && !self.blank {
            let allow = crate::palette::keys_for(&crate::actions::AllowRequest, cx).unwrap_or_else(|| "Alt A".into());
            let jump = crate::palette::keys_for(&crate::actions::JumpToNeedsYou, cx)
                .unwrap_or_else(|| concat!(crate::actions::secondary_name!(), " Shift N").into());
            let shown = crate::panes::agents_panel::shown_task(cx).map(|task| task.session.entity_id());
            let mut seen = HashMap::new();
            for task in tasks::tasks(cx) {
                let now = Seen { column: task.column, done: task.progress().0 };
                let id = task.session.entity_id();
                if self.keys.looked
                    && let Some(before) = self.keys.seen.get(&id).copied()
                {
                    let role = task
                        .agents
                        .iter()
                        .find(|agent| agent.activity.as_ref() == "needs you")
                        .map_or(crate::kit::Role::Ai, |agent| agent.role);
                    let request = task.request.as_ref().map(|request| crate::palette::request_label(role, request));
                    let hint = request_hint(shown == Some(id), &allow, &jump);
                    if let Some(said) = announcement(&task.title, before, now, request.as_deref(), &hint, level) {
                        self.keys.said = said.into();
                    }
                }
                seen.insert(id, now);
            }
            self.keys.seen = seen;
            self.keys.looked = true;
        }
        div()
            .id("dove-read-out")
            .absolute()
            .size(px(1.))
            .overflow_hidden()
            .role(accesskit::Role::Status)
            .aria_live(accesskit::Live::Polite)
            .aria_label(self.keys.said.clone())
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    use crate::tasks::Column;

    #[test]
    fn f6_walks_the_areas_there_are_and_wraps() {
        let all = Area::ORDER;
        assert_eq!(step_area(None, true, &all), Some(Area::Editor), "from nowhere, the editor");
        assert_eq!(step_area(Some(Area::Files), true, &all), Some(Area::Editor));
        assert_eq!(step_area(Some(Area::TopBar), true, &all), Some(Area::Files), "round the end");
        assert_eq!(step_area(Some(Area::Files), false, &all), Some(Area::TopBar), "Shift F6 goes back");
        let no_terminal = [Area::Files, Area::Editor, Area::Agents, Area::TopBar];
        assert_eq!(step_area(Some(Area::Editor), true, &no_terminal), Some(Area::Agents), "a hidden area is skipped");
        assert_eq!(step_area(None, true, &[]), None);
    }

    #[test]
    fn the_read_out_says_what_the_setting_asks_for() {
        let working = Seen { column: Column::Working, done: 1 };
        let asks = Seen { column: Column::NeedsYou, done: 1 };
        let step = Seen { column: Column::Working, done: 2 };
        let said = |before, now, level| {
            announcement(
                "gutter debounce",
                before,
                now,
                Some("Reviewer wants to run cargo test"),
                &request_hint(true, "Alt A", "Ctrl Shift N"),
                level,
            )
        };
        assert_eq!(
            said(working, asks, ReadOut::Needs).as_deref(),
            Some("gutter debounce needs you: Reviewer wants to run cargo test. Alt A to allow.")
        );
        assert_eq!(said(asks, asks, ReadOut::Needs), None, "said once, not every frame");
        assert_eq!(said(working, step, ReadOut::Needs), None, "a step is not what needs me");
        assert_eq!(said(working, step, ReadOut::Everything).as_deref(), Some("gutter debounce: step 2 done."));
        assert_eq!(said(working, asks, ReadOut::Nothing), None);
        // A request out of sight: Alt A would not answer it.
        assert_eq!(
            announcement("gutter debounce", working, asks, None, &request_hint(false, "Alt A", "Ctrl Shift N"), ReadOut::Needs).as_deref(),
            Some("gutter debounce needs you: a question. Ctrl Shift N to answer.")
        );
        let ready = Seen { column: Column::ReadyToReview, done: 2 };
        assert_eq!(said(step, ready, ReadOut::Everything).as_deref(), Some("gutter debounce is ready to review."));
    }

    /// Ctrl K's "Search inside files for …" runs inside an update of the
    /// workspace, and the search reads the workspace (its unsaved edits):
    /// that read panicked and closed dove. The Search tab shows the text.
    /// In a child process with `DOVE_HOME` of its own: a workspace reads
    /// and writes dove's data.
    #[test]
    fn searching_inside_files_from_ctrl_k_opens_the_search_tab() {
        const CHILD: &str = "DOVE_SEARCH_FOR_TEST_CHILD";
        let Some(home) = std::env::var_os(CHILD) else {
            let home = std::env::temp_dir().join(format!("dove-search-for-test-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&home);
            std::fs::create_dir_all(&home).unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "workspace::keyboard::tests::searching_inside_files_from_ctrl_k_opens_the_search_tab", "--nocapture"])
                .env(CHILD, &home)
                .env(dove_home::OVERRIDE, &home)
                // A test instance's sign-ins: their key in a file under
                // `home`, never the OS keyring (which can wait on a prompt).
                .env("DOVE_AUTOMATION", "1")
                .status()
                .unwrap();
            let _ = std::fs::remove_dir_all(&home);
            assert!(status.success(), "the child test failed");
            return;
        };
        let root = PathBuf::from(home).join("project");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("notes.txt"), "zzqqxx\n").unwrap();
        let cx = gpui_test::TestAppContext::single();
        let window = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(crate::theme::ThemeKey::dark(), cx);
            crate::agents::AgentStore::init(cx);
            crate::panes::register(cx);
            cx.open_window(WindowOptions::default(), |window, cx| cx.new(|cx| Workspace::new(root, window, cx)))
                .expect("the test platform opens windows")
        });
        cx.update(|cx| window.update(cx, |workspace, window, cx| workspace.search_files_for("zzqqxx", window, cx)).unwrap());
        cx.run_until_parked();
        let searching = cx.update(|cx| {
            window
                .update(cx, |workspace, _, cx| {
                    let sidebar = workspace.panels_of::<SidebarPanel>(cx).into_iter().next().expect("the sidebar shows");
                    sidebar.read(cx).searching_for(cx)
                })
                .unwrap()
        });
        assert_eq!(searching.as_deref(), Some("zzqqxx"));
    }
}
