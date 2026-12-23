//! The language server (`lsp` calls, Lsp cards), cells "Language server,
//! references and renames" and "Problems after a change": references, a
//! rename and diagnostics are cards of their own ("References debounce 4
//! in 3 files" with each place and its line; "Renamed debounce →
//! debounce_ms 7 places", "3 files · Review changes"; "Diagnostics
//! gutter.rs 1 error · 1 warning" with each problem, or "no problems");
//! the other ops are steps ("Found the definition of debounce").

use std::path::Path;

use dove_agents::{CardDiagnostic, LspCard, Reference, Severity, ToolCall, ToolCard};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::*;

use super::{Body, End, GroupLine, Kind, Object, Step, Tone, card, count, file_name, group_end, log::pill};
use crate::{
    kit::Control as _,
    panes::agents_panel::{chat::From, task_view::TaskView},
};

pub(super) struct LanguageServer;

impl Kind for LanguageServer {
    fn id(&self) -> &'static str {
        "lsp"
    }

    fn claims(&self, call: &ToolCall) -> bool {
        matches!(call.card, Some(ToolCard::Lsp(_))) || super::tool_is(call, "lsp") || call.title.starts_with("lsp ")
    }

    fn step(&self, call: &ToolCall, mut step: Step) -> Step {
        let (op, subject) = op_of(call);
        let (verb, object) = line_of(op, subject, step.end == End::Running);
        step.icon = IconName::Braces;
        step.verb = verb.into();
        step.object = object;
        step
    }

    fn is_card(&self, call: &ToolCall) -> bool {
        matches!(call.card, Some(ToolCard::Lsp(_)))
    }

    fn card(&self, call: &ToolCall, body: &Body, cx: &mut Context<TaskView>) -> Option<AnyElement> {
        let Some(ToolCard::Lsp(lsp)) = &call.card else { return None };
        let t = body.t;
        Some(match lsp {
            LspCard::References { symbol, total, files, refs, .. } => {
                let more = (*total as usize).saturating_sub(refs.len());
                card::shell(t)
                    .child(card::header(
                        IconName::Braces,
                        "References",
                        Some(symbol.clone().into()),
                        Some(pill(found(*total, *files).into(), Tone::Quiet, t)),
                        t,
                    ))
                    .child(
                        card::body()
                            .gap(px(5.))
                            .children(refs.iter().enumerate().map(|(ix, reference)| reference_row(ix, reference, body, cx)))
                            .children((more > 0).then(|| {
                                div().text_size(px(11.)).text_color(t.text_muted).child(SharedString::from(format!("and {more} more")))
                            })),
                    )
                    .into_any_element()
            }
            LspCard::Rename { from, to, edits, files, .. } => {
                let session = body.view.session.clone();
                let agent = match body.at.from {
                    From::Agent(agent) => {
                        body.view.session.read(cx).subagents().get(agent).map(|sub| std::sync::Arc::<str>::from(sub.name.as_str()))
                    }
                    From::Shown => None,
                };
                let review = card::link(body.at.id("lsp-review"), "Review changes →", t).on_click(move |_, window, cx| {
                    window.dispatch_action(Box::new(crate::actions::ShowChangesView), cx);
                    let (session, agent) = (session.clone(), agent.clone());
                    window.defer(cx, move |window, cx| crate::pages::changes::review_task(session, agent, window, cx));
                });
                card::shell(t)
                    .child(card::header(
                        IconName::Braces,
                        "Renamed",
                        Some(format!("{from} → {to}").into()),
                        Some(pill(count(*edits as usize, "place", "places").into(), Tone::Quiet, t)),
                        t,
                    ))
                    .child(card::footer(Some(count(files.len(), "file", "files").into()), vec![review.into_any_element()], t))
                    .into_any_element()
            }
            LspCard::Diagnostics { path, errors, warnings, rows, .. } => {
                let (icon, color) = match (errors, warnings) {
                    (0, 0) => (IconName::CircleCheck, t.green),
                    (0, _) => (IconName::TriangleAlert, t.yellow),
                    _ => (IconName::CircleAlert, t.red),
                };
                let (label, tone) = problems(*errors, *warnings);
                let what: SharedString = path.as_deref().map_or_else(|| "the workspace".to_string(), file_name).into();
                let shell =
                    card::shell(t).child(card::header_tinted(icon, color, "Diagnostics", Some(what), Some(pill(label.into(), tone, t)), t));
                if rows.is_empty() {
                    shell.into_any_element()
                } else {
                    shell
                        .child(
                            card::body().gap(px(8.)).children(rows.iter().enumerate().map(|(ix, row)| diagnostic_row(ix, row, body, cx))),
                        )
                        .into_any_element()
                }
            }
        })
    }

    fn group(&self, _: &[&ToolCall], steps: &[&Step]) -> GroupLine {
        GroupLine {
            icon: IconName::Braces,
            verb: "Asked the language server".into(),
            object: Object::Note(super::times(steps.len()).into()),
            counts: None,
            end: group_end(steps),
        }
    }

    fn tally(&self, calls: &[&ToolCall]) -> Option<String> {
        Some(count(calls.len(), "language server lookup", "language server lookups"))
    }
}

