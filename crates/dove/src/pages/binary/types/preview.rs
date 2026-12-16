//! The bottom panel's Preview (frame B4): how a function reads with the
//! binary's types against how it read without them. `apply_type` has no
//! dry run, so this is the effect after applying: the function decompiled
//! with `types: false` and with `types: true`, the lines that differ in
//! red and green with two unchanged lines around them. Undo takes back the
//! last type applied here.

use std::collections::HashSet;
use std::time::Duration;

use dove_binary::{
    Client,
    wire::{
        BinaryRef,
        decompile::{Decompilation, Decompile, PseudoLine, Step},
        instructions::{FunctionAt, FunctionExtent},
    },
};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::json;

use super::model::{self, CClass, PreviewRow, RowKind};
use crate::{
    binary::session::{BinaryKey, BinarySession},
    pages::binary::code::fetch,
    theme::{Tokens, tokens, with_alpha},
};

/// Unchanged lines shown around a change.
const CONTEXT: usize = 2;

/// What the Preview reads.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Target {
    function: u64,
    /// The store's revision it was read at: a new one reads it again.
    revision: Option<u64>,
}

/// Both readings of the function, and the rows between them.
struct Reading {
    name: String,
    old: Vec<PseudoLine>,
    new: Vec<PseudoLine>,
    rows: Vec<PreviewRow>,
    changed: usize,
}

pub struct TypesPreview {
    session: Entity<BinarySession>,
    key: BinaryKey,
    target: Option<Target>,
    reading: Option<Reading>,
    error: Option<SharedString>,
    /// Names that colour as types: the binary's own definitions.
    types: HashSet<String>,
    /// Pressed Undo: what the document does.
    undo: Option<Box<dyn Fn(&mut Window, &mut App)>>,
    scroll: ScrollHandle,
    _task: Option<Task<()>>,
}

impl TypesPreview {
    pub fn new(session: Entity<BinarySession>, key: BinaryKey) -> Self {
        Self {
            session,
            key,
            target: None,
            reading: None,
            error: None,
            types: HashSet::new(),
            undo: None,
            scroll: ScrollHandle::new(),
            _task: None,
        }
    }

    /// The function it shows, if any.
    pub fn function(&self) -> Option<u64> {
        self.target.as_ref().map(|target| target.function)
    }

    pub fn set_types(&mut self, types: HashSet<String>, cx: &mut Context<Self>) {
        if self.types != types {
            self.types = types;
            cx.notify();
        }
    }

    /// Offer Undo (the last apply was to this function), or take it away.
    pub fn set_undo(&mut self, undo: Option<Box<dyn Fn(&mut Window, &mut App)>>, cx: &mut Context<Self>) {
        self.undo = undo;
        cx.notify();
    }

