//! The middle of the Run view: while debugging, the code where the program
//! stopped (the page's own file tabs over embedded file panes); under it,
//! or filling the middle otherwise, the bottom panel: the debug console,
//! a terminal, the tests' results, the output of the program, of a task or
//! of a background process, and the problems.

use std::{collections::VecDeque, ops::Range, path::PathBuf, rc::Rc};

use dove_build::{Diagnostic, Severity};
use dove_tests::tree::State;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    input::Input,
    tooltip::{ManagedTooltipExt as _, Tooltip},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    BottomTab, EDITOR_HEIGHT, ExplainFor, LevelFilter, OutputSource, RunPage, Split, give,
    log::{Level, LogLine},
    program::{Phase as ProgramPhase, Program},
    sidebar::{ai_button, empty_icon, progress_bar},
};
use crate::{
    kit::{Btn, Control as _, MenuItem, Role, role_icon, spinner},
    panes::{
        debug::{
            self as debugger,
            panel::value_color,
            store::{LineKind, Phase as DebugPhase},
        },
        file_icon,
        tests::store::Request,
    },
    theme::{Tokens, tokens, with_alpha},
};

/// A row of the program's log.
const LOG_ROW: f32 = 21.;
/// Over a backtrace's place in Rust's own library when its sources aren't
/// installed.
const STD_SOURCE_MISSING: &str = "Rust's own source isn't installed. `rustup component add rust-src` adds it.";

impl RunPage {
    pub(crate) fn render_centre(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let editor = self.show_editor(cx).then(|| self.render_editor(&t, cx));
        let full = editor.is_none();
        let bottom = self.render_bottom(full, &t, window, cx);
        v_flex()
            .size_full()
            .gap(px(1.))
            .bg(t.hairline)
            .when_some(editor, |this, editor| this.child(div().flex_none().h(px(EDITOR_HEIGHT)).w_full().child(editor)))
            .child(div().flex_1().min_h_0().w_full().bg(t.panel_bg).child(bottom))
            .into_any_element()
    }

    /// The code shows while a debug session runs and a file is open.
    fn show_editor(&self, cx: &App) -> bool {
        matches!(self.debug.read(cx).phase(), DebugPhase::Live(_)) && !self.files.is_empty()
    }