/// An `lsp` call's op and what it is about, from its title (`lsp
/// references debounce`); ("", "") for a title that doesn't say.
fn op_of(call: &ToolCall) -> (&str, &str) {
    let Some(rest) = call.title.strip_prefix("lsp ") else { return ("", "") };
    let rest = rest.lines().next().unwrap_or_default().trim();
    rest.split_once(' ').map_or((rest, ""), |(op, subject)| (op, subject.trim()))
}

/// What an op did, in words, and what it was about: `running` while it
/// runs.
fn line_of(op: &str, subject: &str, running: bool) -> (&'static str, Object) {
    let pick = |now: &'static str, done: &'static str| if running { now } else { done };
    let code = || if subject.is_empty() { Object::Nothing } else { Object::Code(subject.to_string().into()) };
    let file =
        || if subject.is_empty() { Object::Note("the workspace".into()) } else { Object::Code(file_name(Path::new(subject)).into()) };
    match op {
        "definition" => (pick("Finding the definition of", "Found the definition of"), code()),
        "type_definition" => (pick("Finding the type of", "Found the type of"), code()),
        "implementations" | "implementation" => (pick("Finding implementations of", "Found implementations of"), code()),
        "references" => (pick("Finding references to", "Found references to"), code()),
        "hover" => (pick("Looking up", "Looked up"), code()),
        "symbols" | "document_symbols" => (pick("Listing the symbols in", "Listed the symbols in"), file()),
        "workspace_symbols" => (pick("Looking for", "Looked for"), code()),
        "diagnostics" => (pick("Checking", "Checked"), file()),
        "rename" => (pick("Renaming", "Renamed"), code()),
        "code_actions" | "code_action" => (pick("Looking for fixes at", "Looked for fixes at"), code()),
        _ => (pick("Asking the language server", "Asked the language server"), code()),
    }
}

/// "4 in 3 files", "1 in 1 file", "none".
fn found(total: u32, files: u32) -> String {
    match total {
        0 => "none".to_string(),
        _ => format!("{total} in {}", count(files as usize, "file", "files")),
    }
}

/// The pill of a diagnostics card: "1 error · 1 warning", "no problems".
fn problems(errors: u32, warnings: u32) -> (String, Tone) {
    let parts: Vec<String> = [(errors, "error", "errors"), (warnings, "warning", "warnings")]
        .into_iter()
        .filter(|(n, _, _)| *n > 0)
        .map(|(n, one, many)| count(n as usize, one, many))
        .collect();
    match (errors, warnings) {
        (0, 0) => ("no problems".to_string(), Tone::Good),
        (0, _) => (parts.join(" · "), Tone::Needs),
        _ => (parts.join(" · "), Tone::Bad),
    }
}

