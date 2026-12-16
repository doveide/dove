//! The Patch tab of the bottom panel (frame C4): the set's name and state,
//! each changed C line before and after, each changed instruction before
//! and after, and beside them Save a patched copy… and Discard the patch.

use dove_binary::wire::patch::{AsmLine, DiffLine, Written};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{CLine, PatchSet, Saving, c_rows};
use crate::{
    pages::binary::{
        DocumentId,
        assembly::format::{self, Run, Shown},
        code::{fetch, style},
        document::function::FunctionDocument,
    },
    theme::{Tokens, tokens, with_alpha},
};

const ROW: f32 = 20.;
const SAVE_WIDTH: f32 = 250.;

pub struct PatchTab {
    set: Entity<PatchSet>,
    _subscription: Subscription,
}

impl PatchTab {
    pub fn new(set: Entity<PatchSet>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&set, |_, _, cx| cx.notify());
        Self { set, _subscription: subscription }
    }

    /// The C of `function` as shown now, from its open document.
    fn current_c(&self, function: u64, cx: &App) -> Vec<dove_binary::wire::decompile::PseudoLine> {
        let set = self.set.read(cx);
        let id = DocumentId::function(set.key, function);
        super::super::documents(&set.session, cx)
            .into_iter()
            .filter(|panel| panel.read(cx).id(cx) == id)
            .find_map(|panel| panel.read(cx).document().view().downcast::<FunctionDocument>().ok())
            .map(|doc| doc.read(cx).code().read(cx).lines().to_vec())
            .unwrap_or_default()
    }

    fn render_diffs(&self, t: &Tokens, cx: &App) -> Stateful<Div> {
        let set = self.set.read(cx);
        let x64 = set
            .session
            .read(cx)
            .get(set.key)
            .and_then(|binary| binary.facts.as_ref())
            .is_none_or(|facts| facts.architecture.contains("64"));
        let mut body = v_flex().id("binary-patch-diffs").flex_1().min_w_0().h_full().gap(px(6.)).py(px(10.)).overflow_y_scroll().child(
            h_flex()
                .flex_none()
                .px(px(16.))
                .gap(px(8.))
                .child(
                    div()
                        .font_family(t.mono_font.clone())
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.text)
                        .child(set.name.clone()),
                )
                .child(div().text_size(px(11.5)).text_color(t.text_muted).child(set.state_words())),
        );
        if let Some(error) = &set.error {
            body = body.child(div().flex_none().px(px(16.)).text_size(px(11.5)).text_color(t.red).child(error.clone()));
        }
        match &set.preview {
            None if set.previewing => {
                body = body.child(
                    h_flex()
                        .flex_none()
                        .px(px(16.))
                        .gap(px(8.))
                        .child(crate::kit::spinner(11., t.text_muted))
                        .child(div().text_size(px(11.5)).text_color(t.text_muted).child("Comparing before and after…")),
                );
            }
            None if set.changes.is_empty() => {
                body = body.child(
                    div()
                        .flex_none()
                        .px(px(16.))
                        .text_size(px(11.5))
                        .text_color(t.text_muted)
                        .child("No changes yet. Type over an instruction in Assembly and press Enter."),
                );
            }
            None => {}
            Some(affected) => {
                for function in affected {
                    let current = function.function.map(|function| self.current_c(function, cx)).unwrap_or_default();
                    for row in c_rows(&function.pseudocode, &current) {
                        body = body.child(c_row(&row, t));
                    }
                    body = body.child(div().flex_none().w(px(1.)).h(px(4.)));
                    for line in function.assembly.iter().filter(|line| line.changed()) {
                        if let Some(asm) = AsmLine::parse(line.text()) {
                            body = body.child(asm_row(&asm, matches!(line, DiffLine::Removed(_)), x64, t));
                        }
                    }
                }
            }
        }
        body
    }

    fn render_save(&self, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let set = self.set.read(cx);
        let saving = set.saving == Saving::Writing;
        let saved = set.summary.is_some();
        let footnote: AnyElement = match &set.saving {
            Saving::Saved(Written::Written { path, fixes, notes, .. }) => v_flex()
                .gap(px(4.))
                .text_size(px(11.))
                .line_height(px(16.))
                .child(div().text_color(t.text_secondary).child(format!("Saved to {path}")))
                .children(fixes.iter().chain(notes).map(|note| div().text_color(t.text_muted).child(sentence(note))))
                .into_any_element(),
            Saving::Saved(Written::Refused { message, .. }) => {
                div().text_size(px(11.)).line_height(px(16.)).text_color(t.red).child(message.clone()).into_any_element()
            }
            Saving::Failed(message) => {
                div().text_size(px(11.)).line_height(px(16.)).text_color(t.red).child(message.clone()).into_any_element()
            }
            _ => div()
                .text_size(px(11.))
                .line_height(px(16.))
                .text_color(t.text_muted)
                .child("The copy goes to a folder you pick and never replaces a file. The original's signature won't match the copy.")
                .into_any_element(),
        };
        v_flex()
            .flex_none()
            .w(px(SAVE_WIDTH))
            .h_full()
            .gap(px(10.))
            .px(px(16.))
            .py(px(14.))
            .items_start()
            .border_l_1()
            .border_color(t.veil(0x12))
            .child(
                h_flex()
                    .id("binary-patch-save")
                    .flex_none()
                    .h(px(21.))
                    .gap(px(6.))
                    .px(px(9.))
                    .rounded(px(6.))
                    .bg(t.text)
                    .when(saved && !saving, |button| button.cursor_pointer().hover(|button| button.opacity(0.9)))
                    .when(!saved || saving, |button| button.opacity(0.5))
                    .child(Icon::new(IconName::Save).size(px(14.)).text_color(t.chrome_bg))
                    .child(
                        div()
                            .text_size(px(12.))
                            .line_height(px(15.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.chrome_bg)
                            .child(if saving { "Saving a patched copy…" } else { "Save a patched copy…" }),
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.set.update(cx, |set, cx| set.save(cx)))),
            )
            .child(
                h_flex()
                    .id("binary-patch-discard")
                    .flex_none()
                    .gap(px(6.))
                    .px(px(9.))
                    .py(px(3.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(t.veil(0x24))
                    .cursor_pointer()
                    .hover(|button| button.bg(t.veil(0x0f)))
                    .child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child("Discard the patch"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set.update(cx, |set, cx| set.discard(cx).detach());
                    })),
            )
            .child(footnote)
    }
}