    fn render_editor(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let root = self.root(cx);
        let tabs = self.files.iter().enumerate().map(|(ix, file)| {
            let path = file.read(cx).path().to_path_buf();
            let active = ix == self.active_file || self.split.is_some_and(|split| split.other == ix);
            let dirty = file.read(cx).is_dirty();
            let name: SharedString = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default().into();
            let close_label = format!("Close {name}");
            // A library's file (a frame outside the project): "gpui · read only".
            let library = (!debugger::model::in_project(&root, &path))
                .then(|| library_name(&path))
                .map(|name| SharedString::from(format!("{} · read only", name.unwrap_or_else(|| "library".to_owned()))));
            let group = SharedString::from(format!("run-file-tab-{ix}"));
            h_flex()
                .id(("run-file-tab", ix))
                .control(accesskit::Role::Tab, if dirty { format!("{name}, unsaved") } else { name.to_string() }, t)
                .aria_selected(active)
                .group(group.clone())
                .flex_none()
                .h_full()
                .px(px(12.))
                .gap(px(7.))
                .when(active, |this| this.bg(t.panel_bg))
                .cursor_pointer()
                .child(
                    div()
                        .flex_none()
                        .size(px(16.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(file_icon(&path, t.text_muted, t).size(px(14.))),
                )
                .child(
                    div()
                        .text_size(px(13.))
                        .when(active, |this| this.font_weight(FontWeight::MEDIUM).text_color(t.text))
                        .when(!active, |this| this.text_color(t.text_secondary))
                        .child(name),
                )
                .children(library.map(|library| div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child(library)))
                .when(dirty, |this| this.child(div().size(px(6.)).rounded_full().bg(t.text_secondary)))
                .child(
                    div()
                        .id(("run-file-close", ix))
                        .role(accesskit::Role::Button)
                        .aria_label(close_label)
                        .size(px(16.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(4.))
                        .when(!active, |this| this.invisible().group_hover(group, |style| style.visible()))
                        .hover(|style| style.bg(t.surface_hover))
                        .child(Icon::new(IconName::X).size(px(14.)).text_color(t.text_muted))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.close_file(ix, cx);
                        })),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.show_file(ix, cx);
                }))
        });
        let split = h_flex()
            .id("run-editor-split")
            .control(accesskit::Role::Button, "Split", t)
            .flex_none()
            .h(px(23.))
            .px(px(8.))
            .gap(px(6.))
            .rounded(px(6.))
            .cursor_pointer()
            .hover(|style| style.bg(t.surface_hover))
            .child(Icon::new(IconName::Columns2).size(px(15.)).text_color(t.text_secondary))
            .child(div().text_size(px(12.)).text_color(t.text_secondary).child("Split"))
            .on_click(cx.listener(|this, event: &ClickEvent, window, cx| this.open_split_menu(event.position(), window, cx)));
        let more = div()
            .id("run-editor-more")
            .control(accesskit::Role::Button, "All files and more", t)
            .flex_none()
            .size(px(28.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .cursor_pointer()
            .hover(|style| style.bg(t.surface_hover))
            .child(Icon::new(IconName::Ellipsis).size(px(15.)).text_color(t.text_secondary))
            .on_click(cx.listener(|this, event: &ClickEvent, window, cx| this.open_more_menu(event.position(), window, cx)));
        let first = self.files.get(self.active_file).cloned();
        let second = self
            .split
            .filter(|split| split.other != self.active_file)
            .and_then(|split| self.files.get(split.other).cloned().map(|file| (split.down, file)));
        let panes = match second {
            Some((down, other)) => div()
                .flex_1()
                .min_h_0()
                .w_full()
                .flex()
                .when(down, |this| this.flex_col())
                .gap(px(1.))
                .bg(t.hairline)
                .child(div().flex_1().min_w_0().min_h_0().bg(t.panel_bg).children(first))
                .child(div().flex_1().min_w_0().min_h_0().bg(t.panel_bg).child(other)),
            None => div().flex_1().min_h_0().w_full().children(first),
        };
        v_flex()
            .size_full()
            .bg(t.panel_bg)
            .child(
                h_flex()
                    .flex_none()
                    .h(px(38.))
                    .w_full()
                    .pr(px(8.))
                    .bg(t.chrome_bg)
                    .child(h_flex().id("run-file-tabs").flex_1().min_w_0().h_full().overflow_x_scroll().children(tabs))
                    .child(split)
                    .child(more),
            )
            .children(self.render_frame_banner(t, cx))
            .child(panes)
            .into_any_element()
    }

    /// "Frame 2 of 4 · not your code / Back to gutter.rs:47": a frame picked
    /// in the call stack, away from where the program stopped.
    fn render_frame_banner(&self, t: &Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        let store = self.debug.read(cx);
        let live = store.live().filter(|live| live.is_paused() && live.frame != live.stop_frame)?;
        let root = self.root(cx);
        let yours = live.code.get(live.frame).and_then(|code| code.path()).is_some_and(|path| debugger::model::in_project(&root, path));
        // The call stack lists the frames down to the program's `main` and
        // folds the runtime's under it, so count those the user sees.
        let to_main = live.frames.iter().position(|frame| frame.name == "main" || frame.name.ends_with("::main")).map(|ix| ix + 1);
        let total = match to_main {
            Some(to_main) if live.frame < to_main => to_main,
            _ => live.total_frames.map_or(live.frames.len(), |total| total as usize),
        };
        let mut title = format!("Frame {} of {total}", live.frame + 1);
        if !yours {
            title.push_str(" · not your code");
        }
        let stop = live.frames.get(live.stop_frame)?;
        let place = stop.source.as_ref().and_then(|source| source.path.as_deref()).map(|path| {
            let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
            format!("Back to {name}:{}", stop.line)
        });
        let back = live.stop_frame;
        Some(
            v_flex()
                .flex_none()
                .w_full()
                .px(px(12.))
                .py(px(8.))
                .gap(px(4.))
                .bg(t.surface_subtle)
                .border_b_1()
                .border_color(t.border_subtle)
                .child(div().text_size(px(12.)).text_color(t.text_secondary).child(title))
                .child(
                    div()
                        .id("run-frame-back")
                        .control(accesskit::Role::Link, "Back to where it stopped", t)
                        .text_size(px(12.))
                        .text_color(t.blue)
                        .cursor_pointer()
                        .child(place.unwrap_or_else(|| "Back to where it stopped".to_owned()))
                        .on_click(cx.listener(move |this, _, _, cx| this.debug.update(cx, |store, cx| store.select_frame(back, cx)))),
                )
                .into_any_element(),
        )
    }

    /// Show file `ix` in the editor (in the first pane of a split).
    fn show_file(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(split) = self.split.as_mut()
            && split.other == ix
        {
            // Clicking the other pane's tab swaps the two.
            split.other = self.active_file;
        }
        self.active_file = ix;
        cx.notify();
    }

    /// Split ▾: the file in front beside (or under) the one before it, or
    /// back to one.
    fn open_split_menu(&mut self, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        let can_split = self.files.len() > 1;
        let split = |down: bool| {
            let this = this.clone();
            move |_: &mut Window, cx: &mut App| {
                let _ = this.update(cx, |this, cx| this.split_editor(Some(down), cx));
            }
        };
        let join = this.clone();
        let items = vec![
            MenuItem::new("Split right").icon(IconName::Columns2).disabled(!can_split).on_select(split(false)),
            MenuItem::new("Split down").icon(IconName::Rows2).disabled(!can_split).on_select(split(true)),
            MenuItem::new("Join splits").disabled(self.split.is_none()).on_select(move |_, cx| {
                let _ = join.update(cx, |this, cx| this.split_editor(None, cx));
            }),
        ];
        self.open_menu(items, position, 200., window, cx);
    }

    /// Split the editor (`Some(down)`) with the file in front and the one
    /// opened before it, or join it back (`None`).
    pub(crate) fn split_editor(&mut self, down: Option<bool>, cx: &mut Context<Self>) {
        self.split = down.and_then(|down| {
            let other = split_partner(self.files.len(), self.active_file)?;
            Some(Split { down, other })
        });
        cx.notify();
    }

    /// ⋯: every open file, then Close all and Close saved.
    fn open_more_menu(&mut self, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        let mut items: Vec<MenuItem> = self
            .files
            .iter()
            .enumerate()
            .map(|(ix, file)| {
                let name = file.read(cx).path().file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
                let this = this.clone();
                MenuItem::new(name).check_icon(ix == self.active_file).on_select(move |_, cx| {
                    let _ = this.update(cx, |this, cx| this.show_file(ix, cx));
                })
            })
            .collect();
        let saved = self.files.iter().filter(|file| !file.read(cx).is_dirty()).count();
        let (all, clean) = (this.clone(), this);
        items.push(MenuItem::separator());
        items.push(MenuItem::new("Close all").disabled(self.files.is_empty()).on_select(move |_, cx| {
            let _ = all.update(cx, |this, cx| this.close_files(|_| true, cx));
        }));
        items.push(MenuItem::new("Close saved").disabled(saved == 0).on_select(move |_, cx| {
            let _ = clean.update(cx, |this, cx| this.close_files(|dirty| !dirty, cx));
        }));
        self.open_menu(items, position, 220., window, cx);
    }

    /// Close every file whose unsaved state `close` picks (`true`: has
    /// unsaved changes).
    fn close_files(&mut self, close: impl Fn(bool) -> bool, cx: &mut Context<Self>) {
        let active = self.files.get(self.active_file).map(|file| file.entity_id());
        self.files.retain(|file| !close(file.read(cx).is_dirty()));
        self.active_file = active.and_then(|id| self.files.iter().position(|file| file.entity_id() == id)).unwrap_or(0);
        self.split = None;
        cx.notify();
    }

    fn render_bottom(&mut self, full: bool, t: &Tokens, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let tabs = self.tabs(cx);
        if !tabs.contains(&self.tab) {
            self.tab = tabs[0];
        }
        let bar = self.render_tab_bar(&tabs, full, t, cx);
        let body = match self.tab {
            BottomTab::Console => self.render_console(t, cx),
            BottomTab::Output => self.render_output(t, window, cx),
            BottomTab::Terminal => self
                .terminal
                .clone()
                .map(|terminal| div().size_full().child(terminal).into_any_element())
                .unwrap_or_else(|| div().into_any_element()),
            BottomTab::Tests => self.render_tests_tab(t, cx),
            BottomTab::Problems => self
                .problems
                .clone()
                .map(|problems| div().size_full().child(problems).into_any_element())
                .unwrap_or_else(|| div().into_any_element()),
        };
        v_flex().size_full().bg(t.panel_bg).child(bar).child(div().flex_1().min_h_0().w_full().child(body)).into_any_element()
    }

    fn render_tab_bar(&self, tabs: &[BottomTab], full: bool, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let failed = self.tests.read(cx).counts().failed;
        let (errors, warnings) = crate::panes::problems::counts_for(self.deps.project.read(cx).root(), cx);
        let output_label = self.output_label(self.program.read(cx), cx);
        let items = tabs
            .iter()
            .map(|&tab| {
                let selected = tab == self.tab;
                let (label, badge): (SharedString, Option<(String, Hsla)>) = match tab {
                    BottomTab::Console => ("Debug console".into(), None),
                    BottomTab::Output => (output_label.clone(), None),
                    BottomTab::Terminal => ("Terminal".into(), None),
                    BottomTab::Tests => ("Tests".into(), (failed > 0).then(|| (format!("{failed} failed"), t.red))),
                    BottomTab::Problems => {
                        ("Problems".into(), Some(((errors + warnings).to_string(), if errors > 0 { t.red } else { t.text_muted })))
                    }
                };
                h_flex()
                    .id(("run-tab", tab as usize))
                    .control(
                        accesskit::Role::Tab,
                        match &badge {
                            Some((text, _)) => format!("{label}, {text}"),
                            None => label.to_string(),
                        },
                        t,
                    )
                    .aria_selected(selected)
                    .flex_none()
                    .h_full()
                    .px(px(if full { 12. } else { 11. }))
                    .gap(px(6.))
                    .cursor_pointer()
                    .when(selected, |this| this.bg(t.surface_subtle))
                    .when(selected && full, |this| this.border_b_2().border_color(t.text))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .when(selected, |this| this.font_weight(FontWeight::MEDIUM).text_color(t.text))
                            .when(!selected, |this| this.text_color(t.text_secondary))
                            .child(label),
                    )
                    .children(badge.map(|(text, color)| div().text_size(px(11.5)).text_color(color).child(text)))
                    .on_click(cx.listener(move |this, _, window, cx| this.show_tab(tab, window, cx)))
            })
            .collect::<Vec<_>>();
        let action = self.tab_bar_action(t, cx);
        h_flex()
            .flex_none()
            .w_full()
            .h(px(if full { 40. } else { 36. }))
            .pl(px(4.))
            .pr(px(if full { 10. } else { 8. }))
            .bg(t.chrome_bg)
            .border_b_1()
            .border_color(t.border_subtle)
            .children(items)
            .child(div().flex_1())
            .children(action)
            .into_any_element()
    }

    /// "Output", "Output · dove", "Output · npm run dev". The debugged
    /// program's name shows while it runs; paused, the tab says "Output"
    /// (frames "Run tab · empty, loading and error states", Inspector while
    /// running, and "Run tab · debugger").
    fn output_label(&self, program: &Program, cx: &App) -> SharedString {
        if self.shows_debug_log(cx) {
            return match super::program::run_label(cx) {
                Some(label) if !self.debug.read(cx).live().is_some_and(|live| live.is_paused()) => {
                    format!("Output · {}", label.split(" · ").next().unwrap_or(&label)).into()
                }
                _ => "Output".into(),
            };
        }
        match self.output {
            OutputSource::Program if program.is_active() => format!("Output · {}", program_name(program)).into(),
            OutputSource::Background(key) => match self.background.read(cx).get(key) {
                Some(process) => format!("Output · {}", process.command).into(),
                None => "Output".into(),
            },
            _ => "Output".into(),
        }
    }

    /// The Output tab shows the debugged program's log: the debugger runs
    /// it, or ran it last and neither it nor Run has started since.
    pub(crate) fn shows_debug_log(&self, cx: &App) -> bool {
        let debug = self.debug.read(cx);
        self.output == OutputSource::Program
            && !self.program.read(cx).is_active()
            && (debug.live().is_some() || (!debug.is_active() && !self.debug_log.lines().is_empty()))
    }

    /// The log the Output tab shows: the debugged program's or Run's.
    fn shown_log<'a>(&'a self, cx: &'a App) -> &'a VecDeque<LogLine> {
        if self.shows_debug_log(cx) { self.debug_log.lines() } else { self.program.read(cx).lines() }
    }

    /// The AI button at the tab bar's right: "Explain this state" while
    /// paused, "Explain the warnings" over a program that logged some.
    fn tab_bar_action(&self, t: &Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        let paused = self.debug.read(cx).live().is_some_and(|live| live.is_paused());
        if self.tab == BottomTab::Console && paused {
            return Some(
                outline_ai("explain-state", "Explain this state", t)
                    .on_click(cx.listener(|this, _, window, cx| this.explain_state(window, cx)))
                    .into_any_element(),
            );
        }
        let program = self.program.read(cx);
        let warnings = if self.shows_debug_log(cx) { self.debug_log.warnings() } else { program.warnings() };
        if self.tab == BottomTab::Output && self.output == OutputSource::Program && warnings > 0 {
            return Some(
                ai_button("explain-warnings", "Explain the warnings", t)
                    .on_click(cx.listener(|this, _, window, cx| {
                        let snapshot = this.run_snapshot(cx);
                        this.explain(ExplainFor::Warnings, "Explain the warnings".into(), give::explain_warnings(&snapshot), cx);
                        this.show_output(OutputSource::Program, window, cx);
                    }))
                    .into_any_element(),
            );
        }
        None
    }

    // The debug console.

    fn render_console(&mut self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        // An agent's session: whose it is, and Take over.
        let strip = debugger::driver::strip("run-console", t, cx)
            .map(|strip| div().w_full().pb(px(10.)).font_family(t.ui_font.clone()).child(strip));
        let store = self.debug.read(cx);
        let lines: Vec<AnyElement> = store
            .console()
            .iter()
            .rev()
            .take(400)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .map(|line| console_line(line.kind, line.text.clone(), t))
            .collect();
        let placeholder: SharedString = if self.follow_up {
            "Ask a follow-up…".into()
        } else {
            match store.phase() {
                DebugPhase::Live(live) if live.is_paused() => "".into(),
                DebugPhase::Live(_) => "Pause to evaluate in the program".into(),
                _ => "Start debugging to evaluate".into(),
            }
        };
        let explain =
            self.explain.as_ref().filter(|explain| explain.about == ExplainFor::State).map(|explain| self.render_explain(explain, t, cx));
        let input = h_flex()
            .w_full()
            .pt(px(4.))
            .gap(px(6.))
            .child(div().flex_none().font_family(t.mono_font.clone()).text_size(px(12.)).text_color(t.blue).child("› "))
            .child(div().flex_1().min_w_0().child(
                Input::new(&self.console_input).appearance(false).px_0().py_0().text_size(px(12.)).font_family(t.mono_font.clone()),
            ));
        let _ = placeholder;
        div()
            .id("run-console")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.console_scroll)
            .child(
                v_flex()
                    .w_full()
                    .py(px(10.))
                    .px(px(16.))
                    .gap(px(3.))
                    .font_family(t.mono_font.clone())
                    .text_size(px(12.))
                    .children(strip)
                    .children(lines)
                    .children(explain)
                    .child(input),
            )
            .into_any_element()
    }

    /// The AI's answer: the question as a console line, then the answer in
    /// a purple card with Ask a follow-up and Copy.
    fn render_explain(&self, explain: &super::Explain, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let purple = t.purple;
        let asked = h_flex()
            .gap(px(6.))
            .child(div().font_family(t.mono_font.clone()).text_size(px(12.)).text_color(t.text_muted).child("›"))
            .child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(purple))
            .child(div().font_family(t.ui_font.clone()).text_size(px(12.)).text_color(purple).child(explain.asked.clone()));
        let body = match &explain.answer {
            None => h_flex()
                .gap(px(7.))
                .child(spinner(13., t.text_muted))
                .child(div().text_size(px(12.5)).text_color(t.text_muted).child("Reading the program…"))
                .into_any_element(),
            Some(Ok(answer)) => {
                let copy = answer.clone();
                v_flex()
                    .gap(px(8.))
                    .child(div().text_size(px(12.5)).line_height(px(18.)).text_color(t.text).child(answer.clone()))
                    .child(
                        h_flex()
                            .gap(px(12.))
                            .child(
                                div()
                                    .id("explain-follow-up")
                                    .control(accesskit::Role::Button, "Ask a follow-up", t)
                                    .text_size(px(12.))
                                    .text_color(t.blue)
                                    .cursor_pointer()
                                    .child("Ask a follow-up")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.follow_up = true;
                                        this.show_tab(BottomTab::Console, window, cx);
                                        this.console_input.update(cx, |input, cx| input.focus(window, cx));
                                    })),
                            )
                            .child(
                                div()
                                    .id("explain-copy")
                                    .control(accesskit::Role::Button, "Copy", t)
                                    .text_size(px(12.))
                                    .text_color(t.text_muted)
                                    .cursor_pointer()
                                    .child("Copy")
                                    .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copy.to_string()))),
                            ),
                    )
                    .into_any_element()
            }
            Some(Err(error)) => div().text_size(px(12.5)).text_color(t.red).child(error.clone()).into_any_element(),
        };
        v_flex()
            .w_full()
            .gap(px(8.))
            .py(px(4.))
            .font_family(t.ui_font.clone())
            .child(asked)
            .child(
                div()
                    .w_full()
                    .p(px(12.))
                    .rounded(px(8.))
                    .bg(with_alpha(purple, 0x12))
                    .border_1()
                    .border_color(with_alpha(purple, 0x40))
                    .child(body),
            )
            .into_any_element()
    }

    // Output.

    fn render_output(&mut self, t: &Tokens, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        // The debugger waits for its adapter to be installed.
        if let DebugPhase::NeedsAdapter { adapter, .. } | DebugPhase::Installing { adapter, .. } = self.debug.read(cx).phase() {
            let name = super::sidebar::debugger_name(*adapter);
            return empty_state(
                IconName::Bug,
                "Waiting for the debugger",
                format!("{} starts as soon as {name} is installed.", program_name(self.program.read(cx))),
                t,
            );
        }
        if self.shows_debug_log(cx) {
            return self.render_debug_output(t, cx);
        }
        match self.output {
            OutputSource::Background(key) => self.render_process_output(key, t, cx),
            OutputSource::Program if self.program.read(cx).is_active() => self.render_program_output(t, window, cx),
            _ if self.builds.read(cx).run_in(self.deps.project.read(cx).root()).is_some() => self.render_task_output(t, cx),
            _ => self.render_discovery_output(t, cx).unwrap_or_else(|| {
                empty_state(IconName::Terminal, "Nothing has run yet", "Output from your app, tasks, and tests shows here.".into(), t)
            }),
        }
    }

    /// While discovery builds the tests: its build log, "$ cargo test
    /// --no-run" and cargo's lines (frame "Run tab · empty, loading and
    /// error states", Finding tests).
    fn render_discovery_output(&self, t: &Tokens, cx: &App) -> Option<AnyElement> {
        let tests = self.tests.read(cx);
        let mut lines = tests.discovery_log().peekable();
        lines.peek()?;
        Some(
            v_flex()
                .id("discovery-log")
                .size_full()
                .overflow_y_scroll()
                .px(px(16.))
                .py(px(10.))
                .gap(px(3.))
                .font_family(t.mono_font.clone())
                .text_size(px(12.))
                .children(lines.map(|line| {
                    let color = if line.starts_with("$ ") { t.text_muted } else { t.text_secondary };
                    div().flex_none().line_height(px(16.)).text_color(color).child(line.clone())
                }))
                .into_any_element(),
        )
    }

    pub(crate) fn visible_line_count(&self, lines: &VecDeque<LogLine>, cx: &App) -> usize {
        self.visible_lines(lines, cx).len()
    }

    /// Which of the lines the level and the filter let through.
    fn visible_lines(&self, lines: &VecDeque<LogLine>, cx: &App) -> Vec<usize> {
        let filter = self.output_filter.read(cx).value().trim().to_lowercase();
        lines
            .iter()
            .enumerate()
            .filter(|(_, line)| match self.level {
                LevelFilter::All => true,
                LevelFilter::Warnings => line.is_warning(),
                LevelFilter::Errors => line.is_error(),
            })
            .filter(|(_, line)| line.matches(&filter))
            .map(|(ix, _)| ix)
            .collect()
    }

    /// The debugged program's log, as Run's: the toolbar over its lines
    /// (frame "Run tab · empty, loading and error states", Inspector while
    /// running).
    fn render_debug_output(&mut self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let toolbar = self.render_output_toolbar(self.debug_log.warnings(), self.debug_log.errors(), t, cx);
        let visible = Rc::new(self.visible_lines(self.debug_log.lines(), cx));
        v_flex().size_full().child(toolbar).child(self.log_list(visible, cx).flex_1()).into_any_element()
    }

    /// The lines of [`Self::shown_log`] at `visible`, as log rows.
    fn log_list(&self, visible: Rc<Vec<usize>>, cx: &mut Context<Self>) -> UniformList {
        let count = visible.len();
        uniform_list(
            "run-program-log",
            count,
            cx.processor(move |this, range: Range<usize>, _, cx| {
                let t = tokens(cx);
                let lines = this.shown_log(cx);
                // The line after a panic's header is its message: in the
                // panic's colour too.
                let after_panic = |line: usize| {
                    line.checked_sub(1)
                        .and_then(|before| lines.get(before))
                        .is_some_and(|before| super::log::panic_place(&before.message).is_some())
                };
                range
                    .filter_map(|ix| visible.get(ix).and_then(|&line| lines.get(line).map(|found| (ix, found.clone(), after_panic(line)))))
                    .collect::<Vec<_>>()
                    .into_iter()
                    .map(|(ix, line, panicking)| this.render_log_line(ix, &line, panicking, &t, cx))
                    .collect::<Vec<_>>()
            }),
        )
        .min_h_0()
        .w_full()
        .py(px(8.))
        .track_scroll(&self.output_scroll)
    }

    fn render_program_output(&mut self, t: &Tokens, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let program = self.program.read(cx);
        match program.phase().clone() {
            ProgramPhase::Building { .. } => return self.render_task_output(t, cx),
            ProgramPhase::BuildFailed { .. } => return self.render_build_failed(t, cx),
            ProgramPhase::Failed { message } => {
                return v_flex()
                    .size_full()
                    .py(px(12.))
                    .px(px(16.))
                    .gap(px(8.))
                    .child(
                        h_flex().gap(px(8.)).child(Icon::new(IconName::TriangleAlert).size(px(12.)).text_color(t.red)).child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.text)
                                .child(format!("{} didn't start", program_name(program))),
                        ),
                    )
                    .child(div().text_size(px(12.)).text_color(t.text_secondary).child(message))
                    .into_any_element();
            }
            _ => {}
        }
        let running = program.phase().is_running();
        let (warnings, errors) = (program.warnings(), program.errors());
        let crashed = program.phase().crashed();
        // With no toolbar after a crash, no filter hides a line either.
        let visible = Rc::new(if crashed { (0..program.lines().len()).collect() } else { self.visible_lines(program.lines(), cx) });
        let count = visible.len();
        let name = program_name(program);
        let crash = crashed.then(|| self.render_crash(t, cx));
        let explain = self
            .explain
            .as_ref()
            .filter(|explain| matches!(explain.about, ExplainFor::Crash | ExplainFor::Warnings))
            .map(|explain| div().px(px(16.)).pb(px(8.)).child(self.render_explain(explain, t, cx)).into_any_element());
        // After a crash the log and its card stand alone, as the design's
        // "The app crashed": nothing more comes to filter or follow.
        let toolbar = (!crashed).then(|| self.render_output_toolbar(warnings, errors, t, cx));
        let list = self.log_list(visible, cx);
        // After a crash the card follows the last line (the list as tall as
        // its lines, shrinking to scroll when they don't fit); else the log
        // fills the pane.
        let list = if crashed { list.h(px(count as f32 * LOG_ROW + 16.)) } else { list.flex_1() };
        let stdin = h_flex()
            .flex_none()
            .w_full()
            .h(px(40.))
            .px(px(16.))
            .gap(px(8.))
            .border_t_1()
            .border_color(t.border_subtle)
            .child(div().font_family(t.mono_font.clone()).text_size(px(13.)).text_color(t.text_muted).child("›"))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(Input::new(&self.stdin).appearance(false).px_0().py_0().text_size(px(12.5)).disabled(!running)),
            )
            .child(div().font_family(t.mono_font.clone()).text_size(px(11.)).text_color(t.text_faint).child("Enter"));
        let _ = name;
        v_flex()
            .size_full()
            .children(toolbar)
            .child(list)
            .children(crash)
            .children(explain)
            .when(crashed, |this| this.child(div().flex_1()))
            .when(running, |this| this.child(stdin))
            .into_any_element()
    }

    /// All · Warnings · Errors, the filter, Follow new lines and Clear.
    fn render_output_toolbar(&self, warnings: usize, errors: usize, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let segment = |id: &'static str, label: &'static str, count: Option<(usize, Hsla)>, level: LevelFilter| {
            let selected = self.level == level;
            h_flex()
                .id(id)
                .control(
                    accesskit::Role::Tab,
                    match count {
                        Some((count, _)) => format!("{label}, {count}"),
                        None => label.to_owned(),
                    },
                    t,
                )
                .aria_selected(selected)
                .gap(px(4.))
                .py(px(2.))
                .px(px(8.))
                .rounded(px(5.))
                .cursor_pointer()
                .when(selected, |this| this.bg(t.surface_active))
                .child(
                    div()
                        .text_size(px(11.5))
                        .when(selected, |this| this.font_weight(FontWeight::MEDIUM).text_color(t.text))
                        .when(!selected, |this| this.text_color(t.text_secondary))
                        .child(label),
                )
                .children(count.map(|(count, color)| div().text_size(px(11.)).text_color(color).child(count.to_string())))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.level = level;
                    cx.notify();
                }))
        };
        let follow = self.follow;
        h_flex()
            .flex_none()
            .w_full()
            .h(px(40.))
            .pl(px(16.))
            .pr(px(12.))
            .gap(px(8.))
            .border_b_1()
            .border_color(t.border_subtle)
            .child(
                h_flex()
                    .flex_none()
                    .p(px(2.))
                    .gap(px(2.))
                    .rounded(px(6.))
                    .bg(t.surface_subtle)
                    .child(segment("output-all", "All", None, LevelFilter::All))
                    .child(segment(
                        "output-warnings",
                        "Warnings",
                        Some((warnings, if warnings > 0 { t.yellow } else { t.text_muted })),
                        LevelFilter::Warnings,
                    ))
                    .child(segment(
                        "output-errors",
                        "Errors",
                        Some((errors, if errors > 0 { t.red } else { t.text_muted })),
                        LevelFilter::Errors,
                    )),
            )
            .child(
                crate::kit::field(t)
                    .flex_none()
                    .w(px(220.))
                    .h(px(26.))
                    .px(px(10.))
                    .gap(px(7.))
                    .rounded(px(6.))
                    .child(Icon::new(IconName::Search).size(px(14.)).text_color(t.text_faint))
                    .child(
                        div().flex_1().min_w_0().child(Input::new(&self.output_filter).appearance(false).px_0().py_0().text_size(px(12.))),
                    ),
            )
            .child(div().flex_1())
            .child(
                h_flex()
                    .id("output-follow")
                    .control(accesskit::Role::CheckBox, "Follow new lines", t)
                    .aria_toggled(if follow { accesskit::Toggled::True } else { accesskit::Toggled::False })
                    .gap(px(6.))
                    .cursor_pointer()
                    .child(
                        div()
                            .size(px(14.))
                            .rounded(px(4.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(follow, |this| this.bg(t.blue))
                            .when(!follow, |this| this.border_1().border_color(t.border_strong))
                            .when(follow, |this| this.child(Icon::new(IconName::Check).size(px(12.)).text_color(t.on_primary))),
                    )
                    .child(div().text_size(px(12.)).text_color(t.text_secondary).child("Follow new lines"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.follow = !this.follow;
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("output-copy")
                    .control(accesskit::Role::Button, "Copy the output", t)
                    .text_size(px(12.))
                    .text_color(t.text_secondary)
                    .cursor_pointer()
                    .child("Copy")
                    .on_click(cx.listener(|this, _, _, cx| {
                        // The lines shown, whole: a row cuts a long one at the pane's width.
                        let lines = this.shown_log(cx);
                        let text = copy_text(this.visible_lines(lines, cx).into_iter().map(|ix| &lines[ix]));
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                    })),
            )
            .child(
                div()
                    .id("output-clear")
                    .control(accesskit::Role::Button, "Clear", t)
                    .text_size(px(12.))
                    .text_color(t.text_secondary)
                    .cursor_pointer()
                    .child("Clear")
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.shows_debug_log(cx) {
                            this.debug_log.clear();
                            cx.notify();
                        } else {
                            this.program.update(cx, |program, cx| program.clear(cx));
                        }
                    })),
            )
            .into_any_element()
    }

    fn render_log_line(&self, ix: usize, line: &LogLine, panicking: bool, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let (level_color, text_color, fill) = match line.level {
            Some(Level::Warn) => (t.yellow, t.text, Some(with_alpha(t.yellow, 0x0f))),
            Some(Level::Error) => (t.red, t.text, Some(with_alpha(t.red, 0x0f))),
            _ if panicking || super::log::panic_place(&line.message).is_some() => (t.red, t.error_text, None),
            _ => (t.text_faint, t.text_secondary, None),
        };
        let place = line.place.clone().map(|place| {
            let label = place.label();
            let text = div().id(("log-place", ix)).flex_none().font_family(t.mono_font.clone()).text_size(px(11.5));
            match self.program.read(cx).resolve(&place.path) {
                Some(path) => text
                    .control(accesskit::Role::Link, format!("Open {label}"), t)
                    .text_color(t.blue)
                    .cursor_pointer()
                    .child(label)
                    .on_click(cx.listener(move |this, _, window, cx| this.open_place(path.clone(), place.line, window, cx))),
                // Rust's own library without its sources here: nothing to open.
                None => text
                    .text_color(t.text_muted)
                    .child(label)
                    .managed_tooltip(|window, cx| Tooltip::new(STD_SOURCE_MISSING).build(window, cx)),
            }
        });
        // A record has its time, level and target; plain output (a panic,
        // its backtrace, println!) is just its text.
        let record = line.level.is_some() || line.target.is_some();
        h_flex()
            .w_full()
            .h(px(LOG_ROW))
            .px(px(16.))
            .gap(px(10.))
            .overflow_hidden()
            .whitespace_nowrap()
            .when_some(fill, |this, fill| this.bg(fill))
            .font_family(t.mono_font.clone())
            .when(record, |this| {
                this.child(div().flex_none().text_size(px(11.5)).text_color(t.text_faint).child(line.time.clone())).child(
                    div().flex_none().w(px(40.)).text_size(px(11.5)).text_color(level_color).child(line.level.map_or("", Level::label)),
                )
            })
            .children(line.target.clone().map(|target| div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child(target)))
            .child(div().min_w_0().truncate().text_size(px(12.)).text_color(text_color).child(line.message.clone()))
            .children(place)
            .into_any_element()
    }

    /// Open a file a line or a list names: in the page's editor while
    /// debugging, else in the code view. One not where the path says is
    /// looked for in the project on the background executor.
    pub(crate) fn open_place(&mut self, path: PathBuf, line: u32, window: &mut Window, cx: &mut Context<Self>) {
        let root = self.root(cx);
        let path = if path.is_relative() { root.join(path) } else { path };
        if path.exists() {
            self.open_found(path, line, window, cx);
            return;
        }
        let found = cx.background_executor().spawn(async move { find_by_name(&root, &path).unwrap_or(path) });
        cx.spawn_in(window, async move |this, cx| {
            let path = found.await;
            let _ = this.update_in(cx, |this, window, cx| this.open_found(path, line, window, cx));
        })
        .detach();
    }

    fn open_found(&mut self, path: PathBuf, line: u32, window: &mut Window, cx: &mut Context<Self>) {
        if self.show_editor(cx) {
            self.open_file(path, line, 1, window, cx);
        } else {
            self.open_in_code(path, line, window, cx);
        }
    }

    /// "dove crashed after 2 min (exit code 101)" with the panic, Explain
    /// the crash, Open gutter.rs:88 and Run in debugger.
    fn render_crash(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let program = self.program.read(cx);
        let ProgramPhase::Ended { ended, after, panic, .. } = program.phase().clone() else {
            return div().into_any_element();
        };
        let name = program_name(program);
        let title = match super::program::ended_words(ended) {
            Some(words) => format!("{name} crashed after {} ({words})", crate::display_fmt::coarse_elapsed(after)),
            None => format!("{name} crashed after {}", crate::display_fmt::coarse_elapsed(after)),
        };
        let says = panic.as_ref().map(|panic| {
            let message = if panic.message.is_empty() { "it panicked".to_owned() } else { panic.message.to_string() };
            format!(
                "A panic in {} line {}: {message}.",
                panic.place.path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default(),
                panic.place.line
            )
        });
        let open = panic.as_ref().and_then(|panic| {
            let (path, line) = (program.resolve(&panic.place.path)?, panic.place.line);
            Some(
                Btn::new("crash-open", format!("Open {}", panic.place.label()))
                    .on_click(cx.listener(move |this, _, window, cx| this.open_place(path.clone(), line, window, cx))),
            )
        });
        let red = t.red;
        div()
            .flex_none()
            .w_full()
            .pt(px(4.))
            .px(px(16.))
            .pb(px(8.))
            .child(
                v_flex()
                    .w_full()
                    .gap(px(7.))
                    .py(px(10.))
                    .px(px(12.))
                    .rounded(px(9.))
                    .bg(with_alpha(red, 0x14))
                    .border_1()
                    .border_color(with_alpha(red, 0x59))
                    .child(h_flex().gap(px(7.)).child(Icon::new(IconName::TriangleAlert).size(px(12.)).text_color(red)).child(
                        div().text_size(px(12.5)).line_height(px(17.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(title),
                    ))
                    .children(says.map(|says| div().text_size(px(12.)).line_height(px(17.)).text_color(t.text_secondary).child(says)))
                    .child(
                        h_flex()
                            .pt(px(2.))
                            .gap(px(6.))
                            .child(ai_button("crash-explain", "Explain the crash", t).on_click(cx.listener(|this, _, window, cx| {
                                let program = this.program.read(cx);
                                let ProgramPhase::Ended { ended, panic, .. } = program.phase().clone() else { return };
                                let place = panic.as_ref().map(|panic| format!("{}:{}", panic.place.path.display(), panic.place.line));
                                let message = panic.as_ref().map(|panic| panic.message.to_string()).unwrap_or_default();
                                let output: Vec<String> =
                                    program.lines().iter().rev().take(40).rev().map(|line| line.message.to_string()).collect();
                                let prompt = give::explain_crash(
                                    &program_name(program),
                                    super::program::ended_words(ended).as_deref(),
                                    place.as_deref().map(|place| (place, message.as_str())),
                                    &output,
                                );
                                this.explain(ExplainFor::Crash, "Explain the crash".into(), prompt, cx);
                                this.show_output(OutputSource::Program, window, cx);
                            })))
                            .children(open)
                            .child(div().flex_1())
                            .child(
                                Btn::new("crash-debug", "Run in debugger")
                                    .icon(IconName::Bug)
                                    .on_click(cx.listener(|this, _, window, cx| this.debug_program(window, cx))),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// The build Run started failed: its errors as links, with fixes.
    fn render_build_failed(&mut self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let name = program_name(self.program.read(cx));
        let builds = self.builds.read(cx);
        let Some(run) = builds.run_in(self.deps.project.read(cx).root()) else { return div().into_any_element() };
        let command = run.command().clone();
        let meta = format!("{command} · {} s", run.elapsed_time().as_secs().max(1));
        let errors: Vec<Diagnostic> = run.reported().iter().filter(|diagnostic| diagnostic.severity == Severity::Error).cloned().collect();
        let root = run.root().to_path_buf();
        self.problem_list_view(format!("The build failed, so {name} didn't start"), meta, None, errors, root, command, true, t, cx)
    }

    /// A task's output: while it runs, its progress over the log; once it
    /// finished with problems, the list of them (the log behind "Show full
    /// output").
    fn render_task_output(&mut self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let builds = self.builds.read(cx);
        let Some(run) = builds.run_in(self.deps.project.read(cx).root()) else { return div().into_any_element() };
        let command = run.command().clone();
        let root = run.root().to_path_buf();
        let elapsed = run.elapsed_time();
        let who = if run.by_agent() { "started by an agent" } else { "started by you" };
        match run.outcome() {
            None => {
                let steps = run.steps();
                let header = h_flex()
                    .w_full()
                    .gap(px(8.))
                    .child(spinner(13., t.text_secondary))
                    .child(
                        div()
                            .font_family(t.mono_font.clone())
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text)
                            .child(command),
                    )
                    .child(div().text_size(px(12.)).text_color(t.text_muted).child(format!("{who} · {} s", elapsed.as_secs())))
                    .child(div().flex_1())
                    .child(red_button("task-stop", "Stop", t).on_click(|_, _, cx| crate::panes::build::stop(cx)));
                let progress = steps.map(|(done, total)| {
                    let (fraction, label) = match total {
                        Some(total) if total > 0 => (done as f32 / total as f32, format!("{done} of {total} crates")),
                        _ => (0., format!("{done} crates")),
                    };
                    h_flex()
                        .w_full()
                        .gap(px(10.))
                        .child(div().flex_1().child(progress_bar(fraction, 4., t)))
                        .child(div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child(label))
                });
                v_flex()
                    .size_full()
                    .child(v_flex().flex_none().w_full().pt(px(10.)).px(px(16.)).gap(px(6.)).child(header).children(progress))
                    .child(div().flex_1().min_h_0().w_full().child(self.build_log.clone()))
                    .into_any_element()
            }
            Some(success) => {
                let diagnostics: Vec<Diagnostic> = run
                    .reported()
                    .iter()
                    .filter(
                        |diagnostic| {
                            if success { diagnostic.severity == Severity::Warning } else { diagnostic.severity == Severity::Error }
                        },
                    )
                    .cloned()
                    .collect();
                if diagnostics.is_empty() || self.full_output {
                    let (icon, color, said) = match (success, run.was_stopped()) {
                        (true, _) => (IconName::CircleCheck, t.green, "finished"),
                        (false, true) => (IconName::Square, t.text_muted, "stopped"),
                        (false, false) => (IconName::TriangleAlert, t.red, "failed"),
                    };
                    let header = h_flex()
                        .w_full()
                        .gap(px(8.))
                        .child(Icon::new(icon).size(px(12.)).text_color(color))
                        .child(
                            div()
                                .font_family(t.mono_font.clone())
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.text)
                                .child(command.clone()),
                        )
                        .child(div().text_size(px(12.)).text_color(t.text_muted).child(format!("{said} · {} s", elapsed.as_secs().max(1))))
                        .child(div().flex_1())
                        .child(link("task-again", "Run again", t.text_secondary).on_click(cx.listener(move |this, _, _, cx| {
                            let root = this.root(cx);
                            crate::panes::build::rerun(root, cx);
                        })));
                    return v_flex()
                        .size_full()
                        .child(div().flex_none().w_full().pt(px(10.)).px(px(16.)).child(header))
                        .child(div().flex_1().min_h_0().w_full().child(self.build_log.clone()))
                        .into_any_element();
                }
                let count = diagnostics.len();
                let noun = if success { "warning" } else { "error" };
                let said = format!("finished with {count} {noun}{} · {} s", if count == 1 { "" } else { "s" }, elapsed.as_secs().max(1));
                self.problem_list_view(command.to_string(), said, Some(command.clone()), diagnostics, root, command, !success, t, cx)
            }
        }
    }

    /// A header, problems as links, "Fix with AI" / "Give to Worker" and
    /// "Show full output".
    #[allow(clippy::too_many_arguments)] // One view, told everything it shows.
    fn problem_list_view(
        &self,
        title: String,
        meta: String,
        mono_title: Option<SharedString>,
        diagnostics: Vec<Diagnostic>,
        root: PathBuf,
        command: SharedString,
        failed: bool,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let icon_color = if failed { t.red } else { t.yellow };
        let header = h_flex()
            .w_full()
            .gap(px(8.))
            .child(Icon::new(IconName::TriangleAlert).size(px(12.)).text_color(icon_color))
            .map(|this| match &mono_title {
                Some(command) => this
                    .child(
                        div()
                            .font_family(t.mono_font.clone())
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text)
                            .child(command.clone()),
                    )
                    .child(div().text_size(px(12.)).text_color(t.text_muted).child(meta.clone())),
                None => this.child(div().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(title.clone())),
            })
            .child(div().flex_1())
            .map(|this| match &mono_title {
                Some(_) => this.child(link("task-again", "Run again", t.text_secondary).on_click(cx.listener(|this, _, _, cx| {
                    let root = this.root(cx);
                    crate::panes::build::rerun(root, cx);
                }))),
                None => this.child(div().text_size(px(11.5)).text_color(t.text_muted).child(meta.clone())),
            });
        let rows = diagnostics
            .iter()
            .enumerate()
            .map(|(ix, diagnostic)| {
                // "gutter.rs:61": the file's name, as the test detail's place
                // (frame "Run tab · tests, tasks and processes", A task with
                // warnings).
                let place = diagnostic.path.as_ref().map(|path| {
                    let name = path.file_name().map_or_else(|| path.to_string_lossy(), |name| name.to_string_lossy());
                    (path.clone(), format!("{name}:{}", diagnostic.line), diagnostic.line)
                });
                h_flex()
                    .w_full()
                    .h(px(22.))
                    .gap(px(8.))
                    .child(Icon::new(IconName::TriangleAlert).size(px(12.)).text_color(icon_color))
                    .children(place.map(|(path, label, line)| {
                        div()
                            .id(("problem-place", ix))
                            .control(accesskit::Role::Link, format!("Open {label}"), t)
                            .flex_none()
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.5))
                            .text_color(t.blue)
                            .cursor_pointer()
                            .child(label)
                            .on_click(cx.listener(move |this, _, window, cx| this.open_place(path.clone(), line, window, cx)))
                    }))
                    .child(div().min_w_0().truncate().text_size(px(12.)).text_color(t.text_secondary).child(diagnostic.message.clone()))
            })
            .collect::<Vec<_>>();
        let count = diagnostics.len();
        let fix_label = if count > 1 { format!("Fix all {count} with AI") } else { "Fix with AI".to_owned() };
        let (fix_diagnostics, give_diagnostics) = (diagnostics.clone(), diagnostics);
        let (fix_root, give_root) = (root.clone(), root);
        let (fix_command, give_command) = (command.clone(), command);
        let actions = h_flex()
            .w_full()
            .pt(px(4.))
            .gap(px(6.))
            .child(ai_button("problems-fix", fix_label, t).on_click(cx.listener(move |this, _, window, cx| {
                let prompt = give::fix_problems(&fix_command, failed, &fix_diagnostics, &fix_root);
                this.hand_to_agent(prompt, None, Vec::new(), window, cx);
            })))
            .child(
                h_flex()
                    .id("problems-give")
                    .control(accesskit::Role::Button, "Give to Worker", t)
                    .flex_none()
                    .gap(px(5.))
                    .py(px(3.))
                    .px(px(9.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(t.border_strong)
                    .cursor_pointer()
                    .hover(|style| style.bg(t.surface_hover))
                    .child(role_icon(Role::Worker, 13., t))
                    .child(div().text_size(px(12.)).text_color(t.text).child("Give to Worker"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let prompt = give::fix_problems(&give_command, failed, &give_diagnostics, &give_root);
                        let target = working_task(Role::Worker, cx);
                        this.hand_to_agent(prompt, target, Vec::new(), window, cx);
                    })),
            )
            .child(div().flex_1())
            .child(link("problems-full", "Show full output", t.text_muted).on_click(cx.listener(|this, _, window, cx| {
                this.full_output = true;
                this.output = OutputSource::Task;
                this.show_tab(BottomTab::Output, window, cx);
            })));
        v_flex()
            .size_full()
            .py(px(12.))
            .px(px(16.))
            .gap(px(8.))
            .child(header)
            .child(v_flex().w_full().gap(px(1.)).children(rows))
            .child(actions)
            .into_any_element()
    }

    /// A background process's output.
    fn render_process_output(&self, key: u64, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let background = self.background.read(cx);
        let Some(process) = background.get(key) else {
            return empty_state(IconName::Terminal, "It ended", "That process has stopped and its output is gone.".into(), t);
        };
        let lines: Vec<AnyElement> = process
            .lines
            .iter()
            .rev()
            .take(500)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .map(|line| div().w_full().truncate().text_color(t.text_secondary).child(line.clone()).into_any_element())
            .collect();
        let state = match process.status {
            super::background::Status::Running => "running".to_owned(),
            super::background::Status::Stopped => "stopped".to_owned(),
            super::background::Status::Exited(ended) => match super::program::ended_words(ended) {
                Some(words) => format!("exited with {words}"),
                None => "exited".to_owned(),
            },
        };
        let who = if process.by_agent() { " · started by an agent" } else { "" };
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .flex_none()
                    .w_full()
                    .pt(px(10.))
                    .px(px(16.))
                    .gap(px(8.))
                    .child(
                        div()
                            .font_family(t.mono_font.clone())
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text)
                            .child(process.command.clone()),
                    )
                    .child(div().text_size(px(12.)).text_color(t.text_muted).child(format!("pid {} · {state}{who}", process.pid))),
            )
            .child(div().id(("process-output", key as usize)).flex_1().min_h_0().w_full().overflow_y_scroll().child(
                v_flex().w_full().py(px(10.)).px(px(16.)).gap(px(3.)).font_family(t.mono_font.clone()).text_size(px(12.)).children(lines),
            ))
            .into_any_element()
    }

    // Tests.

    /// The selected test's result ("A failed test"), or the run's summary.
    fn render_tests_tab(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let store = self.tests.read(cx);
        let selected = self.selected_test.as_ref().and_then(|(project, id)| {
            let entry = store.entry(project)?;
            let ix = entry.case(id)?;
            Some((entry, ix))
        });
        let Some((entry, ix)) = selected else {
            let counts = store.counts();
            if store.is_running() {
                let (done, planned) = store.progress().unwrap_or((0, 0));
                return v_flex()
                    .size_full()
                    .py(px(12.))
                    .px(px(16.))
                    .gap(px(8.))
                    .child(h_flex().gap(px(8.)).child(spinner(13., t.text_secondary)).child(
                        div().text_size(px(12.5)).text_color(t.text).child(if planned > 0 {
                            format!("Running tests · {done} of {planned}")
                        } else {
                            format!("Running tests · {done} done")
                        }),
                    ))
                    .child(progress_bar(if planned > 0 { done as f32 / planned as f32 } else { 0. }, 4., t))
                    .into_any_element();
            }
            if counts.total == 0 {
                return empty_state(
                    IconName::FlaskConical,
                    "No test results yet",
                    "Run the tests from the list, or a test from its row.".into(),
                    t,
                );
            }
            let failed = counts.failed;
            return v_flex()
                .size_full()
                .py(px(12.))
                .px(px(16.))
                .gap(px(8.))
                .child(
                    h_flex()
                        .gap(px(8.))
                        .child(
                            Icon::new(if failed > 0 { IconName::TriangleAlert } else { IconName::CircleCheck })
                                .size(px(12.))
                                .text_color(if failed > 0 { t.red } else { t.green }),
                        )
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.text)
                                .child(format!("{} passed · {} failed", counts.passed, failed)),
                        )
                        .children(store.last_duration.map(|duration| {
                            div()
                                .text_size(px(12.))
                                .text_color(t.text_muted)
                                .child(format!("in {}", crate::panes::tests::format::duration(duration)))
                        })),
                )
                .child(div().text_size(px(12.)).text_color(t.text_muted).child("Pick a test in the list to see its result."))
                .into_any_element();
        };
        let case = &entry.cases[ix];
        let state = entry.states[ix];
        let result = entry.results[ix].clone();
        let name: SharedString = case.name.rsplit("::").next().unwrap_or(&case.name).to_owned().into();
        let failure = result.as_ref().and_then(|result| result.failure.clone());
        let duration = result.as_ref().and_then(|result| result.duration);
        let said = match state {
            State::Failed => duration.map_or_else(
                || "failed".to_owned(),
                |duration| format!("failed after {}", crate::panes::tests::format::duration(duration)),
            ),
            State::Passed => duration
                .map_or_else(|| "passed".to_owned(), |duration| format!("passed in {}", crate::panes::tests::format::duration(duration))),
            State::Running => "running".to_owned(),
            State::Queued => "waiting to run".to_owned(),
            State::Skipped => "skipped".to_owned(),
            State::NotRun => "not run yet".to_owned(),
        };
        let place = failure.as_ref().and_then(|failure| failure.location.clone()).or_else(|| case.location.clone());
        let place_link = place.clone().map(|place| {
            let label =
                format!("{}:{}", place.path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default(), place.line);
            div()
                .id("test-place")
                .control(accesskit::Role::Link, format!("Open {label}"), t)
                .flex_none()
                .font_family(t.mono_font.clone())
                .text_size(px(11.5))
                .text_color(t.blue)
                .cursor_pointer()
                .child(label)
                .on_click(cx.listener(move |this, _, window, cx| this.open_place(place.path.clone(), place.line, window, cx)))
        });
        let (icon, color) = match state {
            State::Failed => (IconName::TriangleAlert, t.red),
            State::Passed => (IconName::CircleCheck, t.green),
            _ => (IconName::Circle, t.text_muted),
        };
        let header = h_flex()
            .w_full()
            .gap(px(8.))
            .child(Icon::new(icon).size(px(12.)).text_color(color))
            .child(
                div()
                    .font_family(t.mono_font.clone())
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.text)
                    .child(name.clone()),
            )
            .child(div().text_size(px(12.)).text_color(t.text_muted).child(said))
            .child(div().flex_1())
            .children(place_link);
        let message = failure.as_ref().map(|failure| {
            div()
                .w_full()
                .font_family(t.mono_font.clone())
                .text_size(px(12.))
                .line_height(px(17.))
                .text_color(t.error_text)
                .child(crate::panes::tests::format::first_line(&failure.message).to_owned())
        });
        let compare =
            failure.as_ref().and_then(|failure| Some((failure.expected.clone()?, failure.actual.clone()?))).map(|(expected, actual)| {
                let card = |label: &'static str, value: String, color: Hsla, fill: Hsla| {
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(3.))
                        .py(px(8.))
                        .px(px(10.))
                        .rounded(px(7.))
                        .bg(fill)
                        .child(div().text_size(px(11.5)).text_color(t.text_muted).child(label))
                        .child(div().truncate().font_family(t.mono_font.clone()).text_size(px(12.5)).text_color(color).child(value))
                };
                h_flex().w_full().gap(px(10.)).child(card("Expected", expected, t.green, with_alpha(t.green, 0x12))).child(card(
                    "Got",
                    actual,
                    t.red,
                    with_alpha(t.red, 0x12),
                ))
            });
        let fixing = self.fixing(&entry.key, &case.id, cx);
        let (project_key, case_id) = (entry.key.clone(), case.id.clone());
        let prompt = crate::panes::tests::detail::agent_prompt(
            &entry.project.name,
            &entry.project.root,
            case,
            result.as_deref(),
            entry.command.as_deref(),
        );
        let (fix_prompt, give_prompt) = (prompt.clone(), prompt);
        let (fix_key, give_key) = ((project_key.clone(), case_id.clone()), (project_key.clone(), case_id.clone()));
        let (debug_project, debug_case) = (entry.project.clone(), case.clone());
        let actions = (state == State::Failed).then(|| {
            h_flex()
                .w_full()
                .gap(px(6.))
                .child(ai_button("test-fix", "Fix with AI", t).on_click(cx.listener(move |this, _, window, cx| {
                    this.hand_to_agent(fix_prompt.clone(), None, vec![fix_key.clone()], window, cx);
                })))
                .child(Btn::new("test-give", "Give to Tester").icon(IconName::FlaskConical).on_click(cx.listener(
                    move |this, _, window, cx| {
                        let target = working_task(Role::Tester, cx);
                        this.hand_to_agent(give_prompt.clone(), target, vec![give_key.clone()], window, cx);
                    },
                )))
                .child(Btn::new("test-debug", "Debug this test").icon(IconName::Bug).on_click(cx.listener(move |this, _, window, cx| {
                    crate::panes::tests::debug::start(debug_project.clone(), debug_case.clone(), this.workspace(), window, cx);
                    this.show_tab(BottomTab::Console, window, cx);
                })))
                .child(div().flex_1())
                .when(fixing, |this| this.child(div().text_size(px(11.5)).text_color(t.text_muted).child("Tester is already fixing this")))
        });
        let rerun = (state != State::Failed).then(|| {
            h_flex().child(Btn::new("test-rerun", "Run this test").icon(IconName::Play).on_click(cx.listener(move |this, _, _, cx| {
                let request = Request::Cases(project_key.clone(), vec![case_id.clone()]);
                this.tests.update(cx, |store, cx| store.run(request, cx));
            })))
        });
        let output: Vec<AnyElement> = result
            .as_ref()
            .map(|result| {
                result
                    .output
                    .iter()
                    .rev()
                    .take(200)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .map(|line| div().w_full().truncate().text_color(t.text_muted).child(line.clone()).into_any_element())
                    .collect()
            })
            .unwrap_or_default();
        div()
            .id("test-result")
            .size_full()
            .overflow_y_scroll()
            .child(
                v_flex()
                    .w_full()
                    .py(px(10.))
                    .px(px(16.))
                    .gap(px(8.))
                    .child(header)
                    .children(message)
                    .children(compare)
                    .children(actions)
                    .children(rerun)
                    .when(!output.is_empty(), |this| {
                        this.child(
                            v_flex().w_full().pt(px(4.)).gap(px(3.)).font_family(t.mono_font.clone()).text_size(px(12.)).children(output),
                        )
                    }),
            )
            .into_any_element()
    }

    /// What "Give this run to an agent" and the warnings' explanation read.
    pub(crate) fn run_snapshot(&self, cx: &App) -> give::RunSnapshot {
        let program = self.program.read(cx);
        let reading = program.history.last().copied();
        let running_for = match program.phase() {
            ProgramPhase::Running { started, .. } => Some(crate::display_fmt::format_spaced_elapsed(started.elapsed())),
            _ => None,
        };
        give::RunSnapshot {
            program: program_name(program).to_string(),
            pid: program.pid(),
            running_for,
            cpu: reading.map(|reading| reading.cpu),
            memory: reading.map(|reading| super::stats::memory_label(reading.memory)),
            warnings: self
                .shown_log(cx)
                .iter()
                .filter(|line| line.is_warning())
                .rev()
                .take(20)
                .map(|line| match &line.place {
                    Some(place) => format!("{} ({})", line.message, place.label()),
                    None => line.message.to_string(),
                })
                .collect(),
            output: self
                .shown_log(cx)
                .iter()
                .rev()
                .take(60)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .map(|line| line.message.to_string())
                .collect(),
        }
    }
}

