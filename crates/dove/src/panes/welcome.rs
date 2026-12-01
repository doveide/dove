//! The welcome screen: the centre of the default layout when the project
//! has no starter file.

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
    theme::tokens,
};

pub const PANEL_NAME: &str = "dove.welcome";

pub struct WelcomePanel {
    deps: PaneDeps,
    focus_handle: FocusHandle,
}

impl WelcomePanel {
    pub fn new(deps: PaneDeps, cx: &mut Context<Self>) -> Self {
        Self {
            deps,
            focus_handle: cx.focus_handle(),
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
        let root = home_relative(self.deps.project.read(cx).root());
        v_flex()
            .id("dove-welcome")
            .track_focus(&self.focus_handle)
            .size_full()
            .items_center()
            .justify_center()
            .gap(px(20.))
            .child(img(t.brand_logo).h(px(150.)).w(px(122.)))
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
