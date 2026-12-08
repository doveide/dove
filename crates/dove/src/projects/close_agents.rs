//! "3 agents are working in dove" (147295's "Closing a project while agents
//! work"): closing the window, or its last project, while agents work asks
//! once what to do with them: keep them working (Dove stays in the tray, or
//! the Dock on a Mac),
//! pause them (they go on when the project opens again) or stop them (what
//! they did stays to review). "Don't ask again" keeps the answer in
//! Settings › Projects › Closing a window.

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::ui;
use crate::settings::store::{self, Scope};
use crate::theme::{tokens, with_alpha};

/// The setting that holds a remembered answer ("ask" until one is).
pub const SETTING: &str = "projects.close_agents";

/// What happens to the agents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnClose {
    Keep,
    Pause,
    Stop,
}

impl OnClose {
    pub fn id(self) -> &'static str {
        match self {
            OnClose::Keep => "keep",
            OnClose::Pause => "pause",
            OnClose::Stop => "stop",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        [OnClose::Keep, OnClose::Pause, OnClose::Stop].into_iter().find(|choice| choice.id() == id)
    }

    /// The answer kept by "Don't ask again", if any.
    pub fn remembered() -> Option<Self> {
        Self::from_id(&store::get::<String>(SETTING, None))
    }

    fn label(self) -> &'static str {
        match self {
            OnClose::Keep => "Keep them working",
            OnClose::Pause => "Pause them",
            OnClose::Stop => "Stop them",
        }
    }
}

/// What is being closed: the window, or (another window still open) its
/// last project.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Closing {
    Window,
    Project,
}

pub enum CloseAgentsEvent {
    Cancel,
    Close(OnClose),
}

pub struct CloseAgentsDialog {
    /// The project the agents work in ("dove").
    name: SharedString,
    count: usize,
    closing: Closing,
    /// Dove can stay in the tray (or the Dock) here.
    keep_possible: bool,
    choice: OnClose,
    remember: bool,
}

impl EventEmitter<CloseAgentsEvent> for CloseAgentsDialog {}

impl CloseAgentsDialog {
    pub fn new(name: SharedString, count: usize, closing: Closing, keep_possible: bool) -> Self {
        Self { name, count, closing, keep_possible, choice: if keep_possible { OnClose::Keep } else { OnClose::Pause }, remember: false }
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        if self.remember {
            store::set(SETTING, &Scope::User, Some(serde_json::json!(self.choice.id())), cx);
        }
        cx.emit(CloseAgentsEvent::Close(self.choice));
    }

    fn detail(&self, choice: OnClose) -> String {
        match (choice, self.closing) {
            (OnClose::Keep, Closing::Window) if dove_os::tray::lives_in_dock() => "Dove stays in the Dock and tells you when they need you".into(),
            (OnClose::Keep, Closing::Window) => "Dove stays in the tray and tells you when they need you".into(),
            (OnClose::Keep, Closing::Project) => "Dove tells you when they need you".into(),
            (OnClose::Pause, _) => format!("They pick up where they left off when you open {}", self.name),
            (OnClose::Stop, _) => "What they've done so far is kept to review".into(),
        }
    }
}

/// "3 agents are working in dove".
pub fn title(count: usize, name: &str) -> String {
    match count {
        1 => format!("1 agent is working in {name}"),
        n => format!("{n} agents are working in {name}"),
    }
}

impl Render for CloseAgentsDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let this = cx.entity().downgrade();
        let choices: Vec<OnClose> = [OnClose::Keep, OnClose::Pause, OnClose::Stop].into_iter().filter(|choice| *choice != OnClose::Keep || self.keep_possible).collect();
        let options = choices.into_iter().fold(div().flex().flex_col().gap(px(6.)), |column, choice| {
            let on = self.choice == choice;
            column.child(
                div()
                    .id(SharedString::from(format!("close-agents-{}", choice.id())))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .py(px(9.))
                    .px(px(11.))
                    .rounded(px(8.))
                    .cursor_pointer()
                    .map(|this| if on { this.bg(with_alpha(t.blue, 0x14)).border(px(1.5)).border_color(t.blue) } else { this.border_1().border_color(t.veil(0x1a)).hover(|this| this.bg(t.veil(0x08))) })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.choice = choice;
                        cx.notify();
                    }))
                    .child(div().flex_none().size(px(16.)).rounded_full().map(|this| if on { this.border(px(4.5)).border_color(t.blue) } else { this.border_1().border_color(t.veil(0x4d)) }))
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(div().text_size(px(12.5)).line_height(px(15.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(choice.label()))
                            .child(div().text_size(px(11.5)).line_height(px(16.)).text_color(t.text_muted).child(self.detail(choice))),
                    ),
            )
        });
        let what = match self.closing {
            Closing::Window => format!("Closing {}'s window", self.name),
            Closing::Project => format!("Closing {}", self.name),
        };
        let remember = self.remember;
        ui::card("close-agents", 500., &t)
            .child(ui::head(
                None,
                title(self.count, &self.name),
                move |_, cx| {
                    let _ = this.update(cx, |_, cx| cx.emit(CloseAgentsEvent::Cancel));
                },
                &t,
            ))
            .child(
                ui::body()
                    .child(div().text_size(px(12.5)).line_height(px(19.)).text_color(t.text_secondary).child(format!("{what} doesn't have to stop them. Their work stays on their own branches either way.")))
                    .child(options),
            )
            .child(
                ui::foot(&t)
                    .child(
                        div()
                            .id("close-agents-remember")
                            .flex()
                            .items_center()
                            .gap(px(7.))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.remember = !remember;
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .flex()
                                    .flex_none()
                                    .items_center()
                                    .justify_center()
                                    .size(px(14.))
                                    .rounded(px(4.))
                                    .map(|this| if remember { this.bg(t.blue) } else { this.border_1().border_color(t.veil(0x4d)) })
                                    .when(remember, |this| this.child(Icon::new(IconName::Check).size(px(10.)).text_color(gpui_kit::white()))),
                            )
                            .child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.text_secondary).child("Don't ask again")),
                    )
                    .child(div().flex_1())
                    .child(ui::outline_btn("close-agents-cancel", "Cancel", None, &t).on_click(cx.listener(|_, _, _, cx| cx.emit(CloseAgentsEvent::Cancel))))
                    .child(ui::light_btn("close-agents-close", format!("Close {}", self.name), None, &t).on_click(cx.listener(|this, _, _, cx| this.close(cx)))),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn answers_round_trip_and_titles_count() {
        for choice in [OnClose::Keep, OnClose::Pause, OnClose::Stop] {
            assert_eq!(OnClose::from_id(choice.id()), Some(choice));
        }
        assert_eq!(OnClose::from_id("ask"), None);
        assert_eq!(title(3, "dove"), "3 agents are working in dove");
        assert_eq!(title(1, "blog"), "1 agent is working in blog");
    }
}