/// The program's name: Run's target ("dove" of "dove · debug build").
pub(crate) fn program_name(program: &Program) -> SharedString {
    let label = program.label();
    label.split(" · ").next().map(|name| SharedString::from(name.to_owned())).unwrap_or_else(|| label.clone())
}

/// One line of the debug console.
fn console_line(kind: LineKind, text: SharedString, t: &Tokens) -> AnyElement {
    let row = h_flex().w_full().min_h(px(16.)).gap(px(6.));
    match kind {
        LineKind::Input => row.child(div().flex_none().text_color(t.blue).child("› ")).child(div().text_color(t.text).child(text)),
        LineKind::Value(kind) => row.child(div().text_color(value_color(kind, t)).child(text)),
        LineKind::Error => row.child(div().text_color(t.red).child(text)),
        LineKind::Stderr => row.child(div().text_color(t.error_text).child(text)),
        LineKind::Stdout => row.child(div().text_color(t.text_secondary).child(text)),
        // The stops dove reports ("Breakpoint hit · gutter.rs:47 · thread 'main'")
        // stand out; the rest of what dove and the adapter say is muted.
        LineKind::Info if debugger::store::is_stop_line(&text) => row.child(div().text_color(t.yellow).child(text)),
        LineKind::Info => row.child(div().text_color(t.text_muted).child(text)),
    }
    .into_any_element()
}

