//! dove patch (completion): what the completion menu shows for an item,
//! kept free of GPUI so it can be tested on its own.

use std::ops::Range;

use gpui_kit_assets::IconName;
use lsp_types::{CompletionItem, CompletionItemKind, Documentation, MarkupKind};

/// Drop ranges that cannot be painted safely, then order the rest.
///
/// A range past the label, or one that begins or ends inside a character,
/// would split a glyph. Empty ranges paint nothing, so they go too. What
/// remains is sorted and merged: GPUI builds text runs assuming highlights
/// are ordered and do not overlap, and an overlap makes the run longer than
/// the label.
pub(crate) fn retained_highlight_ranges(
    label: &str,
    ranges: impl IntoIterator<Item = Range<usize>>,
) -> Vec<Range<usize>> {
    let mut ranges: Vec<Range<usize>> = ranges
        .into_iter()
        .filter(|range| {
            range.start < range.end
                && range.end <= label.len()
                && label.is_char_boundary(range.start)
                && label.is_char_boundary(range.end)
        })
        .collect();
    ranges.sort_by_key(|range| range.start);

    let mut merged: Vec<Range<usize>> = Vec::new();
    for range in ranges {
        if let Some(last) = merged.last_mut() {
            if range.start <= last.end {
                last.end = last.end.max(range.end);
                continue;
            }
        }
        merged.push(range);
    }
    merged
}

/// The colour family of a kind icon, as VS Code groups them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KindGroup {
    /// Methods, functions, constructors.
    Callable,
    /// Fields, variables, properties, enum members, constants.
    Value,
    /// Classes, structs, interfaces, enums, events, type parameters.
    Type,
    /// Keywords, snippets, text, files and the rest.
    Other,
}

/// The icon and colour family of a completion kind, or `None` for a value the
/// protocol does not define.
pub(crate) fn kind_style(kind: CompletionItemKind) -> Option<(IconName, KindGroup)> {
    use KindGroup::*;
    Some(match kind {
        CompletionItemKind::TEXT => (IconName::WholeWord, Other),
        CompletionItemKind::METHOD => (IconName::Box, Callable),
        CompletionItemKind::FUNCTION => (IconName::SquareFunction, Callable),
        CompletionItemKind::CONSTRUCTOR => (IconName::Hammer, Callable),
        CompletionItemKind::FIELD => (IconName::Tag, Value),
        CompletionItemKind::VARIABLE => (IconName::Variable, Value),
        CompletionItemKind::CLASS => (IconName::Shapes, Type),
        CompletionItemKind::INTERFACE => (IconName::Plug, Type),
        CompletionItemKind::MODULE => (IconName::Braces, Other),
        CompletionItemKind::PROPERTY => (IconName::Wrench, Value),
        CompletionItemKind::UNIT => (IconName::Ruler, Other),
        CompletionItemKind::VALUE => (IconName::Binary, Value),
        CompletionItemKind::ENUM => (IconName::ListOrdered, Type),
        CompletionItemKind::KEYWORD => (IconName::Key, Other),
        CompletionItemKind::SNIPPET => (IconName::SquareCode, Other),
        CompletionItemKind::COLOR => (IconName::Palette, Other),
        CompletionItemKind::FILE => (IconName::File, Other),
        CompletionItemKind::REFERENCE => (IconName::Link, Other),
        CompletionItemKind::FOLDER => (IconName::Folder, Other),
        CompletionItemKind::ENUM_MEMBER => (IconName::Hash, Value),
        CompletionItemKind::CONSTANT => (IconName::Pi, Value),
        CompletionItemKind::STRUCT => (IconName::Blocks, Type),
        CompletionItemKind::EVENT => (IconName::Zap, Type),
        CompletionItemKind::OPERATOR => (IconName::Sigma, Other),
        CompletionItemKind::TYPE_PARAMETER => (IconName::Type, Type),
        _ => return None,
    })
}

/// The icon a row shows. A missing kind is drawn as a property, like VS Code.
pub(crate) fn row_kind_style(kind: Option<CompletionItemKind>) -> (IconName, KindGroup) {
    kind_style(kind.unwrap_or(CompletionItemKind::PROPERTY))
        .unwrap_or((IconName::WholeWord, KindGroup::Other))
}

