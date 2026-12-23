//! The Run view's right column. While the debugger is paused: where
//! ("Paused here · thread main"), the frame's variables, the watches, the
//! call stack, the breakpoints and "Give this state to an agent". While the
//! debugged program runs: why there is nothing to show, with Pause. While
//! the program Run started runs: its pid and age, CPU and memory with their
//! sparklines, threads and handles, its warnings so far, and attaching the
//! debugger, recording a profile or giving the run to an agent.

use std::{collections::HashMap, time::Duration};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    input::{Input, InputState},
    tooltip::{ManagedTooltipExt as _, Tooltip},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    BottomTab, Give, OutputSource, RunPage, give,
    program::Phase as ProgramPhase,
    sidebar::empty_icon,
    stats::{self, SAMPLES},
};
use crate::{
    agents::AgentSession,
    kit::{Btn, Control as _, MenuItem, Role},
    panes::debug::{
        self as debugger,
        condition::{ConditionEditor, ConditionEvent},
        model::BreakpointField,
        store::{Phase as DebugPhase, VarRow},
    },
    theme::{Tokens, tokens, with_alpha},
};

/// The inspector's collapsible sections.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Section {
    Variables,
    Watch,
    Stack,
    Breakpoints,
}

/// A row's chevron box and the indent per level.
const CHEVRON: f32 = 12.;
const INDENT: f32 = 14.;

impl RunPage {
    pub(crate) fn render_inspector(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let t = tokens(cx);
        let store = self.debug.read(cx);
        let body = match store.phase() {
            DebugPhase::Live(live) if live.is_paused() => self.render_paused(&t, window, cx),
            DebugPhase::Live(_) => self.render_debug_running(&t, cx),
            _ => match self.program.read(cx).phase() {
                ProgramPhase::Running { .. } => self.render_process(&t, cx),
                _ => return None,
            },
        };
        let condition = self.condition.as_ref().map(|(editor, _)| debugger::condition::overlay(editor, cx).into_any_element());
        Some(div().relative().size_full().bg(t.chrome_bg).child(body).children(condition).into_any_element())
    }

    // Paused.