/// An icon tile, a title and a line, centred.
pub(crate) fn empty_state(icon: IconName, title: &'static str, text: String, t: &Tokens) -> AnyElement {
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .child(
            v_flex()
                .items_center()
                .gap(px(10.))
                .py(px(28.))
                .px(px(20.))
                .child(empty_icon(icon, 13., t))
                .child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(title))
                .child(div().w(px(260.)).text_center().text_size(px(12.5)).line_height(px(18.)).text_color(t.text_muted).child(text)),
        )
        .into_any_element()
}

/// The outline AI chip ("Explain this state").
fn outline_ai(id: &'static str, label: &'static str, t: &Tokens) -> Stateful<Div> {
    let purple = t.purple;
    h_flex()
        .id(id)
        .control(accesskit::Role::Button, label, t)
        .flex_none()
        .gap(px(5.))
        .py(px(3.))
        .pl(px(7.))
        .pr(px(8.))
        .rounded(px(6.))
        .border_1()
        .border_color(with_alpha(purple, 0x59))
        .cursor_pointer()
        .hover(move |style| style.bg(with_alpha(purple, 0x14)))
        .text_size(px(12.))
        .text_color(purple)
        .child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(purple))
        .child(label)
}

/// An outline button with a red label and square ("Stop").
fn red_button(id: &'static str, label: &'static str, t: &Tokens) -> Stateful<Div> {
    h_flex()
        .id(id)
        .control(accesskit::Role::Button, label, t)
        .flex_none()
        .gap(px(5.))
        .py(px(3.))
        .px(px(10.))
        .rounded(px(6.))
        .border_1()
        .border_color(t.border_strong)
        .cursor_pointer()
        .hover(|style| style.bg(t.surface_hover))
        .text_size(px(12.))
        .text_color(t.red)
        .child(Icon::new(IconName::Square).size(px(13.)).text_color(t.red))
        .child(label)
}

