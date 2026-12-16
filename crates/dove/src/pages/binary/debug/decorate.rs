//! The debugger on the C: breakpoint dots, the paused line, the values
//! seen live (`Source::Debugger` decorations of the binary's function
//! documents), and what of the code the Memory tab reads.

use gpui_kit::*;

use super::model::{Debugger, Phase};
use crate::{
    binary::session::{BinaryKey, BinarySession},
    pages::binary::{
        code::{CodeView, Decoration, Source},
        document::function::FunctionDocument,
        documents,
    },
    theme::{tokens, with_alpha},
};

/// The function documents of `key` that are open: each one's entry and C.
fn code_views(session: &Entity<BinarySession>, key: BinaryKey, cx: &App) -> Vec<(u64, Entity<CodeView>)> {
    documents(session, cx)
        .into_iter()
        .filter_map(|panel| {
            let panel = panel.read(cx);
            if panel.id(cx).binary != key {
                return None;
            }
            let doc = panel.document().view().downcast::<FunctionDocument>().ok()?;
            let doc = doc.read(cx);
            Some((doc.address(), doc.code().clone()))
        })
        .collect()
}

/// The line (from 1) of `code`'s C the engine mapped the pc to: its own
/// index when the text agrees, else the line with that text.
fn paused_line(debugger: &Debugger, entry: u64, code: &CodeView) -> Option<usize> {
    let stop = debugger.stop_info()?;
    let (function, _) = stop.mapping.function.as_ref()?;
    if *function != entry {
        return None;
    }
    let mapped = stop.mapping.line.as_ref()?;
    let lines = code.lines();
    let same = |index: usize| lines.get(index).is_some_and(|line| line.text.trim() == mapped.text.trim());
    if same(mapped.index) {
        return Some(mapped.index + 1);
    }
    (0..lines.len()).find(|index| same(*index)).map(|index| index + 1)
}

/// Decorate every open function document of the debugger's binary.
pub fn apply(debugger: &Entity<Debugger>, cx: &mut App) {
    let Some(session) = debugger.read(cx).session().upgrade() else {
        return;
    };
    let t = tokens(cx);
    let key = debugger.read(cx).key();
    for (entry, code) in code_views(&session, key, cx) {
        let decorations = {
            let debugger = debugger.read(cx);
            let view = code.read(cx);
            // A dot on the first line citing the breakpoint's instruction: an
            // optimised build cites one instruction from several lines.
            let first = |address: u64| view.lines().iter().position(|line| line.cites(address)).map(|line| Decoration::line(line + 1));
            let mut decorations: Vec<Decoration> = debugger
                .breakpoints()
                .iter()
                .map(|breakpoint| first(breakpoint.address).unwrap_or_else(|| Decoration::address(breakpoint.address)).marker(t.danger))
                .collect();
            if *debugger.phase() == Phase::Paused {
                let paused = paused_line(debugger, entry, view).map(Decoration::line).or_else(|| {
                    let stop = debugger.stop_info()?;
                    (stop.mapping.function.as_ref()?.0 == entry).then_some(Decoration::address(stop.mapping.static_address?))
                });
                if let Some(paused) = paused {
                    decorations
                        .push(paused.background(with_alpha(t.warning, 0x24)).bar(t.warning).emphasis(t.syntax.address_paused).quiet());
                }
                for value in debugger.values() {
                    // The first line citing the result's instruction: the
                    // line that assigns it.
                    if let Some(line) = view.lines().iter().position(|line| line.cites(value.site)) {
                        decorations.push(Decoration::line(line + 1).inline(format!("{} = 0x{:x}", value.name, value.value)));
                    }
                }
            }
            decorations
        };
        code.update(cx, |code, cx| code.set_decorations(Source::Debugger, decorations, cx));
        debugger.update(cx, |debugger, cx| debugger.watch_code(&code, cx));
    }
}

/// The stored binary's address of the selected line of the function in
/// front: the instruction the line cites first.
pub fn selected_address(session: &Entity<BinarySession>, key: BinaryKey, cx: &App) -> Option<u64> {
    let panel = crate::pages::binary::active_document(session, cx)?;
    let panel = panel.read(cx);
    if panel.id(cx).binary != key {
        return None;
    }
    let doc = panel.document().view().downcast::<FunctionDocument>().ok()?;
    doc.read(cx).code().read(cx).selected_address()
}

