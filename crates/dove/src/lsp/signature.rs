//! Which of a server's signatures (`textDocument/signatureHelp`) to show,
//! and which of its parameters is being typed.

use std::ops::Range;

use dove_lsp::lsp_types as lsp;

/// The signature of the call around the cursor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Signature {
    /// `fn add(a: i32, b: i32) -> i32`
    pub label: String,
    /// The bytes of `label` that are the parameter being typed.
    pub parameter: Option<Range<usize>>,
    /// What the server says about that parameter.
    pub parameter_doc: Option<String>,
    /// What it says about the function: its first paragraph.
    pub doc: Option<String>,
    /// Which of the call's `count` signatures (overloads) this is, 0-based.
    pub index: usize,
    pub count: usize,
}

/// The active signature of `help` with its active parameter, as the
/// protocol picks them: a missing or out-of-range `activeSignature` is the
/// first, and the parameter is the signature's own `activeParameter`, else
/// the help's, else (or when that is out of range) the first. `None`
/// without signatures.
pub(super) fn shown(help: &lsp::SignatureHelp) -> Option<Signature> {
    let count = help.signatures.len();
    let index = help.active_signature.map(|active| active as usize).filter(|active| *active < count).unwrap_or(0);
    let signature = help.signatures.get(index)?;
    let parameters = signature.parameters.as_deref().unwrap_or_default();
    let active = signature
        .active_parameter
        .or(help.active_parameter)
        .map(|active| active as usize)
        .filter(|active| *active < parameters.len())
        .unwrap_or(0);
    let parameter = parameter_range(&signature.label, parameters, active);
    Some(Signature {
        label: signature.label.clone(),
        // A parameter the label doesn't show has nothing to say here.
        parameter_doc: parameter
            .as_ref()
            .and_then(|_| parameters[active].documentation.as_ref())
            .and_then(first_paragraph),
        parameter,
        doc: signature.documentation.as_ref().and_then(first_paragraph),
        index,
        count,
    })
}

/// The bytes of `label` that parameter `active` is: its offsets (UTF-16
/// units, as the protocol counts them), or where its text stands after the
/// parameters before it.
fn parameter_range(label: &str, parameters: &[lsp::ParameterInformation], active: usize) -> Option<Range<usize>> {
    // Where the search for a parameter named by its text starts.
    let mut from = 0;
    for (ix, parameter) in parameters.iter().enumerate() {
        let range = match &parameter.label {
            lsp::ParameterLabel::LabelOffsets([start, end]) => {
                let start = utf16_to_byte(label, *start);
                Some(start..utf16_to_byte(label, *end).max(start))
            }
            lsp::ParameterLabel::Simple(text) if text.is_empty() => None,
            lsp::ParameterLabel::Simple(text) => find_whole(label, from, text),
        };
        if ix == active {
            return range.filter(|range| !range.is_empty());
        }
        if let Some(range) = range {
            from = range.end.max(from);
        }
    }
    None
}

/// Where `text` stands in `label` at or after byte `from` as a whole word
/// (`a` in `max(a)` is not the one in `max`), else anywhere after it.
fn find_whole(label: &str, from: usize, text: &str) -> Option<Range<usize>> {
    let word = |ch: char| ch.is_alphanumeric() || ch == '_';
    let whole = |at: usize| {
        let before = label[..at].chars().next_back().is_some_and(word) && text.starts_with(word);
        let after = label[at + text.len()..].starts_with(word) && text.ends_with(word);
        !before && !after
    };
    let found = |at: usize| from + at..from + at + text.len();
    label[from..]
        .match_indices(text)
        .map(|(at, _)| at)
        .find(|at| whole(from + at))
        .or_else(|| label[from..].find(text))
        .map(found)
}

/// The byte of `text` at UTF-16 unit `units`, its end when past it.
fn utf16_to_byte(text: &str, units: u32) -> usize {
    let mut seen = 0;
    for (at, ch) in text.char_indices() {
        if seen >= units {
            return at;
        }
        seen += ch.len_utf16() as u32;
    }
    text.len()
}