    fn render_paused(&mut self, t: &Tokens, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let store = self.debug.read(cx);
        let thread = store.live().and_then(|live| live.thread_long());
        // Values that changed since the last stop show in yellow.
        if store.stops() != self.values_stop {
            self.values_stop = store.stops();
            self.previous_values = std::mem::take(&mut self.current_values);
        }
        let variables = store.local_rows();
        let watches = store.watch_rows();
        for row in variables.iter().chain(watches.iter()) {
            self.current_values.insert(row.key.clone(), row.value.clone());
        }
        let header = h_flex()
            .flex_none()
            .w_full()
            .h(px(44.))
            .pl(px(14.))
            .pr(px(12.))
            .gap(px(8.))
            .border_b_1()
            .border_color(t.border_subtle)
            .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Paused here"))
            .children(thread.map(|thread| div().text_size(px(12.)).text_color(t.text_muted).child(format!("thread {thread}"))))
            .child(div().flex_1())
            .child(
                h_flex()
                    .id("inspector-explain")
                    .control(accesskit::Role::Button, "Explain this state", t)
                    .gap(px(5.))
                    .cursor_pointer()
                    .child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(t.purple))
                    .child(div().text_size(px(12.)).text_color(t.purple).child("Explain"))
                    .on_click(cx.listener(|this, _, window, cx| this.explain_state(window, cx))),
            );
        let no_locals = store.no_locals();
        let mut content = v_flex().w_full();
        // Variables.
        content = content.child(self.section_header(Section::Variables, "VARIABLES".into(), None, t, cx));
        if !self.closed_sections.contains(&Section::Variables) {
            let rows: Vec<AnyElement> =
                variables.iter().enumerate().map(|(ix, row)| self.var_row(("var", ix), row, t, window, cx)).collect();
            let empty = rows.is_empty().then(|| {
                div().px(px(20.)).py(px(4.)).text_size(px(12.)).text_color(t.text_muted).child(if no_locals {
                    "No variables of its own in this frame"
                } else {
                    "Reading…"
                })
            });
            content = content.child(v_flex().w_full().px(px(6.)).gap(px(1.)).children(rows).children(empty));
        }
        // Watch.
        let add = div()
            .id("watch-add")
            .control(accesskit::Role::Button, "Add a watch", t)
            .text_size(px(11.5))
            .text_color(t.blue)
            .cursor_pointer()
            .child("+ Add")
            .on_click(cx.listener(|this, _, window, cx| {
                // The header under it would fold the section again.
                cx.stop_propagation();
                this.adding_watch = true;
                this.closed_sections.remove(&Section::Watch);
                // The input is drawn on the next frame; focus it then.
                let input = this.watch_input.clone();
                window.defer(cx, move |window, cx| input.update(cx, |input, cx| input.focus(window, cx)));
                cx.notify();
            }));
        content = content.child(self.section_header(Section::Watch, "WATCH".into(), Some(add.into_any_element()), t, cx));
        if !self.closed_sections.contains(&Section::Watch) {
            let rows: Vec<AnyElement> =
                watches.iter().enumerate().map(|(ix, row)| self.var_row(("watch", ix), row, t, window, cx)).collect();
            let adding = self.adding_watch.then(|| self.render_add_watch(&variables, t, cx));
            content = content.child(v_flex().w_full().px(px(6.)).gap(px(1.)).children(rows).children(adding));
        }
        // Call stack.
        content = content.child(self.section_header(Section::Stack, "CALL STACK".into(), None, t, cx));
        if !self.closed_sections.contains(&Section::Stack) {
            content = content.child(self.render_stack(t, cx));
        }
        // Breakpoints.
        let store = self.debug.read(cx);
        let count = store.breakpoints().len() + store.live().map_or(0, |live| live.watchpoints.len());
        content = content.child(self.section_header(Section::Breakpoints, format!("BREAKPOINTS · {count}").into(), None, t, cx));
        if !self.closed_sections.contains(&Section::Breakpoints) {
            content = content.child(self.render_breakpoints(t, cx));
        }
        // An agent's session: its chat, where each move shows.
        let give = match debugger::driver::agent(self.debug.read(cx), cx).filter(|agent| !agent.taken) {
            Some(agent) => chat_footer(agent, t),
            None => self.render_give_footer("Give this state to an agent", false, t, cx),
        };
        v_flex()
            .size_full()
            .child(header)
            .child(div().id("inspector-scroll").flex_1().min_h_0().overflow_y_scroll().child(content.pb(px(8.))))
            .child(give)
            .into_any_element()
    }

    fn section_header(
        &self,
        section: Section,
        label: SharedString,
        trailing: Option<AnyElement>,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open = !self.closed_sections.contains(&section);
        h_flex()
            .id(("inspector-section", section as usize))
            .control(accesskit::Role::Button, label.clone(), t)
            .aria_expanded(open)
            .w_full()
            .pt(px(12.))
            .px(px(14.))
            .pb(px(5.))
            .gap(px(6.))
            .cursor_pointer()
            .child(Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight }).size(px(14.)).text_color(t.text_muted))
            .child(div().text_size(px(10.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text_muted).child(label))
            .child(div().flex_1())
            .children(trailing)
            .on_click(cx.listener(move |this, _, _, cx| {
                if !this.closed_sections.remove(&section) {
                    this.closed_sections.insert(section);
                }
                cx.notify();
            }))
            .into_any_element()
    }

    /// A variable or watch row: name = value, its type at the right.
    fn var_row(&self, id: (&'static str, usize), row: &VarRow, t: &Tokens, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let ix = id.1;
        if row.header {
            let header = row.clone();
            return h_flex()
                .id(("var-scope", ix))
                .control(accesskit::Role::TreeItem, row.name.clone(), t)
                .aria_expanded(row.expanded)
                .w_full()
                .h(px(24.))
                .pl(px(14.))
                .pr(px(10.))
                .gap(px(6.))
                .rounded(px(5.))
                .cursor_pointer()
                .hover(|style| style.bg(t.surface_hover))
                .child(
                    Icon::new(if row.expanded { IconName::ChevronDown } else { IconName::ChevronRight })
                        .size(px(12.))
                        .text_color(t.text_muted),
                )
                .child(div().text_size(px(12.)).text_color(t.text_secondary).child(row.name.clone()))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let header = header.clone();
                    this.debug.update(cx, |store, cx| store.toggle_row(&header, cx));
                }))
                .into_any_element();
        }
        let selected = self.selected_var.as_ref() == Some(&row.key);
        let changed = self.previous_values.get(&row.key).is_some_and(|old| *old != row.value);
        let expandable = row.reference > 0;
        let editing = self.setting.as_ref().filter(|(setting, _)| setting.key == row.key).map(|(_, input)| input.clone());
        let chevron = div().flex_none().w(px(CHEVRON)).flex().justify_center().when(expandable, |this| {
            this.child(
                Icon::new(if row.expanded { IconName::ChevronDown } else { IconName::ChevronRight }).size(px(12.)).text_color(t.text_muted),
            )
        });
        let value: AnyElement = match editing {
            Some(input) => div()
                .flex_1()
                .min_w_0()
                .px(px(4.))
                .rounded(px(4.))
                .bg(t.input_bg)
                .border_1()
                .border_color(t.blue)
                .child(Input::new(&input).appearance(false).px_0().py_0().text_size(px(12.)).font_family(t.mono_font.clone()))
                .into_any_element(),
            None => div()
                .min_w_0()
                .truncate()
                .font_family(t.mono_font.clone())
                .text_size(px(12.))
                .text_color(if changed { t.yellow } else { t.text })
                .child(row.value.clone())
                .into_any_element(),
        };
        let toggle = row.clone();
        let menu_row = row.clone();
        let _ = window;
        h_flex()
            .id(id)
            .control(accesskit::Role::TreeItem, format!("{} = {}", row.name, row.value), t)
            .aria_selected(selected)
            .when(expandable, |this| this.aria_expanded(row.expanded))
            .w_full()
            .h(px(24.))
            .pl(px(14. + INDENT * row.depth as f32))
            .pr(px(10.))
            .gap(px(6.))
            .rounded(px(5.))
            .cursor_pointer()
            .when(selected, |this| this.bg(with_alpha(t.blue, 0x24)))
            .when(!selected, |this| this.hover(|style| style.bg(t.surface_hover)))
            .child(chevron)
            .child(
                div()
                    .flex_none()
                    .max_w(px(160.))
                    .truncate()
                    .font_family(t.mono_font.clone())
                    .text_size(px(12.))
                    .text_color(t.syntax.keyword)
                    .child(row.name.clone()),
            )
            .child(div().flex_none().font_family(t.mono_font.clone()).text_size(px(12.)).text_color(t.text_faint).child("="))
            .child(value)
            .child(div().flex_1())
            .children(
                row.type_
                    .clone()
                    .map(|type_| div().flex_none().max_w(px(110.)).truncate().text_size(px(11.)).text_color(t.text_faint).child(type_)),
            )
            .when_some(row.tooltip.clone(), |this, tooltip| {
                this.managed_tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.selected_var = Some(toggle.key.clone());
                if toggle.reference > 0 {
                    let row = toggle.clone();
                    this.debug.update(cx, |store, cx| store.toggle_row(&row, cx));
                }
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.selected_var = Some(menu_row.key.clone());
                    this.open_variable_menu(menu_row.clone(), event.position, window, cx);
                }),
            )
            .into_any_element()
    }

    /// Copy value, Copy as expression, Add to watch, Set value…, and Ask AI
    /// about this value.
    fn open_variable_menu(&mut self, row: VarRow, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        let value = row.value.to_string();
        let expression = row.expression.clone().map(|expression| expression.to_string()).unwrap_or_else(|| row.name.to_string());
        let mut items = vec![MenuItem::new("Copy value").icon(IconName::Copy).on_select({
            let value = value.clone();
            move |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(value.clone()))
        })];
        items.push(MenuItem::new("Copy as expression").on_select({
            let expression = expression.clone();
            move |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(expression.clone()))
        }));
        if let Some(watch) = row.watch.filter(|_| row.depth == 0) {
            let remove = this.clone();
            items.push(MenuItem::new("Remove watch").icon(IconName::EyeOff).on_select(move |_, cx| {
                let _ = remove.update(cx, |this, cx| this.debug.update(cx, |store, cx| store.remove_watch(watch, cx)));
            }));
        } else {
            let add = this.clone();
            let watched = expression.clone();
            items.push(MenuItem::new("Add to watch").icon(IconName::Eye).on_select(move |_, cx| {
                let watched = watched.clone();
                let _ = add.update(cx, |this, cx| this.debug.update(cx, |store, cx| store.add_watch(watched, cx)));
            }));
        }
        if row.parent > 0 && self.debug.read(cx).can_set_values() {
            let set = this.clone();
            let editing = row.clone();
            items.push(MenuItem::new("Set value…").icon(IconName::Pencil).on_select(move |window, cx| {
                let editing = editing.clone();
                let _ = set.update(cx, |this, cx| this.start_setting(editing, window, cx));
            }));
        }
        let unavailable = self.debug.read(cx).watch_changes_unavailable();
        let watched = this.clone();
        let watched_row = row.clone();
        let mut stop = MenuItem::new("Stop when it changes").icon(IconName::Bug).disabled(unavailable.is_some());
        if let Some(reason) = unavailable {
            stop = stop.detail(reason);
        }
        items.push(stop.on_select(move |_, cx| {
            let row = watched_row.clone();
            let _ = watched.update(cx, |this, cx| this.debug.update(cx, |store, cx| store.stop_when_changes(&row, cx)));
        }));
        items.push(MenuItem::separator());
        let ask = this;
        let asked = row.name.clone();
        items.push(MenuItem::new("Ask AI about this value").ai().on_select(move |window, cx| {
            let asked = asked.clone();
            let _ = ask.update(cx, |this, cx| {
                let Some(paused) = this.paused_snapshot(cx) else { return };
                this.show_tab(BottomTab::Console, window, cx);
                let question = format!("What is `{asked}` here, and is its value what it should be?");
                let prompt = give::explain_paused(&paused, Some(&question));
                this.explain(super::ExplainFor::State, format!("Ask AI about {asked}").into(), prompt, cx);
            });
        }));
        // The design opens it over the variables, its right edge 30px past
        // the pointer and its top 10px below it, 240 wide.
        self.open_menu_at(items, point(position.x + px(30.), position.y + px(10.)), Anchor::TopRight, 240., window, cx);
    }

    fn start_setting(&mut self, row: VarRow, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| InputState::new(window, cx).default_value(row.value.to_string()));
        input.update(cx, |input, cx| input.focus(window, cx));
        let subscription =
            cx.subscribe_in(&input, window, |this, input, event: &gpui_kit::component::input::InputEvent, _, cx| match event {
                gpui_kit::component::input::InputEvent::PressEnter { .. } => {
                    let value = input.read(cx).value().to_string();
                    if let Some((row, _)) = this.setting.take() {
                        this.debug.update(cx, |store, cx| store.set_value(&row, value, cx));
                    }
                    this.setting_subscription = None;
                    cx.notify();
                }
                gpui_kit::component::input::InputEvent::Blur => {
                    this.setting = None;
                    this.setting_subscription = None;
                    cx.notify();
                }
                _ => {}
            });
        self.setting = Some((row, input));
        self.setting_subscription = Some(subscription);
        cx.notify();
    }

    /// The watch field with suggestions from what is in scope.
    fn render_add_watch(&self, variables: &[VarRow], t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let typed = self.watch_input.read(cx).value().trim().to_owned();
        let suggestions = watch_suggestions(&typed, variables);
        let rows = suggestions.into_iter().enumerate().map(|(ix, (expression, type_))| {
            let chosen = expression.clone();
            h_flex()
                .id(("watch-suggestion", ix))
                .control(accesskit::Role::ListItem, expression.clone(), t)
                .aria_selected(ix == 0)
                .w_full()
                .h(px(24.))
                .px(px(8.))
                .gap(px(6.))
                .rounded(px(5.))
                .when(ix == 0, |this| this.bg(with_alpha(t.blue, 0x24)))
                .cursor_pointer()
                .hover(|style| style.bg(t.surface_hover))
                .child(div().truncate().font_family(t.mono_font.clone()).text_size(px(12.)).text_color(t.syntax.keyword).child(expression))
                .child(div().flex_1())
                .children(type_.map(|type_| div().flex_none().text_size(px(11.)).text_color(t.text_faint).child(type_)))
                .on_click(cx.listener(move |this, _, window, cx| {
                    let expression = chosen.to_string();
                    this.watch_input.update(cx, |input, cx| input.set_value("", window, cx));
                    this.adding_watch = false;
                    this.debug.update(cx, |store, cx| store.add_watch(expression, cx));
                    cx.notify();
                }))
        });
        v_flex()
            .w_full()
            .gap(px(4.))
            .pt(px(2.))
            .child(
                div()
                    .w_full()
                    .h(px(26.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .rounded(px(6.))
                    .bg(t.input_bg)
                    .border_1()
                    .border_color(t.blue)
                    .child(
                        Input::new(&self.watch_input).appearance(false).px_0().py_0().text_size(px(12.)).font_family(t.mono_font.clone()),
                    ),
            )
            .child(
                v_flex()
                    .w_full()
                    .when(!typed.is_empty(), |this| {
                        this.p(px(4.)).rounded(px(8.)).bg(t.raised_bg).border_1().border_color(t.border_default)
                    })
                    .children(rows),
            )
            .into_any_element()
    }

    fn render_stack(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let store = self.debug.read(cx);
        let Some(live) = store.live() else { return div().into_any_element() };
        let root = self.root(cx);
        // The runtime's frames under the program's `main` (std's
        // `lang_start` and the OS's) fold away with those without source.
        let below_main = live
            .frames
            .iter()
            .position(|frame| frame.name == "main" || frame.name.ends_with("::main"))
            .map_or(live.frames.len(), |ix| ix + 1);
        let has_source: Vec<bool> =
            (0..live.frames.len()).map(|ix| ix < below_main && live.code.get(ix).is_some_and(|code| code.is_file())).collect();
        let items =
            if self.all_frames { (0..live.frames.len()).map(StackItem::Frame).collect() } else { fold_frames(&has_source, live.frame) };
        let fold = |start: usize, count: usize| {
            h_flex()
                .id(("stack-fold", start))
                .w_full()
                .h(px(26.))
                .pl(px(34.))
                .pr(px(10.))
                .rounded(px(5.))
                .cursor_pointer()
                .hover(|style| style.bg(t.surface_hover))
                .text_size(px(11.5))
                .text_color(t.text_faint)
                .map(|this| {
                    let text = match (start >= below_main, count) {
                        (true, 1) => "1 runtime frame".to_owned(),
                        (true, _) => format!("{count} runtime frames"),
                        (false, 1) => "1 frame without source".to_owned(),
                        (false, _) => format!("{count} frames without source"),
                    };
                    this.control(accesskit::Role::Button, format!("Show {text}"), t).child(text)
                })
                .managed_tooltip(|window, cx| Tooltip::new("Show them").build(window, cx))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.all_frames = true;
                    cx.notify();
                }))
                .into_any_element()
        };
        let frame_row = |ix: usize| {
            let frame = &live.frames[ix];
            // Where it stopped keeps its yellow row and arrow; a frame picked
            // above or below it shows grey (frame "Run tab · debugger", Pick
            // a frame in the call stack).
            let stopped = ix == live.stop_frame;
            let picked = ix == live.frame && !stopped;
            let code = live.code.get(ix);
            let yours = code.is_some_and(|code| code.path().is_some_and(|path| path.starts_with(&root)));
            let place = frame.source.as_ref().and_then(|source| source.path.as_deref()).map(|path| {
                let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
                format!("{name}:{}", frame.line)
            });
            let name: SharedString = if ix == 0 || yours { short_frame(&frame.name).into() } else { frame.name.clone().into() };
            h_flex()
                .id(("stack-frame", ix))
                .control(
                    accesskit::Role::ListItem,
                    match &place {
                        Some(place) => format!("{name}, {place}"),
                        None => name.to_string(),
                    },
                    t,
                )
                .aria_selected(ix == live.frame)
                .w_full()
                .h(px(26.))
                .pl(px(14.))
                .pr(px(10.))
                .gap(px(7.))
                .rounded(px(5.))
                .cursor_pointer()
                .when(stopped, |this| this.bg(with_alpha(t.yellow, 0x1f)))
                .when(picked, |this| this.bg(t.surface_active))
                .when(!stopped && !picked, |this| this.hover(|style| style.bg(t.surface_hover)))
                .child(
                    div()
                        .flex_none()
                        .w(px(13.))
                        .when(stopped, |this| this.child(Icon::new(IconName::ArrowRight).size(px(13.)).text_color(t.yellow))),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_family(t.mono_font.clone())
                        .text_size(px(12.))
                        .text_color(if yours || stopped { t.text } else { t.text_muted })
                        .child(name),
                )
                .child(div().flex_1())
                .children(place.map(|place| {
                    div().flex_none().font_family(t.mono_font.clone()).text_size(px(11.)).text_color(t.text_muted).child(place)
                }))
                .on_click(cx.listener(move |this, _, _, cx| this.debug.update(cx, |store, cx| store.select_frame(ix, cx))))
                .into_any_element()
        };
        let rows: Vec<AnyElement> = items
            .into_iter()
            .map(|item| match item {
                StackItem::Frame(ix) => frame_row(ix),
                StackItem::Fold { start, count } => fold(start, count),
            })
            .collect();
        let more = live.total_frames.map(|total| {
            div()
                .pl(px(34.))
                .py(px(4.))
                .text_size(px(11.5))
                .text_color(t.text_muted)
                .child(format!("{} more", total as usize - live.frames.len()))
        });
        v_flex().w_full().px(px(6.)).gap(px(1.)).children(rows).children(more).into_any_element()
    }

    fn render_breakpoints(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let store = self.debug.read(cx);
        let rows: Vec<AnyElement> = store
            .breakpoints()
            .iter()
            .enumerate()
            .map(|(ix, spec)| {
                let name: SharedString = spec.path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default().into();
                let mut detail = format!("line {}", spec.line);
                if let Some(condition) = &spec.condition {
                    detail.push_str(&format!(" · when {condition}"));
                }
                if let Some(hits) = &spec.hit_condition {
                    detail.push_str(&format!(" · hit {hits}"));
                }
                if let Some(message) = &spec.log_message {
                    detail.push_str(&format!(" · logs \"{message}\""));
                }
                let verified = store.status_of(spec).is_none_or(|status| status.verified);
                let dot = div()
                    .flex_none()
                    .size(px(9.))
                    .rounded_full()
                    .when(spec.enabled && verified, |this| this.bg(t.red))
                    .when(!spec.enabled || !verified, |this| this.border_1().border_color(if spec.enabled { t.red } else { t.text_faint }));
                let (path, line) = (spec.path.clone(), spec.line);
                let menu_spec = spec.clone();
                h_flex()
                    .id(("breakpoint", ix))
                    .control(accesskit::Role::ListItem, format!("Breakpoint in {name}, {detail}"), t)
                    .w_full()
                    .h(px(24.))
                    .pl(px(14.))
                    .pr(px(10.))
                    .gap(px(8.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .hover(|style| style.bg(t.surface_hover))
                    .child(dot)
                    .child(div().flex_none().text_size(px(12.)).text_color(if spec.enabled { t.text } else { t.text_muted }).child(name))
                    .child(div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(detail))
                    .on_click(cx.listener(move |this, _, window, cx| this.open_file(path.clone(), line, 1, window, cx)))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                            this.open_breakpoint_menu(menu_spec.clone(), event.position, window, cx)
                        }),
                    )
                    .into_any_element()
            })
            .collect();
        // "Stop when it changes": the values watched this session.
        let watchpoints = store.live().map(|live| live.watchpoints.clone()).unwrap_or_default();
        let watch_rows = watchpoints.into_iter().enumerate().map(|(ix, watchpoint)| {
            let group = SharedString::from(format!("watchpoint-{ix}"));
            let verified = watchpoint.verified != Some(false);
            h_flex()
                .id(("watchpoint", ix))
                .group(group.clone())
                .w_full()
                .h(px(24.))
                .pl(px(14.))
                .pr(px(10.))
                .gap(px(8.))
                .rounded(px(5.))
                .hover(|style| style.bg(t.surface_hover))
                .child(
                    div()
                        .flex_none()
                        .size(px(9.))
                        .rounded_full()
                        .when(verified, |this| this.bg(t.red))
                        .when(!verified, |this| this.border_1().border_color(t.red)),
                )
                .child(
                    div().flex_none().font_family(t.mono_font.clone()).text_size(px(12.)).text_color(t.text).child(watchpoint.name.clone()),
                )
                .child(div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child("when it changes"))
                .child(div().flex_1())
                .child(
                    div()
                        .id(("watchpoint-remove", ix))
                        .control(accesskit::Role::Button, format!("Remove the watchpoint on {}", watchpoint.name), t)
                        .flex_none()
                        .size(px(16.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(4.))
                        .invisible()
                        .group_hover(group, |style| style.visible())
                        .hover(|style| style.bg(t.surface_hover))
                        .child(Icon::new(IconName::X).size(px(12.)).text_color(t.text_muted))
                        .on_click(cx.listener(move |this, _, _, cx| this.debug.update(cx, |store, cx| store.remove_watchpoint(ix, cx)))),
                )
                .into_any_element()
        });
        let mut rows = rows;
        rows.extend(watch_rows);
        let empty = rows.is_empty().then(|| {
            div().px(px(20.)).py(px(4.)).text_size(px(12.)).text_color(t.text_muted).child("Click the gutter, or press F9 on a line")
        });
        v_flex().w_full().px(px(6.)).pb(px(8.)).gap(px(1.)).children(rows).children(empty).into_any_element()
    }

    /// Edit condition…, Log a message instead, Disable, Remove, and the
    /// same for every breakpoint.
    fn open_breakpoint_menu(
        &mut self,
        spec: debugger::model::BreakpointSpec,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let this = cx.weak_entity();
        let count = self.debug.read(cx).breakpoints().len();
        let (condition, log) = (this.clone(), this.clone());
        let (condition_spec, log_spec) = (spec.clone(), spec.clone());
        let (enable_path, remove_path) = (spec.path.clone(), spec.path.clone());
        let (line, enabled) = (spec.line, spec.enabled);
        let items = vec![
            MenuItem::new("Edit condition…").icon(IconName::Funnel).on_select(move |window, cx| {
                let spec = condition_spec.clone();
                let _ = condition.update(cx, |this, cx| this.edit_condition(&spec, BreakpointField::Condition, position, window, cx));
            }),
            MenuItem::new("Log a message instead").icon(IconName::SquareTerminal).on_select(move |window, cx| {
                let spec = log_spec.clone();
                let _ = log.update(cx, |this, cx| this.edit_condition(&spec, BreakpointField::LogMessage, position, window, cx));
            }),
            MenuItem::new(if enabled { "Disable" } else { "Enable" }).icon(IconName::Power).on_select(move |_, cx| {
                let path = enable_path.clone();
                debugger::store(cx).update(cx, |store, cx| store.set_enabled(&path, line, !enabled, cx));
            }),
            MenuItem::new("Remove").icon(IconName::X).kbd("F9").on_select(move |_, cx| {
                let path = remove_path.clone();
                debugger::store(cx).update(cx, |store, cx| store.remove_breakpoint(&path, line, cx));
            }),
            MenuItem::separator(),
            MenuItem::new("Disable all breakpoints").on_select(|_, cx| {
                let store = debugger::store(cx);
                let all: Vec<_> = store.read(cx).breakpoints().iter().map(|spec| (spec.path.clone(), spec.line)).collect();
                store.update(cx, |store, cx| {
                    for (path, line) in all {
                        store.set_enabled(&path, line, false, cx);
                    }
                });
            }),
            MenuItem::new("Remove all breakpoints").detail(count.to_string()).on_select(|_, cx| {
                debugger::store(cx).update(cx, |store, cx| store.remove_all_breakpoints(cx));
            }),
        ];
        self.open_menu(items, position, 230., window, cx);
    }

    fn edit_condition(
        &mut self,
        spec: &debugger::model::BreakpointSpec,
        field: BreakpointField,
        anchor: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let editor = cx.new(|cx| ConditionEditor::new(spec.path.clone(), spec.line, field, anchor, window, cx));
        let subscription = cx.subscribe(&editor, |this, _, ConditionEvent::Closed, cx| {
            this.condition = None;
            cx.notify();
        });
        self.condition = Some((editor, subscription));
        cx.notify();
    }

    /// The footer that opens "Send this paused state to" (or the run's).
    fn render_give_footer(&self, label: &'static str, run: bool, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let popover = self.give.as_ref().filter(|give| give.run == run).map(|give| self.render_give(give, t, cx));
        div()
            .relative()
            .flex_none()
            .w_full()
            .child(
                h_flex()
                    .id(if run { "give-run" } else { "give-state" })
                    .control(accesskit::Role::Button, label, t)
                    .aria_expanded(popover.is_some())
                    .w_full()
                    .pt(px(10.))
                    .px(px(14.))
                    .pb(px(12.))
                    .gap(px(8.))
                    .border_t_1()
                    .border_color(t.border_subtle)
                    .cursor_pointer()
                    .hover(|style| style.bg(t.surface_hover))
                    .child(Icon::new(IconName::Bot).size(px(19.)).text_color(t.text_secondary))
                    .child(div().text_size(px(12.5)).text_color(t.text).child(label))
                    .child(div().flex_1())
                    .child(Icon::new(IconName::ChevronRight).size(px(12.)).text_color(t.text_muted))
                    .on_click(cx.listener(move |this, _, window, cx| this.open_give(run, window, cx))),
            )
            .children(popover)
            .into_any_element()
    }

    fn open_give(&mut self, run: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.give.as_ref().is_some_and(|give| give.run == run) {
            self.give = None;
            cx.notify();
            return;
        }
        let question =
            cx.new(|cx| InputState::new(window, cx).placeholder(if run { "What should it look at?" } else { "What do you want to know?" }));
        question.update(cx, |input, cx| input.focus(window, cx));
        let subscription = cx.subscribe_in(&question, window, |this, _, event: &gpui_kit::component::input::InputEvent, window, cx| {
            if let gpui_kit::component::input::InputEvent::PressEnter { .. } = event {
                this.send_give(window, cx);
            }
        });
        let target = live_tasks(cx).first().map(|(session, _)| session.downgrade());
        self.give = Some(Give { run, target, question, _subscription: subscription });
        cx.notify();
    }

    fn send_give(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(give) = self.give.take() else { return };
        let question = give.question.read(cx).value().to_string();
        let prompt = if give.run {
            give::give_run(&self.run_snapshot(cx))
                + &if question.trim().is_empty() { String::new() } else { format!("\n\nMy question: {}", question.trim()) }
        } else {
            match self.paused_snapshot(cx) {
                Some(paused) => give::give_paused(&paused, &question),
                None => return,
            }
        };
        self.hand_to_agent(prompt, give.target, Vec::new(), window, cx);
    }

    /// "Send this paused state to": the live tasks' agents, or a new task,
    /// what goes with it, the question, Cancel and Send.
    fn render_give(&self, give: &Give, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let tasks = live_tasks(cx);
        let radio = |selected: bool| {
            div()
                .flex_none()
                .size(px(14.))
                .rounded_full()
                .border_1()
                .border_color(if selected { t.blue } else { t.surface_step(0.251) })
                .flex()
                .items_center()
                .justify_center()
                .when(selected, |this| this.child(div().size(px(6.)).rounded_full().bg(t.blue)))
        };
        let current = give.target.as_ref().and_then(WeakEntity::upgrade).map(|session| session.entity_id());
        let mut choices: Vec<AnyElement> = tasks
            .iter()
            .take(3)
            .enumerate()
            .map(|(ix, (session, role))| {
                let selected = current == Some(session.entity_id());
                let title = crate::tasks::title(session.read(cx));
                let weak = session.downgrade();
                h_flex()
                    .id(("give-task", ix))
                    .control(accesskit::Role::RadioButton, format!("{}, in {title}", role.label()), t)
                    .aria_toggled(if selected { accesskit::Toggled::True } else { accesskit::Toggled::False })
                    .w_full()
                    .py(px(5.))
                    .gap(px(8.))
                    .cursor_pointer()
                    .child(radio(selected))
                    .child(div().flex_none().text_size(px(12.5)).text_color(t.text).child(role.label()))
                    .child(div().truncate().text_size(px(11.5)).text_color(t.text_muted).child(format!("in {title}")))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(give) = this.give.as_mut() {
                            give.target = Some(weak.clone());
                        }
                        cx.notify();
                    }))
                    .into_any_element()
            })
            .collect();
        choices.push(
            h_flex()
                .id("give-new")
                .control(accesskit::Role::RadioButton, "A new task", t)
                .aria_toggled(if current.is_none() { accesskit::Toggled::True } else { accesskit::Toggled::False })
                .w_full()
                .py(px(5.))
                .gap(px(8.))
                .cursor_pointer()
                .child(radio(current.is_none()))
                .child(div().text_size(px(12.5)).text_color(t.text).child("A new task"))
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(give) = this.give.as_mut() {
                        give.target = None;
                    }
                    cx.notify();
                }))
                .into_any_element(),
        );
        let includes = if give.run {
            let program = self.program.read(cx);
            let warnings = program.warnings();
            format!("{} · CPU and memory · {warnings} warnings · its output", super::centre::program_name(program))
        } else {
            self.paused_snapshot(cx).map(|paused| paused.includes()).unwrap_or_default()
        };
        let title = if give.run { "Send this run to" } else { "Send this paused state to" };
        // Above the footer, 320 wide (frame "Run tab · debugger", Give this
        // state to an agent: its bottom at y 746). Its box here ends 35px
        // under the footer's top; 90 more clears it as the design's
        // (measured).
        div()
            .absolute()
            .bottom(px(35. + 90.))
            .left(px(10.))
            .w(px(320.))
            .child(
                crate::kit::popover(t)
                    .w_full()
                    .px(px(14.))
                    .py(px(12.))
                    .gap(px(10.))
                    .occlude()
                    .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(title))
                    .child(v_flex().w_full().children(choices))
                    .child(
                        v_flex()
                            .w_full()
                            .px(px(10.))
                            .py(px(8.))
                            .gap(px(4.))
                            .rounded(px(7.))
                            .bg(t.surface_subtle)
                            .child(div().text_size(px(11.5)).text_color(t.text_muted).child("Includes"))
                            .child(div().text_size(px(12.)).line_height(px(17.)).text_color(t.text_secondary).child(includes)),
                    )
                    .child(
                        div()
                            .w_full()
                            .px(px(9.))
                            // 32 tall as the design's; the input's own
                            // height is more than its line.
                            .h(px(32.))
                            .flex()
                            .items_center()
                            .rounded(px(7.))
                            .bg(t.input_bg)
                            .border(px(1.5))
                            .border_color(t.blue)
                            .child(Input::new(&give.question).appearance(false).px_0().py_0().text_size(px(12.5))),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .h(px(23.))
                            .gap(px(6.))
                            .child(div().flex_1())
                            // 12px text, as the design's: the kit's default size.
                            .child(Btn::new("give-cancel", "Cancel").on_click(cx.listener(|this, _, _, cx| {
                                this.give = None;
                                cx.notify();
                            })))
                            .child(
                                Btn::new("give-send", "Send")
                                    .primary()
                                    .on_click(cx.listener(|this, _, window, cx| this.send_give(window, cx))),
                            ),
                    ),
            )
            .into_any_element()
    }

    // The debugged program runs.

    fn render_debug_running(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let store = self.debug.read(cx);
        let watches = store.watch_rows();
        let header = h_flex()
            .flex_none()
            .w_full()
            .h(px(44.))
            .px(px(14.))
            .gap(px(8.))
            .border_b_1()
            .border_color(t.border_subtle)
            .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Variables"))
            .child(div().flex_1())
            .child(div().text_size(px(12.)).text_color(t.green).child("running"));
        let empty = v_flex()
            .w_full()
            .items_center()
            .gap(px(10.))
            .pt(px(34.))
            .px(px(16.))
            .pb(px(14.))
            .child(empty_icon(IconName::Pause, 14., t))
            .child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Nothing to show while running"))
            .child(
                div()
                    .w(px(240.))
                    .text_center()
                    .text_size(px(12.5))
                    .line_height(px(18.))
                    .text_color(t.text_muted)
                    .child("Variables and the call stack appear when the program pauses."),
            )
            .child(
                h_flex()
                    .pt(px(4.))
                    .gap(px(8.))
                    .child(
                        Btn::new("debug-pause", "Pause")
                            .icon(IconName::Pause)
                            .on_click(|_, window, cx| window.dispatch_action(Box::new(debugger::PauseDebugging), cx)),
                    )
                    .child(div().font_family(t.mono_font.clone()).text_size(px(11.)).text_color(t.text_faint).child("F6")),
            )
            .child(div().text_size(px(11.5)).text_color(t.text_muted).child("or add a breakpoint in the code"));
        let watch = (!watches.is_empty()).then(|| {
            v_flex()
                .w_full()
                .child(
                    h_flex()
                        .w_full()
                        .pt(px(14.))
                        .px(px(14.))
                        .pb(px(6.))
                        .border_t_1()
                        .border_color(t.border_subtle)
                        .child(crate::kit::section_label(format!("WATCH · {}", watches.len()), t.text_muted)),
                )
                .children(watches.iter().filter(|row| row.depth == 0).map(|row| {
                    h_flex()
                        .w_full()
                        .h(px(24.))
                        .px(px(14.))
                        .gap(px(6.))
                        .child(
                            div()
                                .truncate()
                                .font_family(t.mono_font.clone())
                                .text_size(px(12.))
                                .text_color(t.syntax.keyword)
                                .child(row.name.clone()),
                        )
                        .child(div().flex_1())
                        .child(div().flex_none().text_size(px(11.5)).text_color(t.text_faint).child("needs a pause"))
                }))
        });
        v_flex().size_full().child(header).child(empty).children(watch).into_any_element()
    }

    // The program Run started.

    fn render_process(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let program = self.program.read(cx);
        let ProgramPhase::Running { pid, started } = program.phase().clone() else {
            return div().into_any_element();
        };
        let history = &program.history;
        let last = history.last().copied().unwrap_or_default();
        let header = h_flex()
            .flex_none()
            .w_full()
            .h(px(44.))
            .px(px(14.))
            .gap(px(8.))
            .border_b_1()
            .border_color(t.border_subtle)
            .child(div().flex_none().size(px(8.)).rounded_full().bg(t.green))
            .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Running"))
            .child(div().font_family(t.mono_font.clone()).text_size(px(11.5)).text_color(t.text_muted).child(format!("pid {pid}")))
            .child(div().flex_1())
            .child(div().text_size(px(12.)).text_color(t.text_muted).child(uptime(started.elapsed())));
        let cpu: Vec<f32> = history.readings.iter().map(|reading| reading.cpu).collect();
        let memory: Vec<f32> = history.readings.iter().map(|reading| reading.memory as f32).collect();
        let stat = |label: &'static str, value: String, values: Vec<f32>, color: Hsla, floor: f32| {
            v_flex()
                .flex_none()
                .w_full()
                .py(px(10.))
                .px(px(14.))
                .gap(px(6.))
                .border_b_1()
                .border_color(t.border_subtle)
                .child(
                    h_flex()
                        .w_full()
                        .child(div().text_size(px(12.)).text_color(t.text_muted).child(label))
                        .child(div().flex_1())
                        .child(div().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(value)),
                )
                .child(sparkline(values, color, floor))
        };
        let figure = |label: &'static str, value: String| {
            v_flex()
                .gap(px(2.))
                .child(div().text_size(px(11.5)).text_color(t.text_muted).child(label))
                .child(div().text_size(px(13.)).text_color(t.text).child(value))
        };
        let more = (last.threads.is_some() || last.handles.is_some()).then(|| {
            h_flex()
                .flex_none()
                .w_full()
                .py(px(10.))
                .px(px(14.))
                .gap(px(16.))
                .border_b_1()
                .border_color(t.border_subtle)
                .children(last.threads.map(|threads| figure("Threads", threads.to_string())))
                .children(last.handles.map(|handles| figure(stats::handles_label(), handles.to_string())))
        });
        let warnings: Vec<_> = program.lines().iter().filter(|line| line.is_warning()).collect();
        // The newest six, in the order they came (as the design lists them).
        let warning_rows = warnings.iter().skip(warnings.len().saturating_sub(6)).enumerate().map(|(ix, line)| {
            let place = line.place.clone();
            let detail = match &place {
                Some(place) => format!("{} · {}", place.label(), &line.time[..line.time.len().min(8)]),
                None => line.time[..line.time.len().min(8)].to_owned(),
            };
            h_flex()
                .id(("process-warning", ix))
                .control(accesskit::Role::Button, format!("{}, {detail}", line.message), t)
                .w_full()
                .items_start()
                .gap(px(7.))
                .cursor_pointer()
                .child(div().pt(px(2.)).child(Icon::new(IconName::TriangleAlert).size(px(12.)).text_color(t.yellow)))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.))
                        .child(div().truncate().text_size(px(12.5)).text_color(t.text).child(line.message.clone()))
                        .child(div().font_family(t.mono_font.clone()).text_size(px(11.)).text_color(t.blue).child(detail)),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    let target = place.as_ref().and_then(|place| Some((this.program.read(cx).resolve(&place.path)?, place.line)));
                    match target {
                        Some((path, line)) => this.open_place(path, line, window, cx),
                        // No place, or one whose file isn't here: the warnings in the output.
                        None => {
                            this.level = super::LevelFilter::Warnings;
                            this.show_output(OutputSource::Program, window, cx);
                        }
                    }
                }))
        });
        let warnings_section = (!warnings.is_empty()).then(|| {
            v_flex()
                .w_full()
                .child(
                    h_flex()
                        .w_full()
                        .pt(px(14.))
                        .px(px(14.))
                        .pb(px(6.))
                        .child(crate::kit::section_label(format!("WARNINGS SO FAR · {}", warnings.len()), t.yellow)),
                )
                .child(v_flex().w_full().px(px(14.)).pb(px(6.)).gap(px(6.)).children(warning_rows))
        });
        let action = |id: &'static str, icon: IconName, size: f32, label: &'static str, hint: &'static str| {
            h_flex()
                .id(id)
                .control(accesskit::Role::Button, label, t)
                .w_full()
                .gap(px(8.))
                .cursor_pointer()
                .child(Icon::new(icon).size(px(size)).text_color(t.text_secondary))
                .child(div().text_size(px(12.5)).text_color(t.text).child(label))
                .child(div().flex_1())
                .child(div().text_size(px(11.5)).text_color(t.text_muted).child(hint))
        };
        let name = program.label().split(" · ").next().unwrap_or_default().to_owned();
        let actions = v_flex()
            .flex_none()
            .w_full()
            .pt(px(12.))
            .px(px(14.))
            .gap(px(8.))
            .border_t_1()
            .border_color(t.border_subtle)
            .child(action("process-attach", IconName::Bug, 15., "Attach the debugger", "keeps it running").on_click(cx.listener(
                move |_, _, window, cx| {
                    let process = dove_dap::process::ProcessInfo { pid, name: name.clone(), exe: None, command: String::new(), memory: 0 };
                    let handle = window.window_handle();
                    debugger::store(cx).update(cx, |store, cx| store.attach(&process, Some(handle), cx));
                },
            )))
            .child(
                action("process-profile", IconName::Timer, 15., "Record a 10 s profile", "CPU and memory")
                    .on_click(cx.listener(move |this, _, window, cx| this.record_profile(pid, window, cx))),
            );
        v_flex()
            .size_full()
            .child(header)
            // Scaled to the busiest second, at least a fifth of a core, so a
            // quiet program's line moves without filling the box.
            .child(stat("CPU", format!("{:.0}%", last.cpu), cpu, t.blue, 20.))
            .child(stat("Memory", stats::memory_label(last.memory), memory, t.teal, 0.))
            .children(more)
            .child(div().id("process-scroll").flex_1().min_h_0().overflow_y_scroll().children(warnings_section))
            .child(actions)
            .child(self.render_give_footer_flat("Give this run to an agent", t, cx))
            .into_any_element()
    }

    /// The run's footer row (no border: it sits under the actions).
    fn render_give_footer_flat(&self, label: &'static str, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let popover = self.give.as_ref().filter(|give| give.run).map(|give| self.render_give(give, t, cx));
        div()
            .relative()
            .flex_none()
            .w_full()
            .child(
                h_flex()
                    .id("give-run")
                    .control(accesskit::Role::Button, label, t)
                    .aria_expanded(popover.is_some())
                    .w_full()
                    .pt(px(8.))
                    .px(px(14.))
                    .pb(px(12.))
                    .gap(px(8.))
                    .cursor_pointer()
                    .child(Icon::new(IconName::Bot).size(px(19.)).text_color(t.text_secondary))
                    .child(div().text_size(px(12.5)).text_color(t.text).child(label))
                    .child(div().flex_1())
                    .child(Icon::new(IconName::ChevronRight).size(px(12.)).text_color(t.text_muted))
                    .on_click(cx.listener(|this, _, window, cx| this.open_give(true, window, cx))),
            )
            .children(popover)
            .into_any_element()
    }

    /// Record 10 seconds of the program with the profiler, then show it.
    fn record_profile(&mut self, pid: u32, window: &mut Window, cx: &mut Context<Self>) {
        let root = self.root(cx);
        let name = self.program.read(cx).label().to_string();
        let profiler = crate::panes::profiler::store(cx);
        profiler.update(cx, |profiler, cx| profiler.request(root, crate::panes::profiler::Request::Attach { pid, name }, cx));
        window.dispatch_action(Box::new(crate::actions::ShowProfiler), cx);
        cx.spawn(async move |_, cx| {
            cx.background_executor().timer(Duration::from_secs(10)).await;
            // Only this recording: another may have started in those 10 s.
            profiler.update(cx, |profiler, cx| {
                if profiler.records_pid(pid) {
                    profiler.stop(cx);
                }
            });
        })
        .detach();
    }
}