/// "gutter.rs:41  let debounce = settings.gutter…": a click opens it there.
fn reference_row(ix: usize, reference: &Reference, body: &Body, cx: &mut Context<TaskView>) -> AnyElement {
    let t = body.t;
    let place = format!("{}:{}", file_name(&reference.path), reference.line);
    let (path, line) = (reference.path.clone(), reference.line);
    let hover = t.surface_hover;
    h_flex()
        .id(body.at.id(&format!("lsp-ref-{ix}")))
        .control(accesskit::Role::Link, format!("Open {place}"), t)
        .w_full()
        .h(px(17.))
        .gap(px(8.))
        .rounded(px(3.))
        .cursor_pointer()
        .hover(move |this| this.bg(hover))
        .font_family(t.mono_font.clone())
        .text_size(px(11.))
        .child(div().flex_none().text_color(t.blue).child(SharedString::from(place)))
        .child(div().flex_1().min_w_0().truncate().text_color(t.text_secondary).child(SharedString::from(reference.text.clone())))
        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.open_file_at(path.clone(), line, window, cx)))
        .into_any_element()
}

/// A problem: its mark, its place (a click opens it there) and under them
/// what the server says.
fn diagnostic_row(ix: usize, row: &CardDiagnostic, body: &Body, cx: &mut Context<TaskView>) -> AnyElement {
    let t = body.t;
    let color = match row.severity {
        Severity::Error => t.red,
        Severity::Warning => t.yellow,
        Severity::Info => t.blue,
    };
    let place = row.location.clone().map(|place| {
        let label = if place.line == 0 { file_name(&place.path) } else { format!("{}:{}", file_name(&place.path), place.line) };
        card::link(body.at.id(&format!("lsp-problem-{ix}")), label, t)
            .font_family(t.mono_font.clone())
            .text_size(px(11.))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.open_file_at(place.path.clone(), place.line, window, cx)))
    });
    v_flex()
        .w_full()
        .gap(px(2.))
        .child(h_flex().gap(px(7.)).child(Icon::new(IconName::TriangleAlert).size(px(12.)).text_color(color)).children(place))
        .child(
            div()
                .pl(px(22.))
                .text_size(px(11.5))
                .line_height(px(15.))
                .text_color(t.text_secondary)
                .child(SharedString::from(row.message.clone())),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn each_op_reads_in_plain_words() {
        assert_eq!(line_of("definition", "debounce", false), ("Found the definition of", Object::Code("debounce".into())));
        assert_eq!(line_of("references", "debounce", true), ("Finding references to", Object::Code("debounce".into())));
        assert_eq!(line_of("diagnostics", "crates/dove-git/src/gutter.rs", false), ("Checked", Object::Code("gutter.rs".into())));
        assert_eq!(line_of("diagnostics", "", false), ("Checked", Object::Note("the workspace".into())));
        assert_eq!(line_of("rename", "debounce → debounce_ms", true), ("Renaming", Object::Code("debounce → debounce_ms".into())));
        assert_eq!(line_of("", "", false).0, "Asked the language server");
    }

    #[test]
    fn counts_read_as_the_cards_say_them() {
        assert_eq!(found(4, 3), "4 in 3 files");
        assert_eq!(found(1, 1), "1 in 1 file");
        assert_eq!(found(0, 0), "none");
        assert_eq!(problems(1, 1), ("1 error · 1 warning".to_string(), Tone::Bad));
        assert_eq!(problems(2, 0), ("2 errors".to_string(), Tone::Bad));
        assert_eq!(problems(0, 3), ("3 warnings".to_string(), Tone::Needs));
        assert_eq!(problems(0, 0), ("no problems".to_string(), Tone::Good));
    }
}