/// A note of the engine's, as a sentence.
fn sentence(note: &str) -> String {
    let mut chars = note.chars();
    let first: String = chars.next().map(|first| first.to_uppercase().collect()).unwrap_or_default();
    let rest: String = chars.collect();
    let mut out = format!("{first}{rest}");
    if !out.ends_with('.') {
        out.push('.');
    }
    out
}

/// A changed C line: its instruction's address, its number, the change bar
/// and the code.
fn c_row(row: &CLine, t: &Tokens) -> Div {
    let color = if row.removed { t.red } else { t.green };
    let text = row.text.clone();
    let spans = style::lex(&text);
    let mut code = h_flex().min_w_0().overflow_hidden().whitespace_nowrap().font_family(t.mono_font.clone()).text_size(px(12.5));
    let mut at = 0;
    for span in spans {
        if span.range.start > at {
            code = code.child(div().text_color(t.code_text).child(text[at..span.range.start].to_owned()));
        }
        code = code.child(div().text_color(span.class.color(t)).child(text[span.range.clone()].to_owned()));
        at = span.range.end;
    }
    if at < text.len() {
        code = code.child(div().text_color(t.code_text).child(text[at..].to_owned()));
    }
    h_flex()
        .flex_none()
        .w_full()
        .h(px(ROW))
        .bg(with_alpha(color, 0x14))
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
                .children(row.address.map(|address| format!("{address:x}"))),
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
                .text_color(t.line_number)
                .children(row.line.map(|line| format!("{line:02}"))),
        )
        .child(div().flex_none().w(px(3.)).h_full().bg(color))
        .child(div().flex_none().w(px(10.)))
        .child(code)
}

/// A changed instruction: the bar, address, bytes, mnemonic and operands.
fn asm_row(line: &AsmLine, removed: bool, x64: bool, t: &Tokens) -> Div {
    let color = if removed { t.red } else { t.green };
    let size = (line.bytes.len() / 2) as u64;
    let runs = format::runs(&Shown { text: &line.text, address: line.address, size, x64, ..Shown::default() }, &|_| None);
    let mut runs = runs.into_iter();
    let mnemonic = runs.next();
    let operands = runs.skip_while(|(run, text)| *run == Run::Plain && text == " ");
    h_flex()
        .flex_none()
        .w_full()
        .h(px(ROW))
        .bg(with_alpha(color, 0x14))
        .font_family(t.mono_font.clone())
        .whitespace_nowrap()
        .child(div().flex_none().w(px(3.)).h_full().bg(color))
        .child(div().flex_none().w(px(86.)).pl(px(8.)).text_size(px(11.)).text_color(t.syntax.address).child(format!("{:x}", line.address)))
        .child(div().flex_none().w(px(130.)).text_size(px(11.)).text_color(t.line_number).child(fetch::spaced_bytes(&line.bytes, 8)))
        .child(
            div()
                .flex_none()
                .w(px(48.))
                .text_size(px(12.))
                .children(mnemonic.map(|(run, text)| div().text_color(format::run_color(run, t)).child(text))),
        )
        .children(operands.map(|(run, text)| div().text_size(px(12.)).text_color(format::run_color(run, t)).child(text)))
}

impl Render for PatchTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        h_flex().id("binary-patch").size_full().child(self.render_diffs(&t, cx)).child(self.render_save(&t, cx))
    }
}