/// "Open Tester's chat", in place of the give footer while an agent drives
/// the session.
fn chat_footer(agent: debugger::driver::Agent, t: &Tokens) -> AnyElement {
    let label = format!("Open {}'s chat", agent.name);
    let hover = t.surface_hover;
    h_flex()
        .id("inspector-agent-chat")
        .control(accesskit::Role::Link, label.clone(), t)
        .flex_none()
        .w_full()
        .pt(px(10.))
        .px(px(14.))
        .pb(px(12.))
        .gap(px(8.))
        .border_t_1()
        .border_color(t.border_subtle)
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .child(Icon::new(IconName::Bot).size(px(19.)).text_color(t.text_secondary))
        .child(div().text_size(px(12.5)).text_color(t.text).child(label))
        .child(div().flex_1())
        .child(Icon::new(IconName::ChevronRight).size(px(12.)).text_color(t.text_muted))
        .on_click(move |_, window, cx| debugger::driver::open_chat(&agent.who, window, cx))
        .into_any_element()
}

/// The live tasks, newest first, each with the role it would be handed to.
fn live_tasks(cx: &App) -> Vec<(Entity<AgentSession>, Role)> {
    crate::tasks::tasks(cx)
        .into_iter()
        .filter(|task| task.session.read(cx).is_live())
        .map(|task| {
            let role = task
                .agents
                .iter()
                .map(|agent| agent.role)
                .find(|role| *role == Role::Worker)
                .or_else(|| task.agents.first().map(|agent| agent.role))
                .unwrap_or(Role::Worker);
            (task.session, role)
        })
        .collect()
}