/// The C of the paused function: each line's cited instructions and its
/// text.
pub fn function_lines(debugger: &Debugger, cx: &App) -> Vec<(Vec<u64>, String)> {
    let Some(session) = debugger.session().upgrade() else {
        return Vec::new();
    };
    let Some(entry) = debugger.stop_info().and_then(|stop| stop.mapping.function.as_ref().map(|(entry, _)| *entry)) else {
        return Vec::new();
    };
    code_views(&session, debugger.key(), cx)
        .into_iter()
        .find(|(at, _)| *at == entry)
        .map(|(_, code)| {
            code.read(cx).lines().iter().map(|line| (line.cited().iter().map(|span| span.address).collect(), line.text.clone())).collect()
        })
        .unwrap_or_default()
}

/// The paused line's text, when the C of its function is open.
fn paused_text(debugger: &Debugger, cx: &App) -> Option<String> {
    let session = debugger.session().upgrade()?;
    let entry = debugger.stop_info()?.mapping.function.as_ref()?.0;
    let (_, code) = code_views(&session, debugger.key(), cx).into_iter().find(|(at, _)| *at == entry)?;
    let code = code.read(cx);
    let line = paused_line(debugger, entry, code)?;
    code.lines().get(line - 1).map(|line| line.text.clone())
}

/// The string literals of the paused line ("ustar"): the Memory tab marks
/// where they are.
pub fn paused_strings(debugger: &Debugger, cx: &App) -> Vec<String> {
    paused_text(debugger, cx).map(|text| string_literals(&text)).unwrap_or_default()
}

/// What the Memory tab reads first: the memory the paused line touches
/// through a value seen live (`v1 + 0x101` reads at `v1 + 0x100`, a row's
/// start), else the first live value, else the stack pointer.
pub fn memory_expression(debugger: &Debugger, lines: &[(Vec<u64>, String)]) -> String {
    let paused = debugger.stop_info().and_then(|stop| stop.mapping.line.as_ref()).and_then(|line| lines.get(line.index));
    if let Some((_, text)) = paused
        && let Some(expression) = touched(text, |name| debugger.value_of(name).is_some())
    {
        return expression;
    }
    if let Some(value) = debugger.values().first() {
        return value.name.clone();
    }
    let arm = debugger.stop_info().is_some_and(|stop| stop.register("rsp").is_none());
    if arm { "sp" } else { "rsp" }.to_owned()
}

/// The first `NAME + 0xK` of `text` whose name has a value, as the
/// expression of the 8-byte row holding it.
fn touched(text: &str, known: impl Fn(&str) -> bool) -> Option<String> {
    let mut rest = text;
    while let Some(at) = rest.find(" + 0x") {
        let name = rest[..at].rsplit(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).next().unwrap_or_default();
        let digits: String = rest[at + 5..].chars().take_while(char::is_ascii_hexdigit).collect();
        if !name.is_empty()
            && known(name)
            && let Ok(offset) = u64::from_str_radix(&digits, 16)
        {
            return Some(format!("{name} + 0x{:x}", offset & !7));
        }
        rest = &rest[at + 5..];
    }
    None
}

/// The contents of the double-quoted strings of a line of C.
fn string_literals(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = text.chars();
    while chars.by_ref().any(|c| c == '"') {
        let mut literal = String::new();
        let mut closed = false;
        while let Some(c) = chars.next() {
            match c {
                '"' => {
                    closed = true;
                    break;
                }
                '\\' => match chars.next() {
                    Some('n') => literal.push('\n'),
                    Some('t') => literal.push('\t'),
                    Some('0') => literal.push('\0'),
                    Some(other) => literal.push(other),
                    None => break,
                },
                c => literal.push(c),
            }
        }
        if closed && !literal.is_empty() {
            out.push(literal);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn the_paused_line_names_the_memory_it_touches() {
        let line = r#"    if (memcmp(v1 + 0x101, "ustar", 5) != 0) {"#;
        assert_eq!(touched(line, |name| name == "v1").as_deref(), Some("v1 + 0x100"));
        assert_eq!(touched(line, |_| false), None);
        assert_eq!(touched("    x = *(rdi + 0x28) + v1 + 0x7c;", |name| name == "v1").as_deref(), Some("v1 + 0x78"));
    }

    #[test]
    fn string_literals_of_a_line() {
        assert_eq!(string_literals(r#"if (memcmp(v1 + 0x101, "ustar", 5) != 0) {"#), ["ustar"]);
        assert_eq!(string_literals(r#"f("a\"b", "", "c")"#), ["a\"b", "c"]);
        assert!(string_literals("return 0;").is_empty());
    }
}
