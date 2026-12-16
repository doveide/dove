//! The bottom tabs of a session (frame C3): Registers (two columns, what
//! changed since the last stop lit, with the memory beside them), Memory
//! (hex at an expression, the bytes the paused line names lit), Stack (the
//! words at the stack pointer, those pointing into code named), Breakpoints
//! and Console.

use dove_binary::wire::debug::{self, Memory, StackWord, diff_registers, memory_rows, stack_words};
use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::model::{Debugger, Phase};
use crate::{
    kit::Control as _,
    pages::binary::bottom::Tool,
    theme::{Tokens, tokens, with_alpha},
};

/// Registers per two-column block: six rows each column, as the frame.
const BLOCK: usize = 12;

/// `tool`'s view of `debugger`.
pub fn view(tool: Tool, debugger: &Entity<Debugger>, window: &mut Window, cx: &mut App) -> AnyView {
    let debugger = debugger.clone();
    cx.new(|cx| DebugTab::new(tool, debugger, window, cx)).into()
}

/// One tab.
pub struct DebugTab {
    tool: Tool,
    debugger: Entity<Debugger>,
    /// The Memory tab's expression.
    input: Option<Entity<InputState>>,
    _subscriptions: Vec<Subscription>,
}

impl DebugTab {
    fn new(tool: Tool, debugger: Entity<Debugger>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut subscriptions = vec![cx.observe(&debugger, |_, _, cx| cx.notify())];
        let input = (tool == Tool::Memory).then(|| {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("v1 + 0x100, rsp, 0x…"));
            subscriptions.push(cx.subscribe(&input, |this, input, event: &InputEvent, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    let text = input.read(cx).value().trim().to_owned();
                    this.debugger.update(cx, |debugger, cx| debugger.read_memory_at(text, cx));
                }
            }));
            input
        });
        Self { tool, debugger, input, _subscriptions: subscriptions }
    }
}

impl Render for DebugTab {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        // The expression field follows what is read, unless being edited.
        if let Some(input) = &self.input {
            let expression = self.debugger.read(cx).memory().expression.clone();
            if !input.read(cx).focus_handle(cx).is_focused(window) && input.read(cx).value().as_ref() != expression {
                input.update(cx, |input, cx| input.set_value(expression, window, cx));
            }
        }
        let debugger = self.debugger.read(cx);
        let body = match self.tool {
            Tool::Registers => h_flex()
                .size_full()
                .items_start()
                .child(registers(debugger, &t).w(px(410.)).h_full().flex_none().border_r_1().border_color(t.veil(0x12)))
                .child(memory(debugger, None, &t).flex_1().h_full()),
            Tool::Memory => h_flex().size_full().items_start().child(memory(debugger, self.input.as_ref(), &t).flex_1().h_full()),
            Tool::Stack => h_flex().size_full().items_start().child(stack(debugger, &t).flex_1().h_full()),
            Tool::Breakpoints => h_flex().size_full().items_start().child(breakpoints(&self.debugger, debugger, &t).flex_1().h_full()),
            _ => h_flex().size_full().items_start().child(console(debugger, &t).flex_1().h_full()),
        };
        div().id("binary-debug-tab").size_full().bg(t.panel_bg).child(body)
    }
}

/// A panel's title and its muted note: "Registers  changed since the last
/// stop".
fn heading(title: impl Into<SharedString>, note: Option<(SharedString, Hsla)>, t: &Tokens) -> Div {
    h_flex()
        .flex_none()
        .gap(px(8.))
        .pb(px(6.))
        .child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(title.into()))
        .children(note.map(|(note, color)| div().text_size(px(11.5)).text_color(color).child(note)))
}

/// What a tab says when the process can't be read now.
fn not_paused(debugger: &Debugger) -> Option<SharedString> {
    match debugger.phase() {
        Phase::Paused => None,
        Phase::Running => Some("The program is running. Its state shows when it stops.".into()),
        Phase::Starting => Some("Starting the program…".into()),
        Phase::Ended(_) => Some("The program has ended.".into()),
        Phase::Failed(message) => Some(message.clone()),
        Phase::Idle | Phase::NoTarget => Some("No program is being debugged.".into()),
    }
}

fn quiet(text: SharedString, t: &Tokens) -> Div {
    div().text_size(px(12.)).text_color(t.text_muted).child(text)
}

fn mono(text: impl Into<SharedString>, size: f32, color: Hsla, t: &Tokens) -> Div {
    div().font_family(t.mono_font.clone()).text_size(px(size)).text_color(color).whitespace_nowrap().child(text.into())
}