/// "2m 14s", "45s", "1h 03m".
pub(crate) fn uptime(elapsed: Duration) -> String {
    let secs = elapsed.as_secs();
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m {:02}s", secs / 60, secs % 60),
        _ => format!("{}h {:02}m", secs / 3600, (secs % 3600) / 60),
    }
}

/// `spawn::{closure}` for `dove_git::gutter::GutterWatcher::spawn::{{closure}}`:
/// the function and what it is in, without the module path. Generic
/// arguments are left out, and a closure reads `{closure}` however the
/// debugger spells it (`{{closure}}`, `{closure#0}`, PDB's `closure$0`);
/// PDB's `impl$0` segments go too.
fn short_frame(name: &str) -> String {
    let mut plain = String::with_capacity(name.len());
    let mut depth = 0usize;
    for ch in name.chars() {
        match ch {
            '<' => depth += 1,
            '>' => depth = depth.saturating_sub(1),
            _ if depth == 0 => plain.push(ch),
            _ => {}
        }
    }
    let parts: Vec<&str> = plain
        .split("::")
        .filter(|part| !part.is_empty() && !is_numbered(part, "impl"))
        .map(|part| if is_closure(part) { "{closure}" } else { part })
        .collect();
    if parts.len() <= 2 {
        return parts.join("::");
    }
    let keep = if parts.last().is_some_and(|last| last.starts_with('{')) { 2 } else { 1 };
    parts[parts.len() - keep..].join("::")
}

