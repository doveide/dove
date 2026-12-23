//! "+ Context › Symbols…": find a function, type or other symbol of the
//! project by name (the language servers' `workspace/symbol`) and put its
//! code in the chat box, as a chip named after it ("spawn 39–58").

use std::{
    ops::Range,
    path::{Path, PathBuf},
    time::Duration,
};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::kit::Control as _;
use crate::{
    lsp::{self, Symbol},
    panes::{
        PaneDeps,
        agent::code_context::{Excerpt, Quote, Source},
    },
    theme::{Tokens, tokens},
};

/// How long typing pauses before the servers are asked.
const SEARCH_DELAY: Duration = Duration::from_millis(120);
/// The most symbols listed.
const MAX_SHOWN: usize = 12;
/// The most lines of a symbol put in the box.
const MAX_LINES: usize = 200;

#[derive(Clone, Debug)]
pub enum SymbolPickerEvent {
    /// A symbol was picked: its code, to put in the box.
    Picked(Quote),
    Dismissed,
}

/// What the list shows.
enum Found {
    Searching,
    /// No language server here finds symbols by name.
    NoServer,
    Symbols(Vec<Symbol>),
    Failed(SharedString),
}

pub struct SymbolPicker {
    root: PathBuf,
    anchor: Bounds<Pixels>,
    search: Entity<InputState>,
    found: Found,
    selected: usize,
    searching: Option<Task<()>>,
    _subscription: Subscription,
}

impl EventEmitter<SymbolPickerEvent> for SymbolPicker {}

impl SymbolPicker {
    /// Over the box, its left edge at `anchor`'s ("+ Context").
    pub fn new(anchor: Bounds<Pixels>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let root = cx.try_global::<PaneDeps>().map(|deps| deps.project.read(cx).root().to_path_buf()).unwrap_or_default();
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Find a symbol"));
        search.update(cx, |search, cx| search.focus(window, cx));
        let subscription = cx.subscribe_in(&search, window, |this, _, event: &InputEvent, _, cx| match event {
            InputEvent::Change => this.search(cx),
            InputEvent::PressEnter { .. } => this.pick(this.selected, cx),
            _ => {}
        });
        let mut picker = Self { root, anchor, search, found: Found::Searching, selected: 0, searching: None, _subscription: subscription };
        picker.search(cx);
        picker
    }

    /// Ask the servers for the symbols matching what is typed.
    fn search(&mut self, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value().trim().to_string();
        let root = self.root.clone();
        self.searching = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SEARCH_DELAY).await;
            let Ok(request) = this.update(cx, |_, cx| lsp::project_symbols(&root, &query, cx)) else { return };
            let found = match request {
                None => Found::NoServer,
                Some(request) => match request.await {
                    Ok(mut symbols) => {
                        symbols.truncate(MAX_SHOWN);
                        Found::Symbols(symbols)
                    }
                    Err(error) => Found::Failed(lsp::error_text(&error).into()),
                },
            };
            let _ = this.update(cx, |this, cx| {
                this.found = found;
                this.selected = 0;
                cx.notify();
            });
        }));
    }

    fn symbols(&self) -> &[Symbol] {
        match &self.found {
            Found::Symbols(symbols) => symbols,
            _ => &[],
        }
    }

    /// Put symbol `ix`'s code in the box.
    fn pick(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(symbol) = self.symbols().get(ix) else { return };
        match quote_of(symbol, &self.root) {
            Some(quote) => cx.emit(SymbolPickerEvent::Picked(quote)),
            None => {
                self.found = Found::Failed(format!("Couldn't read {}", symbol.path.display()).into());
                cx.notify();
            }
        }
    }

    fn move_selection(&mut self, by: isize, cx: &mut Context<Self>) {
        let count = self.symbols().len();
        if count > 0 {
            self.selected = (self.selected as isize + by).rem_euclid(count as isize) as usize;
            cx.notify();
        }
    }
}

/// `symbol`'s code as a quote: from its line to the end of its block.
fn quote_of(symbol: &Symbol, root: &Path) -> Option<Quote> {
    let text = std::fs::read_to_string(&symbol.path).ok()?;
    let (line, _) = symbol.place();
    let rows = extent(&text, line.saturating_sub(1) as usize);
    let code: Vec<&str> = text.lines().skip(rows.start).take(rows.len()).collect();
    let path = symbol.path.strip_prefix(root).unwrap_or(&symbol.path).to_string_lossy().replace('\\', "/");
    Some(Quote {
        excerpt: Excerpt {
            path,
            first: rows.start + 1,
            last: rows.end,
            language: crate::panes::language_for(&symbol.path).to_owned(),
            code: code.join("\n"),
            marked: None,
            labelled: false,
        },
        before: false,
        source: Source::Symbol(symbol.name.clone()),
    })
}