fn registers(debugger: &Debugger, t: &Tokens) -> Stateful<Div> {
    let panel = v_flex().id("binary-debug-registers").overflow_y_scroll().pt(px(10.)).pb(px(10.)).px(px(16.));
    let Some(stop) = debugger.stop_info().filter(|_| *debugger.phase() == Phase::Paused) else {
        let text = not_paused(debugger).unwrap_or_default();
        return panel.child(heading("Registers", None, t)).child(quiet(text, t));
    };
    // Integer registers only: wider ones read as unavailable here.
    let shown: Vec<_> = diff_registers(&stop.registers, debugger.previous_registers())
        .into_iter()
        .filter(|register| stop.register(&register.name).is_some())
        .collect();
    let row = |register: &debug::ShownRegister| {
        h_flex()
            .w(px(196.))
            .h(px(21.))
            .flex_none()
            .child(h_flex().w(px(40.)).flex_none().child(mono(register.name.clone(), 11.5, t.syntax.register, t)))
            .child(mono(register.text.clone(), 11.5, if register.changed { t.warning } else { t.text_secondary }, t))
    };
    panel.child(heading("Registers", Some(("changed since the last stop".into(), t.warning)), t)).children(shown.chunks(BLOCK).map(
        |block| {
            let (left, right) = block.split_at(block.len().div_ceil(2).min(BLOCK / 2));
            h_flex()
                .w_full()
                .items_start()
                .child(v_flex().flex_none().children(left.iter().map(row)))
                .child(v_flex().flex_none().children(right.iter().map(row)))
        },
    ))
}

/// Where memory at `address` is, in a few words.
fn whereabouts(debugger: &Debugger, memory: &Memory) -> SharedString {
    let stop = debugger.stop_info();
    if let Some(sp) = stop.and_then(|stop| stop.sp())
        && memory.address >= sp.saturating_sub(0x1000)
        && memory.address < sp.saturating_add(0x10_0000)
    {
        return "on the stack".into();
    }
    let slide = stop.and_then(|stop| stop.mapping.slide);
    if let Some(name) = slide.and_then(|slide| debug::symbolize(memory.address, slide, debugger.functions())) {
        return format!("in {name}").into();
    }
    // Read from a variable seen live ("v1 + 0x100"): what it points to.
    if let Some(debug::Expression { base: debug::Base::Name(name), .. }) = debug::Expression::parse(&debugger.memory().expression)
        && debugger.values().iter().any(|value| value.name == name)
    {
        return format!("where {name} points").into();
    }
    "outside the program's image".into()
}

fn memory(debugger: &Debugger, input: Option<&Entity<InputState>>, t: &Tokens) -> Stateful<Div> {
    let read = debugger.memory();
    let panel = v_flex().id("binary-debug-memory").overflow_y_scroll().pt(px(10.)).pb(px(10.)).px(px(14.));
    let title: SharedString = match input {
        Some(_) => "Memory at".into(),
        None => format!("Memory at {}", read.expression).into(),
    };
    let note = read.memory.as_ref().map(|memory| (whereabouts(debugger, memory), t.text_muted));
    let head = match input {
        Some(input) => heading(title, None, t).child(div().w(px(220.)).px(px(6.)).rounded(px(5.)).bg(t.veil(0x0d)).child(
            Input::new(input).appearance(false).px_0().py(px(1.)).font_family(t.mono_font.clone()).text_size(px(11.5)).text_color(t.text),
        )),
        None => heading(title, note.clone(), t),
    };
    let panel = panel.child(head);
    if let Some(text) = not_paused(debugger) {
        return panel.child(quiet(text, t));
    }
    if let Some(error) = &read.error {
        return panel.child(quiet(error.clone(), t));
    }
    let Some(bytes) = &read.memory else {
        return panel.child(quiet("Reading…".into(), t));
    };
    let lit: Vec<_> = read.found.iter().map(|(_, range)| range.clone()).collect();
    let rows = memory_rows(bytes, &lit);
    let found = read.found.as_ref().map(|(text, range)| {
        let base = debug::Expression::parse(&read.expression).map_or(0, |expression| expression.offset);
        let at = base + range.start as i64;
        let at = if at < 0 { format!("-0x{:x}", -at) } else { format!("+0x{at:x}") };
        format!(" \"{text}\" at {at} is the string the paused line compares with.")
    });
    panel
        .children(rows.into_iter().map(|row| {
            h_flex()
                .w_full()
                .h(px(20.))
                .flex_none()
                .child(h_flex().w(px(104.)).flex_none().child(mono(format!("{:x}", row.address), 11., t.syntax.address, t)))
                .children(row.bytes.into_iter().map(|(byte, lit)| {
                    let color = if byte == "00" { t.text_faint } else { t.text_secondary };
                    h_flex()
                        .w(px(22.))
                        .h(px(18.))
                        .flex_none()
                        .justify_center()
                        .rounded(px(3.))
                        .when(lit, |this| this.bg(with_alpha(t.accent, 0x4d)))
                        .child(mono(byte, 11., color, t))
                }))
                .child(div().w(px(12.)).flex_none())
                .child(mono(row.text, 11., t.text_muted, t))
        }))
        .child(
            h_flex().w_full().pt(px(8.)).child(
                div()
                    .flex_1()
                    .text_size(px(11.))
                    .line_height(px(16.))
                    .text_color(t.text_muted)
                    .child(format!("Read live from the running program.{}", found.unwrap_or_default())),
            ),
        )
}

