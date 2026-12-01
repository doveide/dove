//! "Add a test command": for a folder no runner serves, the command that runs
//! its tests and how to read their results (a regular expression per line,
//! TAP, or a JUnit XML report), saved for the folder.

use std::rc::Rc;

use dove_tests::{CustomConfig, CustomFormat};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _, h_flex,
    input::{Input, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    panes::{SELECT_EASE, ease, ease_id, mix},
    theme::{Tokens, tokens},
};

/// What the form hands back: the config to save, or `None` (cancelled).
pub type OnDone = Rc<dyn Fn(Option<CustomConfig>, &mut App)>;

/// The pattern the regex format starts with: lines like `PASS name (12ms)`.
const DEFAULT_PATTERN: &str = r"^(?P<status>PASS|FAIL|SKIP)\s+(?P<name>\S+)(?:\s+\((?P<duration>[\d.]+)ms\))?";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Choice {
    Regex,
    Tap,
    Junit,
}

impl Choice {
    const ALL: [Choice; 3] = [Choice::Regex, Choice::Tap, Choice::Junit];

    fn label(self) -> &'static str {
        match self {
            Choice::Regex => "Regex",
            Choice::Tap => "TAP",
            Choice::Junit => "JUnit XML",
        }
    }
}

pub struct CustomForm {
    command: Entity<InputState>,
    pattern: Entity<InputState>,
    report: Entity<InputState>,
    choice: Choice,
    error: Option<SharedString>,
    on_done: OnDone,
}

impl CustomForm {
    pub fn new(existing: Option<CustomConfig>, on_done: OnDone, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (command, choice, pattern, report) = match existing {
            Some(config) => match config.format {
                CustomFormat::Regex { pattern } => (config.command, Choice::Regex, pattern, String::new()),
                CustomFormat::Tap => (config.command, Choice::Tap, DEFAULT_PATTERN.to_owned(), String::new()),
                CustomFormat::Junit { report } => (config.command, Choice::Junit, DEFAULT_PATTERN.to_owned(), report),
            },
            None => (String::new(), Choice::Regex, DEFAULT_PATTERN.to_owned(), String::new()),
        };
        let input = |value: String, placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| {
                let mut state = InputState::new(window, cx).placeholder(placeholder);
                state.set_value(value, window, cx);
                state
            })
        };
        let command = input(command, "make test, ./run_tests.sh, bazel test //…", window, cx);
        let pattern = input(pattern, "(?P<status>…)(?P<name>…)", window, cx);
        let report = input(report, "build/test-results.xml", window, cx);
        command.update(cx, |command, cx| command.focus(window, cx));
        Self {
            command,
            pattern,
            report,
            choice,
            error: None,
            on_done,
        }
    }

    fn config(&self, cx: &App) -> CustomConfig {
        CustomConfig {
            command: self.command.read(cx).value().trim().to_owned(),
            format: match self.choice {
                Choice::Regex => CustomFormat::Regex {
                    pattern: self.pattern.read(cx).value().trim().to_owned(),
                },
                Choice::Tap => CustomFormat::Tap,
                Choice::Junit => CustomFormat::Junit {
                    report: self.report.read(cx).value().trim().to_owned(),
                },
            },
        }
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let config = self.config(cx);
        match dove_tests::runners::custom::validate(&config) {
            Ok(()) => (self.on_done)(Some(config), cx),
            Err(message) => {
                self.error = Some(message.into());
                cx.notify();
            }
        }
    }

    fn field(label: &'static str, input: &Entity<InputState>, t: &Tokens) -> impl IntoElement {
        v_flex()
            .gap(px(5.))
            .child(div().text_size(px(11.5)).text_color(t.text_muted).child(label))
            .child(
                h_flex()
                    .h(px(30.))
                    .px(px(10.))
                    .rounded(px(8.))
                    .bg(t.well_bg)
                    .border_1()
                    .border_color(t.border)
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(input)
                                .small()
                                .appearance(false)
                                .px_0()
                                .font_family(t.mono_font.clone())
                                .text_size(px(12.)),
                        ),
                    ),
            )
    }
}

impl Render for CustomForm {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let mut choices = h_flex().gap(px(6.));
        for (ix, choice) in Choice::ALL.into_iter().enumerate() {
            let on = ease(
                ease_id("tests-form-choice", ix as u64),
                if choice == self.choice { 1. } else { 0. },
                SELECT_EASE,
                window,
                cx,
            );
            choices = choices.child(
                div()
                    .id(("tests-form-choice", ix))
                    .px(px(9.))
                    .py(px(2.))
                    .rounded(px(20.))
                    .border_1()
                    .border_color(t.border_strong.opacity(1. - on))
                    .bg(t.accent_tint.opacity(on))
                    .text_size(px(11.5))
                    .text_color(mix(t.text_secondary, t.accent, on))
                    .cursor_pointer()
                    .hover(|style| style.text_color(t.text))
                    .child(choice.label())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.choice = choice;
                        this.error = None;
                        cx.notify();
                    })),
            );
        }
        let hint: &'static str = match self.choice {
            Choice::Regex => {
                "Matched against each output line. Needs groups `name` and `status` (pass, fail, skip…); `duration` (ms), `file`, `line` and `message` are optional."
            }
            Choice::Tap => "The command prints TAP (Test Anything Protocol): `ok 1 - name`, `not ok 2 - name`.",
            Choice::Junit => "The command writes a JUnit XML report; give its path, relative to the folder.",
        };
        let on_cancel = self.on_done.clone();
        v_flex()
            .size_full()
            .gap(px(12.))
            .p(px(8.))
            .child(
                h_flex()
                    .gap(px(8.))
                    .child(Icon::new(IconName::SquareTerminal).size(px(14.)).text_color(t.accent))
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text)
                            .child("Test command"),
                    ),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(t.text_muted)
                    .child("For a folder dove has no test runner for: the command that runs every test, and how to read what it prints."),
            )
            .child(Self::field("Command", &self.command, &t))
            .child(
                v_flex()
                    .gap(px(5.))
                    .child(div().text_size(px(11.5)).text_color(t.text_muted).child("Results"))
                    .child(choices),
            )
            .when(self.choice == Choice::Regex, |this| {
                this.child(Self::field("Pattern", &self.pattern, &t))
            })
            .when(self.choice == Choice::Junit, |this| {
                this.child(Self::field("Report file", &self.report, &t))
            })
            .child(div().text_size(px(11.5)).text_color(t.text_muted).child(hint))
            .when_some(self.error.clone(), |this, error| {
                this.child(div().text_size(px(12.)).text_color(t.danger).child(error))
            })
            .child(
                h_flex()
                    .gap(px(6.))
                    .child(
                        div()
                            .id("tests-form-save")
                            .px(px(11.))
                            .py(px(5.))
                            .rounded(px(8.))
                            .bg(t.primary)
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.on_primary)
                            .cursor_pointer()
                            .hover(|style| style.opacity(0.9))
                            .child("Save")
                            .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
                    )
                    .child(
                        div()
                            .id("tests-form-cancel")
                            .px(px(11.))
                            .py(px(5.))
                            .rounded(px(8.))
                            .bg(t.raised_bg)
                            .text_size(px(12.5))
                            .text_color(t.text)
                            .cursor_pointer()
                            .hover(|style| style.bg(t.hover_bg))
                            .child("Cancel")
                            .on_click(move |_, _, cx| on_cancel(None, cx)),
                    ),
            )
    }
}