/// `closure$0`, `impl$2`: a PDB name for something nameless.
fn is_numbered(part: &str, what: &str) -> bool {
    part.strip_prefix(what)
        .and_then(|rest| rest.strip_prefix('$'))
        .is_some_and(|number| !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()))
}

/// A closure's frame, as rustc's demangler or a PDB names it.
fn is_closure(part: &str) -> bool {
    part == "{{closure}}" || part == "{closure}" || part.starts_with("{closure#") || is_numbered(part, "closure")
}

/// The expressions in scope that start with `typed`: the variables' own
/// and their open members' (as the adapter names them), with their types.
fn watch_suggestions(typed: &str, variables: &[VarRow]) -> Vec<(SharedString, Option<SharedString>)> {
    if typed.is_empty() {
        return Vec::new();
    }
    let mut seen: HashMap<SharedString, ()> = HashMap::new();
    variables
        .iter()
        .filter(|row| !row.header)
        .filter_map(|row| {
            let expression = row.expression.clone().unwrap_or_else(|| row.name.clone());
            (expression.starts_with(typed) && seen.insert(expression.clone(), ()).is_none()).then(|| (expression, row.type_.clone()))
        })
        .take(3)
        .collect()
}

/// A sparkline of `values` (oldest first), 30px tall, filling the width.
fn sparkline(values: Vec<f32>, color: Hsla, floor: f32) -> Div {
    let line = canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let width = f32::from(bounds.size.width);
            let height = 26.;
            let points = stats::spark_points(&values, width, height, floor);
            if points.len() < 2 {
                return;
            }
            let mut path = PathBuilder::stroke(px(1.5));
            let origin = bounds.origin + point(px(0.), px(2.));
            path.move_to(origin + point(px(points[0].0), px(points[0].1)));
            for (x, y) in &points[1..] {
                path.line_to(origin + point(px(*x), px(*y)));
            }
            if let Ok(path) = path.build() {
                window.paint_path(path, color);
            }
        },
    )
    .size_full();
    let _ = SAMPLES;
    div().w_full().h(px(30.)).child(line)
}