/// dove patch (completion look): the word a row shows for its kind
/// ("method", "field"), at most six letters so it fits the kind column.
/// A missing kind reads as a property, like the icon.
pub(crate) fn kind_word(kind: Option<CompletionItemKind>) -> &'static str {
    match kind.unwrap_or(CompletionItemKind::PROPERTY) {
        CompletionItemKind::TEXT => "text",
        CompletionItemKind::METHOD => "method",
        CompletionItemKind::FUNCTION => "fn",
        CompletionItemKind::CONSTRUCTOR => "new",
        CompletionItemKind::FIELD => "field",
        CompletionItemKind::VARIABLE => "var",
        CompletionItemKind::CLASS => "class",
        CompletionItemKind::INTERFACE => "trait",
        CompletionItemKind::MODULE => "mod",
        CompletionItemKind::PROPERTY => "prop",
        CompletionItemKind::UNIT => "unit",
        CompletionItemKind::VALUE => "value",
        CompletionItemKind::ENUM => "enum",
        CompletionItemKind::KEYWORD => "kw",
        CompletionItemKind::SNIPPET => "snip",
        CompletionItemKind::COLOR => "color",
        CompletionItemKind::FILE => "file",
        CompletionItemKind::REFERENCE => "ref",
        CompletionItemKind::FOLDER => "dir",
        CompletionItemKind::ENUM_MEMBER => "member",
        CompletionItemKind::CONSTANT => "const",
        CompletionItemKind::STRUCT => "struct",
        CompletionItemKind::EVENT => "event",
        CompletionItemKind::OPERATOR => "op",
        CompletionItemKind::TYPE_PARAMETER => "type",
        _ => "",
    }
}

/// Whether the item is drawn struck through.
pub(crate) fn is_deprecated(item: &CompletionItem) -> bool {
    item.deprecated.unwrap_or(false)
        || item
            .tags
            .as_ref()
            .is_some_and(|tags| tags.contains(&lsp_types::CompletionItemTag::DEPRECATED))
}

/// The muted text right-aligned on a row: the label description, else the
/// item's detail.
pub(crate) fn row_description(item: &CompletionItem) -> Option<&String> {
    item.label_details
        .as_ref()
        .and_then(|details| details.description.as_ref())
        .or(item.detail.as_ref())
}

/// How wide a row is, in bytes of text, to pick the row the list measures.
pub(crate) fn row_text_len(item: &CompletionItem) -> usize {
    item.label.len()
        + item
            .label_details
            .as_ref()
            .and_then(|details| details.detail.as_ref())
            .map_or(0, |detail| detail.len())
        + row_description(item).map_or(0, |description| description.len())
}

/// The row `step` rows away from `current` in a list of `len`, wrapping
/// around the ends when `wrap`, else clamped. `None` for an empty list.
pub(crate) fn stepped_index(current: usize, len: usize, step: isize, wrap: bool) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let len = len as isize;
    let target = current as isize + step;
    Some(if wrap {
        target.rem_euclid(len)
    } else {
        target.clamp(0, len - 1)
    } as usize)
}