/// A text link.
fn link(id: &'static str, label: &'static str, color: Hsla) -> Stateful<Div> {
    div()
        .id(id)
        .role(accesskit::Role::Link)
        .aria_label(label)
        .flex_none()
        .text_size(px(12.))
        .text_color(color)
        .cursor_pointer()
        .child(label)
}

/// The task to hand work to: a live one with an agent in `role`, else the
/// newest live one; `None`: a new task.
pub(crate) fn working_task(role: Role, cx: &App) -> Option<WeakEntity<crate::agents::AgentSession>> {
    let tasks = crate::tasks::tasks(cx);
    let live = |task: &&crate::tasks::TaskSummary| task.session.read(cx).is_live();
    tasks
        .iter()
        .filter(live)
        .find(|task| task.agents.iter().any(|agent| agent.role == role))
        .or_else(|| tasks.iter().find(live))
        .map(|task| task.session.downgrade())
}

/// A file the output names by a path relative to somewhere else (the
/// crate's folder): the one under `root` whose path ends the same way.
fn find_by_name(root: &std::path::Path, path: &std::path::Path) -> Option<PathBuf> {
    let name = path.file_name()?;
    let tail: Vec<_> = path.components().collect();
    ignore::WalkBuilder::new(root)
        .max_depth(Some(8))
        .build()
        .flatten()
        .map(|entry| entry.into_path())
        .filter(|candidate| candidate.file_name() == Some(name))
        .find(|candidate| {
            let components: Vec<_> = candidate.components().collect();
            components.len() >= tail.len() && components[components.len() - tail.len()..] == tail[..]
        })
}