fn stack(debugger: &Debugger, t: &Tokens) -> Stateful<Div> {
    let panel = v_flex().id("binary-debug-stack").overflow_y_scroll().pt(px(10.)).pb(px(10.)).px(px(16.));
    let sp_name = if debugger.stop_info().is_some_and(|stop| stop.register("rsp").is_some()) { "rsp" } else { "sp" };
    let head = heading(
        format!("Stack at {sp_name}"),
        Some(("inferred: a word that points into code is likely a return address".into(), t.text_muted)),
        t,
    );
    let panel = panel.child(head);
    if let Some(text) = not_paused(debugger) {
        return panel.child(quiet(text, t));
    }
    let Some(memory) = debugger.stack() else {
        return panel.child(quiet("Reading…".into(), t));
    };
    let stop = debugger.stop_info();
    let width = if stop.is_some_and(|stop| stop.register("esp").is_some() && stop.register("rsp").is_none()) { 4 } else { 8 };
    let words: Vec<StackWord> = stack_words(memory, width, stop.and_then(|stop| stop.mapping.slide), debugger.functions());
    let sp = stop.and_then(|stop| stop.sp()).unwrap_or(memory.address);
    panel.children(words.into_iter().map(|word| {
        let offset = word.address.wrapping_sub(sp);
        h_flex()
            .w_full()
            .h(px(20.))
            .flex_none()
            .child(h_flex().w(px(104.)).flex_none().child(mono(format!("{:x}", word.address), 11., t.syntax.address, t)))
            .child(h_flex().w(px(64.)).flex_none().child(mono(format!("{sp_name}+0x{offset:x}"), 11., t.text_faint, t)))
            .child(h_flex().w(px(160.)).flex_none().child(mono(
                format!("0x{:0width$x}", word.value, width = width * 2),
                11.5,
                if word.symbol.is_some() { t.text } else { t.text_secondary },
                t,
            )))
            .children(word.symbol.map(|symbol| div().text_size(px(12.)).text_color(t.syntax.address_selected).child(symbol)))
    }))
}

fn breakpoints(entity: &Entity<Debugger>, debugger: &Debugger, t: &Tokens) -> Stateful<Div> {
    let panel = v_flex().id("binary-debug-breakpoints").overflow_y_scroll().pt(px(10.)).pb(px(10.)).px(px(16.));
    let panel = panel.child(heading("Breakpoints", None, t));
    if debugger.breakpoints().is_empty() {
        return panel.child(quiet("None yet. Select a line of the C and press F9.".into(), t));
    }
    panel.children(debugger.breakpoints().iter().map(|breakpoint| {
        let name = debug::symbolize(breakpoint.address, 0, debugger.functions());
        let address = breakpoint.address;
        let remove = entity.clone();
        h_flex()
            .w_full()
            .h(px(22.))
            .flex_none()
            .gap(px(10.))
            .child(div().size(px(10.)).flex_none().rounded_full().bg(t.danger))
            .child(h_flex().w(px(18.)).flex_none().child(mono(breakpoint.number.to_string(), 11.5, t.text_secondary, t)))
            .child(h_flex().w(px(104.)).flex_none().child(mono(format!("{address:x}"), 11., t.syntax.address, t)))
            .children(name.map(|name| div().text_size(px(12.)).text_color(t.text).child(name)))
            .when(breakpoint.runtime.is_none() && *debugger.phase() == Phase::Paused, |this| {
                this.child(div().text_size(px(11.5)).text_color(t.text_muted).child("not placed"))
            })
            .child(div().flex_1())
            .child(
                h_flex()
                    .id(("binary-debug-remove", address))
                    .size(px(20.))
                    .justify_center()
                    .rounded(px(5.))
                    .control(accesskit::Role::Button, "Remove the breakpoint", t)
                    .cursor_pointer()
                    .hover(|this| this.bg(t.veil(0x0d)))
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        remove.update(cx, |debugger, cx| debugger.toggle_breakpoint(address, cx));
                    })
                    .child(Icon::new(IconName::X).size(px(12.)).text_color(t.text_muted)),
            )
    }))
}

fn console(debugger: &Debugger, t: &Tokens) -> Stateful<Div> {
    let panel = v_flex().id("binary-debug-console").overflow_y_scroll().pt(px(10.)).pb(px(10.)).px(px(16.)).gap(px(8.));
    let output = debugger.console();
    let server = debugger.server_output();
    if output.is_empty() && server.is_none() {
        return panel
            .child(heading("Console", None, t))
            .child(quiet("Nothing yet. What the program prints shows here when its debug server passes it on.".into(), t));
    }
    panel
        .when(!output.is_empty(), |this| {
            this.child(heading("Output", None, t)).child(mono(output.to_owned(), 12., t.code_text, t).whitespace_normal())
        })
        .when_some(server, |this, server| {
            this.child(heading("From the debug server", Some(("its error output, where it passes the program's".into(), t.text_muted)), t))
                .child(mono(server.to_owned(), 12., t.code_text, t).whitespace_normal())
        })
}