/// What the documentation panel shows for an item: its detail as a code
/// line, then its documentation with whether it is markdown. Blank parts are
/// `None`; with both `None` the panel is hidden.
pub(crate) fn documentation_parts(
    item: &CompletionItem,
) -> (Option<&str>, Option<(&str, bool)>) {
    let detail = item
        .detail
        .as_deref()
        .filter(|detail| !detail.trim().is_empty());
    let documentation = item
        .documentation
        .as_ref()
        .map(|documentation| match documentation {
            Documentation::String(text) => (text.as_str(), false),
            Documentation::MarkupContent(content) => (
                content.value.as_str(),
                content.kind == MarkupKind::Markdown,
            ),
        })
        .filter(|(text, _)| !text.trim().is_empty());
    (detail, documentation)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlight_ranges_are_ordered_and_do_not_overlap() {
        assert_eq!(
            retained_highlight_ranges("flag", [2..3, 0..1]),
            vec![0..1, 2..3]
        );
        assert_eq!(retained_highlight_ranges("flag", [0..3, 2..4]), vec![0..4]);
        assert_eq!(
            retained_highlight_ranges("flag", [0..1, 1..2, 5..9, 2..3]),
            vec![0..3]
        );
        assert_eq!(retained_highlight_ranges("你", [0..1, 0..3]), vec![0..3]);
    }

    #[test]
    fn highlights_stay_within_the_label() {
        let label = "createApplication";
        let painted = retained_highlight_ranges(label, [0..1, 6..7, 17..18, 16..40, 3..3]);
        assert_eq!(painted, vec![0..1, 6..7]);
        assert!(painted.iter().all(|range| range.end <= label.len()));
    }

    const ALL_KINDS: [CompletionItemKind; 25] = [
        CompletionItemKind::TEXT,
        CompletionItemKind::METHOD,
        CompletionItemKind::FUNCTION,
        CompletionItemKind::CONSTRUCTOR,
        CompletionItemKind::FIELD,
        CompletionItemKind::VARIABLE,
        CompletionItemKind::CLASS,
        CompletionItemKind::INTERFACE,
        CompletionItemKind::MODULE,
        CompletionItemKind::PROPERTY,
        CompletionItemKind::UNIT,
        CompletionItemKind::VALUE,
        CompletionItemKind::ENUM,
        CompletionItemKind::KEYWORD,
        CompletionItemKind::SNIPPET,
        CompletionItemKind::COLOR,
        CompletionItemKind::FILE,
        CompletionItemKind::REFERENCE,
        CompletionItemKind::FOLDER,
        CompletionItemKind::ENUM_MEMBER,
        CompletionItemKind::CONSTANT,
        CompletionItemKind::STRUCT,
        CompletionItemKind::EVENT,
        CompletionItemKind::OPERATOR,
        CompletionItemKind::TYPE_PARAMETER,
    ];

    #[test]
    fn every_completion_kind_has_its_own_icon() {
        let mut paths = std::collections::HashSet::new();
        for kind in ALL_KINDS {
            let (icon, _) = kind_style(kind).unwrap_or_else(|| panic!("{kind:?} has no icon"));
            let path = icon.path();
            assert!(path.starts_with("icons/"), "{kind:?}: {path}");
            assert!(paths.insert(path.clone()), "{kind:?} shares {path}");
        }
        let unknown: CompletionItemKind = serde_json::from_value(serde_json::json!(26)).unwrap();
        assert!(kind_style(unknown).is_none());
        assert_eq!(row_kind_style(Some(unknown)).1, KindGroup::Other);
    }

    #[test]
    fn kinds_are_coloured_by_group() {
        let group = |kind| kind_style(kind).unwrap().1;
        assert_eq!(group(CompletionItemKind::METHOD), KindGroup::Callable);
        assert_eq!(group(CompletionItemKind::FUNCTION), KindGroup::Callable);
        assert_eq!(group(CompletionItemKind::VARIABLE), KindGroup::Value);
        assert_eq!(group(CompletionItemKind::FIELD), KindGroup::Value);
        assert_eq!(group(CompletionItemKind::STRUCT), KindGroup::Type);
        assert_eq!(group(CompletionItemKind::CLASS), KindGroup::Type);
        assert_eq!(group(CompletionItemKind::KEYWORD), KindGroup::Other);
        // A missing kind is drawn as a property.
        assert_eq!(row_kind_style(None).1, KindGroup::Value);
    }

    #[test]
    fn every_kind_has_a_short_word() {
        for kind in ALL_KINDS {
            let word = kind_word(Some(kind));
            assert!(!word.is_empty() && word.len() <= 6, "{kind:?}: {word:?}");
        }
        assert_eq!(kind_word(Some(CompletionItemKind::METHOD)), "method");
        assert_eq!(kind_word(None), "prop");
    }

    #[test]
    fn single_steps_wrap_and_pages_clamp() {
        assert_eq!(stepped_index(0, 5, -1, true), Some(4));
        assert_eq!(stepped_index(4, 5, 1, true), Some(0));
        assert_eq!(stepped_index(2, 5, 1, true), Some(3));
        assert_eq!(stepped_index(2, 30, 12, false), Some(14));
        assert_eq!(stepped_index(25, 30, 12, false), Some(29));
        assert_eq!(stepped_index(3, 30, -12, false), Some(0));
        assert_eq!(stepped_index(0, 0, 1, true), None);
    }

    #[test]
    fn rows_prefer_the_label_description_over_the_detail() {
        let mut item = CompletionItem {
            label: "push".into(),
            detail: Some("fn(&mut self, T)".into()),
            ..Default::default()
        };
        assert_eq!(
            row_description(&item).map(String::as_str),
            Some("fn(&mut self, T)")
        );
        item.label_details = Some(lsp_types::CompletionItemLabelDetails {
            detail: Some("(value)".into()),
            description: Some("Vec<T>".into()),
        });
        assert_eq!(row_description(&item).map(String::as_str), Some("Vec<T>"));
        assert_eq!(
            row_text_len(&item),
            "push".len() + "(value)".len() + "Vec<T>".len()
        );
    }

    #[test]
    fn deprecated_comes_from_the_flag_or_the_tag() {
        let mut item = CompletionItem::default();
        assert!(!is_deprecated(&item));
        item.tags = Some(vec![lsp_types::CompletionItemTag::DEPRECATED]);
        assert!(is_deprecated(&item));
        item.tags = None;
        item.deprecated = Some(true);
        assert!(is_deprecated(&item));
    }

    #[test]
    fn the_docs_panel_is_empty_without_detail_or_documentation() {
        let mut item = CompletionItem {
            label: "x".into(),
            detail: Some("  ".into()),
            ..Default::default()
        };
        assert_eq!(documentation_parts(&item), (None, None));
        item.documentation = Some(Documentation::MarkupContent(lsp_types::MarkupContent {
            kind: MarkupKind::Markdown,
            value: "**x**".into(),
        }));
        assert_eq!(documentation_parts(&item), (None, Some(("**x**", true))));
        item.documentation = Some(Documentation::String("plain".into()));
        item.detail = Some("i32".into());
        assert_eq!(
            documentation_parts(&item),
            (Some("i32"), Some(("plain", false)))
        );
    }
}
