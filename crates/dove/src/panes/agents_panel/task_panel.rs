//! One task's chat as a pane of its own ("Editor tabs · interactions" ›
//! Split › "Open the task's chat in a split"): the [`TaskView`] beside the
//! code, its tab named after the task. The layout keeps the task's chat id
//! and the pane reopens it when dove starts again, once the agent can
//! start. An agent pane of an older layout comes back as this pane, on
//! the chat it showed, or as the agents panel when it showed none.

use std::sync::Arc;

use gpui_kit::component::{
    Icon,
    dock::{BasePanel, BasePanelView, Panel, PanelControl, PanelEvent, PanelId, PanelInfo, PanelState, panel_handle, register_panel},
    h_flex,
    tooltip::ManagedTooltipExt as _,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde::{Deserialize, Serialize};

use super::{Host, TaskView, TaskViewEvent};
use crate::{
    agents::{AgentSession, AgentStore, AgentStoreEvent},
    kit::{Btn, Control as _},
    panes::{PaneDeps, panel_state},
    theme::{tokens, with_alpha},
};

pub const PANEL_NAME: &str = "dove.task-chat";

/// The agent pane of layouts saved before the agents panel.
const OLD_AGENT_PANE: &str = "dove.agent";

/// What an older layout kept of an agent pane: the chat it showed.
#[derive(Default, Deserialize)]
struct OldAgentPane {
    #[serde(default)]
    session: Option<String>,
}

/// What the layout keeps of the pane.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Saved {
    /// The task's chat (its id in `dove.db`).
    #[serde(default)]
    chat: Option<String>,
}

pub struct TaskPanel {
    deps: PaneDeps,
    focus_handle: FocusHandle,
    view: Option<Entity<TaskView>>,
    /// The chat to reopen once the agent can start (a restored pane).
    pending: Option<Arc<str>>,
    view_subscription: Option<Subscription>,
    _subscriptions: Vec<Subscription>,
}

/// `session`'s task as a pane, for the dock.
pub fn task_panel(session: Entity<AgentSession>, window: &mut Window, cx: &mut App) -> Arc<dyn BasePanelView> {
    let deps = cx.global::<PaneDeps>().clone();
    panel_handle(cx.new(|cx| {
        let mut panel = TaskPanel::build(deps, None, window, cx);
        panel.show(session, window, cx);
        panel
    }))
}

impl TaskPanel {
    fn build(deps: PaneDeps, pending: Option<Arc<str>>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let store = AgentStore::global(cx);
        let subscriptions = vec![cx.subscribe_in(&store, window, |this, _, event: &AgentStoreEvent, window, cx| {
            if let AgentStoreEvent::Changed = event {
                this.reopen(window, cx);
                // A closed task leaves the pane empty.
                if let Some(view) = &this.view
                    && !AgentStore::read_global(cx).sessions().contains(view.read(cx).session())
                {
                    this.view = None;
                    this.view_subscription = None;
                    cx.emit(PanelEvent::LayoutChanged);
                }
                cx.notify();
            }
        })];
        let mut panel =
            Self { deps, focus_handle: cx.focus_handle(), view: None, pending, view_subscription: None, _subscriptions: subscriptions };
        panel.reopen(window, cx);
        panel
    }

    fn show(&mut self, session: Entity<AgentSession>, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.new(|cx| TaskView::new(session.clone(), Host::CodePanel, window, cx));
        let source = session.clone();
        self.view_subscription = Some(cx.subscribe_in(&view, window, move |this, _, event: &TaskViewEvent, window, cx| match event {
            TaskViewEvent::Changed => cx.notify(),
            // The history shows over the agents panel.
            TaskViewEvent::Resume(query) => super::resume(query.clone(), false, window, cx),
            TaskViewEvent::ResumePick => super::resume(None, true, window, cx),
            TaskViewEvent::Btw { text, attachments } => {
                super::fork_btw(source.clone(), text.clone(), attachments.clone(), window, cx);
            }
            TaskViewEvent::PromoteSideThread => {
                let Some(promoted) = super::promote_session(&source, window, cx) else { return };
                if this.view.as_ref().is_some_and(|view| view.read(cx).session() == &promoted) {
                    cx.emit(PanelEvent::LayoutChanged);
                    cx.notify();
                } else {
                    this.show(promoted, window, cx);
                }
            }
        }));
        self.view = Some(view);
        cx.emit(PanelEvent::LayoutChanged);
        cx.notify();
    }

    /// Reopen the saved task once the agent can start.
    fn reopen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.pending.clone() else { return };
        let store = AgentStore::global(cx);
        let Some(info) = store.read(cx).startable().cloned() else { return };
        self.pending = None;
        let root = self.deps.project.read(cx).root().to_path_buf();
        let session = match store.read(cx).session_of_chat(&id, cx) {
            Some(open) => open,
            None => store.update(cx, |store, cx| store.start_restored(&info, root, Some(id), cx)),
        };
        self.show(session, window, cx);
    }

    fn saved(&self, cx: &App) -> Saved {
        let chat = match &self.view {
            Some(view) => {
                let s = view.read(cx).session().read(cx);
                (!s.is_unpromoted_side_thread()).then(|| s.session_id().map(|id| id.to_string())).flatten()
            }
            None => self.pending.as_deref().map(str::to_string),
        };
        Saved { chat }
    }
}

