//! The welcome screen: the centre of the default layout when the project
//! has no starter file. While a big project is read it says what already
//! works, as the empty editor does (147295's "Opening a big project").

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
    dock::{BasePanel, Panel, PanelControl, PanelEvent, PanelState},
    h_flex, v_flex,
};
use gpui_kit::*;

use crate::{
    actions::{CommandPalette, FileFinder, NewTerminal, OpenFolder},
    panes::{PaneDeps, home_relative},
    project::Project,
    theme::{Tokens, tokens},
};

/// From how many files a project still being read says what already works.
const BIG_PROJECT: usize = 5_000;

/// Whether `project` is big and still being read.
pub fn reading_big(project: &Project) -> bool {
    let (read, last) = project.index_progress();
    project.is_indexing() && read.max(last.unwrap_or(0)) >= BIG_PROJECT
}

/// "You can open and edit files now.", and what already works.
pub fn reading_note(t: &Tokens) -> Div {
    v_flex()
        .items_center()
        .gap(px(10.))
        .child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("You can open and edit files now."))
        .child(
            div()
                .w(px(300.))
                .text_center()
                .text_size(px(12.5))
                .line_height(px(18.))
                .text_color(t.text_muted)
                .child("Search and Ask AI already work on what's been read, and get more complete as Dove finishes."),
        )
}

pub const PANEL_NAME: &str = "dove.welcome";

pub struct WelcomePanel {
    deps: PaneDeps,
    focus_handle: FocusHandle,
    /// Re-render as the project is read (the reading note comes and goes).
    _project: Subscription,
}

impl WelcomePanel {
    pub fn new(deps: PaneDeps, cx: &mut Context<Self>) -> Self {
        let _project = cx.observe(&deps.project, |_, _, cx| cx.notify());
        Self {
            deps,
            focus_handle: cx.focus_handle(),
            _project,
        }
    }
}

impl EventEmitter<PanelEvent> for WelcomePanel {}

impl Focusable for WelcomePanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for WelcomePanel {
    fn panel_name(&self) -> &'static str {
        PANEL_NAME
    }

    fn dump(&self, _: &App) -> PanelState {
        PanelState::new(PANEL_NAME)
    }
}

impl Panel for WelcomePanel {
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        Some("Welcome".into())
    }

    /// Colour and weight come from the tab.
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .gap(px(7.))
            .child(Icon::new(IconName::House).small())
            .child(div().min_w_0().truncate().child("Welcome"))
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        None
    }
}

fn action_button(id: &'static str, icon: IconName, label: &'static str, action: impl Action) -> Button {
    let action: Box<dyn Action> = Box::new(action);
    Button::new(id)
        .icon(icon)
        .label(label)
        .ghost()
        .on_click(move |_, window, cx| window.dispatch_action(action.boxed_clone(), cx))
}

impl Render for WelcomePanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let project = self.deps.project.read(cx);
        let base = v_flex().id("dove-welcome").track_focus(&self.focus_handle).size_full().items_center().justify_center();
        if reading_big(project) {
            return base.pb(px(30.)).child(reading_note(&t));
        }
        let root = home_relative(project.root());
        base.gap(px(20.))
            .child(crate::kit::dove_mark(112., crate::kit::Ground::of(&t)))
            .child(
                div()
                    .text_size(t.row_size)
                    .text_color(t.text_muted)
                    .child(root),
            )
            .child(
                v_flex()
                    .gap(px(4.))
                    .child(action_button("welcome-open", IconName::FileSearch, "Open file", FileFinder))
                    .child(action_button(
                        "welcome-terminal",
                        IconName::SquareTerminal,
                        "New terminal",
                        NewTerminal,
                    ))
                    .child(action_button("welcome-palette", IconName::Command, "Command palette", CommandPalette))
                    .child(action_button("welcome-folder", IconName::FolderOpen, "Open folder", OpenFolder)),
            )
    }
}