/// A documentation's first paragraph on one line; `None` when it is empty.
fn first_paragraph(documentation: &lsp::Documentation) -> Option<String> {
    let text = match documentation {
        lsp::Documentation::String(text) => text,
        lsp::Documentation::MarkupContent(content) => &content.value,
    };
    let paragraph: Vec<&str> = text
        .lines()
        .map(str::trim)
        .skip_while(|line| line.is_empty())
        .take_while(|line| !line.is_empty())
        .collect();
    (!paragraph.is_empty()).then(|| paragraph.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn help(value: serde_json::Value) -> lsp::SignatureHelp {
        serde_json::from_value(value).unwrap()
    }

    fn highlighted(signature: &Signature) -> Option<&str> {
        signature.parameter.clone().map(|range| &signature.label[range])
    }

    #[test]
    fn the_signatures_own_active_parameter_wins() {
        let help = help(json!({
            "signatures": [{
                "label": "fn add(a: i32, b: i32) -> i32",
                "documentation": { "kind": "markdown", "value": "\nAdds two\nnumbers.\n\n# Examples\n" },
                "parameters": [{ "label": "a: i32" }, { "label": "b: i32", "documentation": "The second." }],
                "activeParameter": 1,
            }],
            "activeSignature": 0,
            "activeParameter": 0,
        }));
        let signature = shown(&help).unwrap();
        assert_eq!(highlighted(&signature), Some("b: i32"));
        assert_eq!(signature.parameter_doc.as_deref(), Some("The second."));
        assert_eq!(signature.doc.as_deref(), Some("Adds two numbers."));
        assert_eq!((signature.index, signature.count), (0, 1));
    }

    #[test]
    fn the_active_signature_and_the_helps_parameter() {
        let help = help(json!({
            "signatures": [
                { "label": "max(a)", "parameters": [{ "label": "a" }] },
                { "label": "max(a, b)", "parameters": [{ "label": "a" }, { "label": "b" }] },
            ],
            "activeSignature": 1,
            "activeParameter": 1,
        }));
        let signature = shown(&help).unwrap();
        assert_eq!(signature.label, "max(a, b)");
        assert_eq!(highlighted(&signature), Some("b"));
        assert_eq!((signature.index, signature.count), (1, 2));
    }

    #[test]
    fn missing_and_out_of_range_choices_are_the_first() {
        let signatures = json!([
            { "label": "f(x, y)", "parameters": [{ "label": "x" }, { "label": "y" }] },
            { "label": "g()" },
        ]);
        // Nothing said: the first signature, its first parameter.
        let signature = shown(&help(json!({ "signatures": signatures }))).unwrap();
        assert_eq!((signature.label.as_str(), highlighted(&signature)), ("f(x, y)", Some("x")));
        // Both out of range.
        let signature =
            shown(&help(json!({ "signatures": signatures, "activeSignature": 7, "activeParameter": 9 }))).unwrap();
        assert_eq!((signature.label.as_str(), highlighted(&signature)), ("f(x, y)", Some("x")));
        // A signature without parameters highlights nothing.
        let signature = shown(&help(json!({ "signatures": signatures, "activeSignature": 1, "activeParameter": 0 }))).unwrap();
        assert_eq!((signature.label.as_str(), highlighted(&signature)), ("g()", None));
        assert_eq!(signature.doc, None);
        // No signatures: nothing to show.
        assert_eq!(shown(&help(json!({ "signatures": [] }))), None);
    }

    #[test]
    fn label_offsets_are_utf16_units() {
        // 'é' is one unit and two bytes, '😀' two units and four bytes.
        let label = "fn é(😀a: u8, b: u8)";
        let start = "fn é(😀a: u8, ".encode_utf16().count();
        let help = help(json!({
            "signatures": [{
                "label": label,
                "parameters": [{ "label": [5, 12] }, { "label": [start, start + 5] }],
            }],
            "activeParameter": 1,
        }));
        let signature = shown(&help).unwrap();
        assert_eq!(highlighted(&signature), Some("b: u8"));
        let mut first = help.clone();
        first.active_parameter = Some(0);
        assert_eq!(highlighted(&shown(&first).unwrap()), Some("😀a: u8"));
        // Offsets past the label's end highlight nothing rather than panic.
        let help = super::tests::help(json!({
            "signatures": [{ "label": "f(a)", "parameters": [{ "label": [40, 44] }] }],
        }));
        assert_eq!(highlighted(&shown(&help).unwrap()), None);
    }

    #[test]
    fn a_parameter_named_by_its_text_is_found_after_the_ones_before_it() {
        // "a" also occurs in the function's name and in "ab".
        let help = help(json!({
            "signatures": [{
                "label": "area(ab, a, b)",
                "parameters": [{ "label": "ab" }, { "label": "a" }, { "label": "b" }],
            }],
            "activeParameter": 1,
        }));
        let signature = shown(&help).unwrap();
        assert_eq!(signature.parameter, Some(9..10));
        let mut first = help.clone();
        first.active_parameter = Some(0);
        assert_eq!(shown(&first).unwrap().parameter, Some(5..7));
        // Not the "a" of the function's name.
        let named = super::tests::help(json!({ "signatures": [{ "label": "max(a)", "parameters": [{ "label": "a" }] }] }));
        assert_eq!(shown(&named).unwrap().parameter, Some(4..5));
        let mut last = help.clone();
        last.active_parameter = Some(2);
        assert_eq!(shown(&last).unwrap().parameter, Some(12..13));
        // Text the label doesn't have: no highlight, and no parameter doc.
        let help = super::tests::help(json!({
            "signatures": [{ "label": "f(x)", "parameters": [{ "label": "self", "documentation": "The receiver." }] }],
        }));
        let signature = shown(&help).unwrap();
        assert_eq!((signature.parameter, signature.parameter_doc), (None, None));
    }
}