impl EventEmitter<PanelEvent> for TaskPanel {}

impl Focusable for TaskPanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match &self.view {
            Some(view) => view.focus_handle(cx),
            None => self.focus_handle.clone(),
        }
    }
}

impl BasePanel for TaskPanel {
    fn panel_name(&self) -> &'static str {
        PANEL_NAME
    }

    fn dump(&self, cx: &App) -> PanelState {
        panel_state(PANEL_NAME, &self.saved(cx))
    }
}

impl Panel for TaskPanel {
    fn tab_name(&self, cx: &App) -> Option<SharedString> {
        Some(self.view.as_ref().map_or_else(|| "Task".into(), |view| crate::tasks::title_of(view.read(cx).session(), cx)))
    }

    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.tab_name(cx).unwrap_or_default()
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        None
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Render for TaskPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let btw_header = self.view.as_ref().and_then(|view| {
            let session = view.read(cx).session().clone();
            let root_id = session.read(cx).side_thread_root()?.clone();
            let (parent_title, dot_color, pill_bg, pill_border, pill_text) = super::parent_tether_style(&root_id, &t, cx);
            let title = crate::tasks::title_of(&session, cx);
            let panel_id = PanelId::from(cx.entity_id());
            let dock_session = session.clone();
            let workspace = self.deps.workspace.clone();
            let back_id = root_id.clone();
            let back_tooltip = format!("Back to {parent_title}");
            Some(
                h_flex()
                    .flex_none()
                    .w_full()
                    .h(px(44.))
                    .gap(px(6.))
                    .pl(px(8.))
                    .pr(px(10.))
                    .border_b_1()
                    .border_color(t.border_subtle)
                    .items_center()
                    .child(
                        h_flex()
                            .id("task-panel-btw-back")
                            .control(gpui_kit::accesskit::Role::Button, format!("Back to {parent_title}"), &t)
                            .flex_shrink(1.)
                            .min_w(px(48.))
                            .max_w(px(118.))
                            .gap(px(4.))
                            .py(px(4.))
                            .pl(px(5.))
                            .pr(px(7.))
                            .rounded(px(6.))
                            .bg(pill_bg)
                            .when_some(pill_border, |this, color| this.border_1().border_color(color))
                            .cursor_pointer()
                            .items_center()
                            .managed_tooltip(move |window, cx| {
                                gpui_kit::component::tooltip::Tooltip::new(back_tooltip.clone()).build(window, cx)
                            })
                            .child(Icon::new(gpui_kit::assets::IconName::ChevronLeft).size(px(12.)).text_color(pill_text))
                            .child(div().flex_none().size(px(6.)).rounded(px(3.)).bg(dot_color))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(pill_text)
                                    .child(parent_title),
                            )
                            .on_click(move |_, window, cx| super::jump_to_parent(back_id.clone(), window, cx)),
                    )
                    .child(div().flex_none().w(px(1.)).h(px(16.)).bg(t.surface_active))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(5.))
                            .items_center()
                            .child(
                                div()
                                    .flex_none()
                                    .whitespace_nowrap()
                                    .py(px(1.))
                                    .px(px(5.))
                                    .rounded(px(4.))
                                    .bg(with_alpha(t.purple, 0x24))
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.purple)
                                    .child("btw"),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.text)
                                    .child(title),
                            ),
                    )
                    .child(Btn::new("task-panel-btw-dock", "Dock").soft().on_click(move |_, window, cx| {
                        let _ = workspace.update(cx, |ws, cx| ws.dock_btw_panel(panel_id, dock_session.clone(), window, cx));
                    })),
            )
        });
        v_flex()
            .id("task-chat")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(t.chrome_bg)
            .children(btw_header)
            .children(self.view.as_ref().map(|view| div().flex_1().min_h_0().w_full().child(view.clone())))
    }
}

/// Restore the pane from a saved layout.
pub(super) fn register(cx: &mut App) {
    register_panel(cx, PANEL_NAME, |context, window, cx| {
        let deps = cx.global::<PaneDeps>().clone();
        let saved: Saved = match context.info() {
            PanelInfo::Panel(value) => serde_json::from_value(value.clone()).unwrap_or_default(),
            _ => Saved::default(),
        };
        let pending = saved.chat.map(Arc::from);
        panel_handle(cx.new(|cx| TaskPanel::build(deps, pending, window, cx)))
    });
    register_panel(cx, OLD_AGENT_PANE, |context, window, cx| {
        let deps = cx.global::<PaneDeps>().clone();
        let old: OldAgentPane = match context.info() {
            PanelInfo::Panel(value) => serde_json::from_value(value.clone()).unwrap_or_default(),
            _ => OldAgentPane::default(),
        };
        match old.session.filter(|id| !id.is_empty()) {
            Some(id) => panel_handle(cx.new(|cx| TaskPanel::build(deps, Some(Arc::from(id)), window, cx))),
            None => panel_handle(cx.new(|cx| super::AgentsPanel::new(deps, window, cx))),
        }
    });
}