    /// Show `function` as it reads at store revision `revision`; nothing
    /// happens when it shows that already.
    pub fn show(&mut self, function: Option<u64>, revision: Option<u64>, cx: &mut Context<Self>) {
        let target = function.map(|function| Target { function, revision });
        if target == self.target {
            return;
        }
        let same_function = self.function() == function;
        self.target = target.clone();
        self.error = None;
        if !same_function {
            self.reading = None;
        }
        let Some(target) = target else {
            self._task = None;
            cx.notify();
            return;
        };
        let Some((client, id)) =
            self.session.read(cx).get(self.key).and_then(|binary| Some((binary.client.clone()?, binary.binary_id.clone()?)))
        else {
            return;
        };
        self._task = Some(cx.spawn(async move |this, cx| {
            let executor = cx.background_executor().clone();
            let read = async {
                let at = FunctionAt { binary: BinaryRef::Id(id.clone()), address: target.function };
                let name = fetch::call(&client, "function_at", at.arguments(), &executor, |_| {})
                    .await
                    .ok()
                    .and_then(|reply| FunctionExtent::parse(&reply)?.name)
                    .unwrap_or_else(|| format!("sub_{:x}", target.function));
                let old = decompile(&client, &id, target.function, false, &executor).await?;
                let new = decompile(&client, &id, target.function, true, &executor).await?;
                Ok::<_, String>((name, old, new))
            };
            let result = read.await;
            let _ = this.update(cx, |this, cx| {
                if this.target.as_ref() != Some(&target) {
                    return;
                }
                match result {
                    Ok((name, old, new)) => {
                        let shown = |lines: &[PseudoLine]| lines.iter().map(|line| line.shown().to_owned()).collect::<Vec<_>>();
                        let (rows, changed) = model::preview_rows(&shown(&old.lines), &shown(&new.lines), CONTEXT);
                        this.reading = Some(Reading { name, old: old.lines, new: new.lines, rows, changed });
                    }
                    Err(message) => this.error = Some(message.into()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn render_row(&self, ix: usize, row: PreviewRow, reading: &Reading, t: &Tokens) -> Stateful<Div> {
        let (line, fill, gutter) = match row.kind {
            RowKind::Was => (&reading.old[row.line], Some(with_alpha(t.red, 0x14)), Some(t.red)),
            RowKind::Now => (&reading.new[row.line], Some(with_alpha(t.green, 0x14)), Some(t.green)),
            RowKind::Same => (&reading.new[row.line], None, None),
        };
        let text = line.shown().to_owned();
        let highlights: Vec<(std::ops::Range<usize>, HighlightStyle)> = model::c_spans(&text, &self.types)
            .into_iter()
            .map(|(range, class)| {
                let color = match class {
                    CClass::Keyword => t.syntax.keyword,
                    CClass::Type => t.syntax.type_,
                    CClass::Function => t.syntax.function,
                    CClass::Number => t.syntax.immediate,
                    CClass::String => t.syntax.literal,
                    CClass::Comment => t.syntax.comment,
                };
                (range, HighlightStyle { color: Some(color), ..HighlightStyle::default() })
            })
            .collect();
        let address = line.source.as_ref().map(|source| format!("{:x}", source.address));
        h_flex()
            .id(("binary-types-preview-row", ix))
            .flex_none()
            .w_full()
            .h(px(20.))
            .when_some(fill, |row, fill| row.bg(fill))
            .child(
                h_flex()
                    .flex_none()
                    .w(px(86.))
                    .h_full()
                    .pr(px(10.))
                    .justify_end()
                    .font_family(t.mono_font.clone())
                    .text_size(px(11.))
                    .text_color(t.syntax.address)
                    .children(address),
            )
            .child(
                h_flex()
                    .flex_none()
                    .w(px(34.))
                    .h_full()
                    .pr(px(10.))
                    .justify_end()
                    .font_family(t.mono_font.clone())
                    .text_size(px(11.5))
                    .text_color(t.text_faint)
                    .child(format!("{:02}", row.line + 1)),
            )
            .child(div().flex_none().w(px(3.)).h_full().when_some(gutter, |strip, color| strip.bg(color)))
            .child(div().flex_none().w(px(10.)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .font_family(t.mono_font.clone())
                    .text_size(px(12.5))
                    .line_height(px(17.))
                    .text_color(t.syntax.punctuation)
                    .child(StyledText::new(text).with_highlights(highlights)),
            )
    }
}

/// The whole function, read with or without the binary's types.
async fn decompile(client: &Client, id: &str, function: u64, types: bool, executor: &BackgroundExecutor) -> Result<Decompilation, String> {
    let mut request = Decompile::new(BinaryRef::Id(id.to_owned()), function);
    let mut whole: Option<Decompilation> = None;
    loop {
        let mut arguments = request.arguments();
        arguments["types"] = json!(types);
        match request.read(client.call("decompile", arguments).await) {
            Step::Page(page) => {
                let next = request.next_page(&page);
                match whole.as_mut() {
                    Some(whole) => whole.append(*page)?,
                    None => whole = Some(*page),
                }
                match next {
                    Some(next) => request = next,
                    None => return whole.ok_or_else(|| "The function has no pseudocode.".to_owned()),
                }
            }
            Step::Again { after_ms, .. } => executor.timer(Duration::from_millis(after_ms.clamp(50, 1000))).await,
            Step::Failed(message) => return Err(message),
        }
    }
}

impl Render for TypesPreview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let body = v_flex().id("binary-types-preview").size_full().bg(t.panel_bg).py(px(8.));
        let Some(target) = &self.target else {
            return body.child(
                div()
                    .px(px(16.))
                    .text_size(px(12.5))
                    .text_color(t.text_muted)
                    .child("Apply a type to a function to see how it reads with your types."),
            );
        };
        let Some(reading) = &self.reading else {
            let words = match &self.error {
                Some(error) => error.clone(),
                None => format!("Reading sub_{:x} with and without your types…", target.function).into(),
            };
            return body.child(div().px(px(16.)).text_size(px(12.5)).text_color(t.text_muted).child(words));
        };
        let undo = self.undo.is_some().then(|| {
            let this = cx.weak_entity();
            div()
                .id("binary-types-preview-undo")
                .flex_none()
                .cursor_pointer()
                .text_size(px(11.5))
                .text_color(t.link)
                .hover(|style| style.underline())
                .child("Undo")
                .on_click(move |_, window, cx| {
                    let undo = this.update(cx, |this, _| this.undo.take()).ok().flatten();
                    if let Some(undo) = undo {
                        undo(window, cx);
                    }
                })
        });
        let header = h_flex()
            .flex_none()
            .w_full()
            .gap(px(8.))
            .px(px(16.))
            .pb(px(6.))
            .child(
                div()
                    .flex_none()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.text)
                    .child(format!("How {} reads with these types", reading.name)),
            )
            .child(div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child(model::changes_label(reading.changed)))
            .child(div().flex_1())
            .children(undo);
        let rows: Vec<Stateful<Div>> = reading.rows.iter().enumerate().map(|(ix, row)| self.render_row(ix, *row, reading, &t)).collect();
        body.child(header).child(
            v_flex()
                .id("binary-types-preview-rows")
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scroll()
                .track_scroll(&self.scroll)
                .children(rows),
        )
    }
}