/// The rows (0-based) of the block starting at row `start` of `text`: up
/// to where the braces opened from it close, or, with none (Python, YAML),
/// the lines indented deeper than it. At most [`MAX_LINES`].
fn extent(text: &str, start: usize) -> Range<usize> {
    let lines: Vec<&str> = text.lines().collect();
    if start >= lines.len() {
        return start..start + 1;
    }
    let end = (start + MAX_LINES).min(lines.len());
    let mut depth = 0i32;
    let mut opened = false;
    for (row, line) in lines.iter().enumerate().take(end).skip(start) {
        for ch in line.chars() {
            match ch {
                '{' => {
                    depth += 1;
                    opened = true;
                }
                '}' => depth -= 1,
                _ => {}
            }
        }
        // A declaration that ends before any brace ("pub const X: u32 = 4;").
        if !opened && line.trim_end().ends_with(';') {
            return start..row + 1;
        }
        if opened && depth <= 0 {
            return start..row + 1;
        }
    }
    if opened {
        return start..end;
    }
    let indent = |line: &str| line.len() - line.trim_start().len();
    let base = indent(lines[start]);
    let last = lines[start + 1..end]
        .iter()
        .position(|line| !line.trim().is_empty() && indent(line) <= base)
        .map_or(end, |offset| start + 1 + offset);
    // Blank lines before the next declaration aren't part of the block.
    let last = (start + 1..last).rev().find(|&row| !lines[row].trim().is_empty()).map_or(start + 1, |row| row + 1);
    start..last
}

impl Render for SymbolPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let hover = t.surface_hover;
        let note = |text: SharedString, t: &Tokens| {
            div()
                .w_full()
                .h(px(26.))
                .px(px(9.))
                .flex()
                .items_center()
                .text_size(px(12.))
                .text_color(t.text_muted)
                .child(text)
                .into_any_element()
        };
        let rows: Vec<AnyElement> = match &self.found {
            Found::Searching => vec![note("Searching…".into(), &t)],
            Found::NoServer => vec![note("No language server here finds symbols".into(), &t)],
            Found::Failed(error) => vec![note(error.clone(), &t)],
            Found::Symbols(symbols) if symbols.is_empty() => vec![note("No symbol matches".into(), &t)],
            Found::Symbols(symbols) => symbols
                .iter()
                .enumerate()
                .map(|(ix, symbol)| {
                    let selected = ix == self.selected;
                    let file = symbol.path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
                    let place = match &symbol.container {
                        Some(container) => format!("{container} · {file}"),
                        None => file,
                    };
                    h_flex()
                        .id(("symbol-row", ix))
                        .control(accesskit::Role::ListItem, format!("{}, {place}", symbol.name), &t)
                        .aria_selected(selected)
                        .w_full()
                        .h(px(26.))
                        .gap(px(9.))
                        .px(px(9.))
                        .rounded(px(6.))
                        .when(selected, |this| this.bg(t.surface_active))
                        .hover(move |this| this.bg(hover))
                        .cursor_pointer()
                        .child(Icon::new(IconName::Braces).size(px(12.)).text_color(t.text_secondary))
                        .child(div().flex_none().text_size(px(12.5)).text_color(t.text).child(SharedString::from(symbol.name.clone())))
                        .child(div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(SharedString::from(place)))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.pick(ix, cx)))
                        .into_any_element()
                })
                .collect(),
        };
        let card = v_flex()
            .id("symbol-picker")
            .w(px(320.))
            .gap(px(1.))
            .p(px(5.))
            .rounded(px(10.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(t.border_default)
            .shadow(vec![Tokens::drop_shadow(&t, 14., 36., 0xb0)])
            .occlude()
            .child(
                h_flex()
                    .w_full()
                    .h(px(28.))
                    .gap(px(7.))
                    .px(px(9.))
                    .rounded(px(6.))
                    .bg(t.input_bg)
                    .child(Icon::new(IconName::Search).size(px(14.)).text_color(t.text_muted))
                    .child(div().flex_1().child(Input::new(&self.search).appearance(false).text_size(px(12.)))),
            )
            .children(rows)
            .on_mouse_down_out(cx.listener(|_, _: &MouseDownEvent, _, cx| cx.emit(SymbolPickerEvent::Dismissed)))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| match event.keystroke.key.as_str() {
                "escape" => cx.emit(SymbolPickerEvent::Dismissed),
                "down" => this.move_selection(1, cx),
                "up" => this.move_selection(-1, cx),
                _ => {}
            }));
        // Above "+ Context", where its menu was.
        anchored()
            .position(point(self.anchor.left() - px(87.), self.anchor.top() - px(8.)))
            .anchor(Anchor::BottomLeft)
            .snap_to_window_with_margin(px(8.))
            .child(crate::motion::pop_in(ElementId::NamedInteger("symbol-picker-in".into(), cx.entity_id().as_u64()), card, 6., cx))
    }
}

#[cfg(test)]
mod tests {
    use super::extent;

    #[test]
    fn a_symbol_runs_to_where_its_braces_close() {
        let text = "use x;\n\nimpl Gutter {\n    fn spawn() {\n        loop {}\n    }\n}\n\nfn next() {}\n";
        assert_eq!(extent(text, 3), 3..6, "the method, not the impl around it");
        assert_eq!(extent(text, 2), 2..7);
        assert_eq!(extent(text, 8), 8..9, "opened and closed on one line");
    }

    #[test]
    fn a_declaration_without_braces_ends_at_its_semicolon() {
        let text = "pub const DELAY: Duration =\n    Duration::from_millis(150);\nfn after() {}\n";
        assert_eq!(extent(text, 0), 0..2);
    }

    #[test]
    fn without_braces_the_block_is_what_is_indented_under_it() {
        let text = "def spawn(self):\n    loop()\n\n    done()\n\n\ndef next():\n    pass\n";
        assert_eq!(extent(text, 0), 0..4, "blank lines inside stay, those after go");
    }
}