/// A call stack row: a frame, or a run of frames without source folded
/// into one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StackItem {
    Frame(usize),
    Fold { start: usize, count: usize },
}

/// The call stack's rows: each frame with source, and each run of frames
/// without (the runtime's, the system's) folded, the `selected` one kept.
fn fold_frames(has_source: &[bool], selected: usize) -> Vec<StackItem> {
    let mut items = Vec::new();
    let mut run: Option<(usize, usize)> = None;
    for (ix, source) in has_source.iter().enumerate() {
        if *source || ix == selected {
            if let Some((start, count)) = run.take() {
                items.push(StackItem::Fold { start, count });
            }
            items.push(StackItem::Frame(ix));
        } else {
            let (_, count) = run.get_or_insert((ix, 0));
            *count += 1;
        }
    }
    if let Some((start, count)) = run {
        items.push(StackItem::Fold { start, count });
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings gpui's `test` macro; keep the built-in one.
    use core::prelude::v1::test;

    #[test]
    fn frames_read_without_their_module_path() {
        assert_eq!(short_frame("dove_git::gutter::GutterWatcher::spawn::{{closure}}"), "spawn::{closure}");
        assert_eq!(short_frame("dove::main"), "dove::main");
        assert_eq!(short_frame("tokio::runtime::task::poll"), "poll");
        // How lldb names them from a PDB on Windows.
        assert_eq!(short_frame("dove_git::gutter::impl$0::spawn::closure$0"), "spawn::{closure}");
        assert_eq!(short_frame("dove_git::app::App::spawn<dove_git::gutter::impl$0::spawn::closure_env$0>"), "spawn");
        assert_eq!(short_frame("dove_git::gutter::EditStream::settled::{closure#0}"), "settled::{closure}");
        assert_eq!(short_frame("std::rt::lang_start<()>"), "lang_start");
    }

    #[test]
    fn frames_without_source_fold_into_one_row() {
        let source = [true, true, false, false, false, true, false];
        assert_eq!(
            fold_frames(&source, 0),
            vec![
                StackItem::Frame(0),
                StackItem::Frame(1),
                StackItem::Fold { start: 2, count: 3 },
                StackItem::Frame(5),
                StackItem::Fold { start: 6, count: 1 }
            ]
        );
        // The picked frame shows even without source.
        assert_eq!(
            fold_frames(&source, 3),
            vec![
                StackItem::Frame(0),
                StackItem::Frame(1),
                StackItem::Fold { start: 2, count: 1 },
                StackItem::Frame(3),
                StackItem::Fold { start: 4, count: 1 },
                StackItem::Frame(5),
                StackItem::Fold { start: 6, count: 1 }
            ]
        );
    }

    #[test]
    fn uptime_reads_like_a_clock() {
        assert_eq!(uptime(Duration::from_secs(134)), "2m 14s");
        assert_eq!(uptime(Duration::from_secs(45)), "45s");
        assert_eq!(uptime(Duration::from_secs(3780)), "1h 03m");
    }

    #[test]
    fn suggestions_come_from_what_is_in_scope() {
        let row = |name: &str, expression: Option<&str>, type_: &str| VarRow {
            key: name.to_owned().into(),
            depth: 0,
            name: name.to_owned().into(),
            type_: Some(type_.to_owned().into()),
            value: "".into(),
            tooltip: None,
            kind: crate::panes::debug::model::ValueKind::Other,
            reference: 0,
            expanded: false,
            loading: false,
            header: false,
            watch: None,
            parent: 1,
            expression: expression.map(|expression| expression.to_owned().into()),
        };
        let rows = [
            row("timer", Some("self.timer"), "Timer"),
            row("deadline", Some("self.timer.deadline"), "Option<Instant>"),
            row("debounce", None, "Duration"),
        ];
        let found: Vec<String> = watch_suggestions("self.ti", &rows).into_iter().map(|(expression, _)| expression.to_string()).collect();
        assert_eq!(found, ["self.timer", "self.timer.deadline"]);
        assert_eq!(watch_suggestions("deb", &rows)[0].1.as_deref(), Some("Duration"));
        assert!(watch_suggestions("", &rows).is_empty());
    }
}