/// Output lines as text to copy: a record with its time, level and target
/// before its message, plain output as it came; each line whole.
fn copy_text<'a>(lines: impl Iterator<Item = &'a LogLine>) -> String {
    let mut text = String::new();
    for line in lines {
        if line.level.is_some() || line.target.is_some() {
            text.push_str(&line.time);
            text.push(' ');
            if let Some(level) = line.level {
                text.push_str(level.label());
                text.push(' ');
            }
            if let Some(target) = &line.target {
                text.push_str(target);
                text.push(' ');
            }
        }
        text.push_str(&line.message);
        text.push('\n');
    }
    text
}

/// The file a split puts beside the one in front (`active` of `count`):
/// the one opened before it, or after it when it is the first; `None`
/// with fewer than two.
fn split_partner(count: usize, active: usize) -> Option<usize> {
    if count < 2 || active >= count {
        return None;
    }
    Some(if active > 0 { active - 1 } else { 1 })
}

/// The library a file outside the project belongs to, by the folder that
/// holds its `src`: "gpui" of `…/registry/src/…/gpui-0.2.1/src/app.rs`,
/// "std" of `/rustc/…/library/std/src/panicking.rs`.
fn library_name(path: &std::path::Path) -> Option<String> {
    let parts: Vec<String> = path.components().map(|part| part.as_os_str().to_string_lossy().into_owned()).collect();
    let src = parts.iter().rposition(|part| part == "src")?;
    let folder = parts.get(src.checked_sub(1)?)?;
    // A crate from a registry is "name-1.2.3": drop the version.
    let name = match folder.rfind('-') {
        Some(dash) if folder[dash + 1..].starts_with(|c: char| c.is_ascii_digit()) => &folder[..dash],
        _ => folder.as_str(),
    };
    (!name.is_empty()).then(|| name.to_owned())
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn a_library_is_named_by_the_folder_over_its_src() {
        let registry = std::path::Path::new("/home/me/.cargo/registry/src/index.crates.io-6f17d22bba15001f/gpui-0.2.1/src/app.rs");
        assert_eq!(library_name(registry).as_deref(), Some("gpui"));
        let std = std::path::Path::new("/rustc/90b35a6239c/library/std/src/panicking.rs");
        assert_eq!(library_name(std).as_deref(), Some("std"));
        let git = std::path::Path::new("/home/me/.cargo/git/checkouts/zed-a1b2/c3d4/crates/gpui-macros/src/lib.rs");
        assert_eq!(library_name(git).as_deref(), Some("gpui-macros"));
        assert_eq!(library_name(std::path::Path::new("/usr/include/stdio.h")), None);
    }

    #[test]
    fn a_split_pairs_the_file_in_front_with_the_one_before() {
        assert_eq!(split_partner(1, 0), None);
        assert_eq!(split_partner(3, 2), Some(1));
        assert_eq!(split_partner(3, 0), Some(1));
        assert_eq!(split_partner(2, 5), None);
    }

    #[test]
    fn copied_output_keeps_each_line_whole() {
        let long = format!("{{\"data\": \"{}\"}}", "x".repeat(5000));
        let lines = [super::super::log::parse(&long, "12:00:00.000", false), super::super::log::parse("done", "12:00:01.000", false)];
        let text = copy_text(lines.iter());
        assert_eq!(text, format!("{long}\ndone\n"));
    }
}
