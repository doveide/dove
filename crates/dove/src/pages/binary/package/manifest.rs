//! The Manifest bottom tab (frame D1): an Android app's
//! `AndroidManifest.xml`, decoded from its binary form, as XML.

use dove_binary::wire::axml::XmlLine;
use gpui_kit::component::h_flex;
use gpui_kit::*;

use super::Contents;
use crate::{
    binary::session::{BinaryKey, BinarySession, SessionEvent},
    pages::binary::bottom::{self, Tool},
    theme::{Tokens, tokens},
};

#[derive(Default)]
struct Shown(Vec<(EntityId, BinaryKey, WeakEntity<ManifestView>)>);

impl Global for Shown {}

/// Add the Manifest tab for package `key` (in front when `front`; else the
/// References tab stays in front).
pub fn show(session: &Entity<BinarySession>, key: BinaryKey, front: bool, window: &mut Window, cx: &mut App) {
    let there =
        cx.default_global::<Shown>().0.iter().any(|(id, at, view)| *id == session.entity_id() && *at == key && view.upgrade().is_some());
    if there && !front {
        return;
    }
    let Some(contents) = super::contents(session, key, cx) else {
        return;
    };
    let view = cx.new(|cx| ManifestView::new(session.clone(), key, contents, cx));
    let shown = cx.default_global::<Shown>();
    shown.0.retain(|(_, _, view)| view.upgrade().is_some());
    shown.0.push((session.entity_id(), key, view.downgrade()));
    bottom::show_tool(session, Tool::Manifest, Some(view.into()), window, cx);
    if !front {
        bottom::show_tool(session, Tool::References, None, window, cx);
    }
}

pub struct ManifestView {
    contents: Entity<Contents>,
    _subscriptions: Vec<Subscription>,
}

impl ManifestView {
    fn new(session: Entity<BinarySession>, key: BinaryKey, contents: Entity<Contents>, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![
            cx.observe(&contents, |_, _, cx| cx.notify()),
            // The tab goes with its app.
            cx.subscribe(&session, move |_, session, event: &SessionEvent, cx| {
                if *event == SessionEvent::Closed(key) {
                    let session = session.clone();
                    cx.defer(move |cx| {
                        if let Some(window) = cx.active_window() {
                            let _ = window.update(cx, |_, window, cx| bottom::close_tool(&session, Tool::Manifest, window, cx));
                        }
                    });
                }
            }),
        ];
        Self { contents, _subscriptions: subscriptions }
    }
}

/// A start tag's parts, coloured: the tag, each attribute's name and value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    Punctuation(String),
    Tag(String),
    Attribute(String),
    Value(String),
    Text(String),
}

/// Split one line of the XML into its coloured parts.
pub fn parts(line: &str) -> Vec<Part> {
    let Some(rest) = line.strip_prefix('<') else {
        return vec![Part::Text(line.to_owned())];
    };
    let mut out = Vec::new();
    let (open, rest) = match rest.strip_prefix('/') {
        Some(rest) => ("</", rest),
        None => ("<", rest),
    };
    out.push(Part::Punctuation(open.to_owned()));
    let tag_end = rest.find([' ', '>', '/']).unwrap_or(rest.len());
    out.push(Part::Tag(rest[..tag_end].to_owned()));
    let mut rest = &rest[tag_end..];
    while let Some(at) = rest.find('=') {
        let name = &rest[..at];
        let Some(value) = rest[at + 1..].strip_prefix('"') else {
            break;
        };
        let Some(close) = value.find('"') else {
            break;
        };
        out.push(Part::Punctuation(" ".to_owned()));
        out.push(Part::Attribute(name.trim_start().to_owned()));
        out.push(Part::Punctuation("=".to_owned()));
        out.push(Part::Value(format!("\"{}\"", &value[..close])));
        rest = &value[close + 1..];
    }
    out.push(Part::Punctuation(rest.to_owned()));
    out
}

/// One line drawn with its parts in the syntax colours.
pub fn line(text: &str, t: &Tokens) -> Div {
    h_flex().whitespace_nowrap().children(parts(text).into_iter().map(|part| {
        let (text, color) = match part {
            Part::Punctuation(text) | Part::Text(text) => (text, t.text_secondary),
            Part::Tag(text) => (text, t.syntax.tag),
            Part::Attribute(text) => (text, t.syntax.attribute),
            Part::Value(text) => (text, t.syntax.string),
        };
        div().text_color(color).child(text)
    }))
}

impl Render for ManifestView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let manifest = self.contents.update(cx, |contents, cx| contents.manifest(cx));
        let lines: Vec<XmlLine> = match &manifest {
            Some(Ok(manifest)) => manifest.document.xml_lines(),
            Some(Err(message)) => {
                return div().p(px(16.)).text_size(px(12.)).text_color(t.text_muted).child(message.clone()).into_any_element();
            }
            None => return div().p(px(16.)).text_size(px(12.)).text_color(t.text_muted).child("Reading the manifest…").into_any_element(),
        };
        let mono = t.mono_font.clone();
        div()
            .id("binary-manifest")
            .size_full()
            .overflow_scroll()
            .py(px(6.))
            .px(px(24.))
            .font_family(mono)
            .text_size(px(11.5))
            .children(lines.into_iter().map(|xml| div().h(px(17.)).pl(px(xml.depth as f32 * 16.)).child(line(&xml.text, &t))))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn a_start_tag_splits_into_tag_attributes_and_values() {
        let line = r#"<receiver android:name=".sync.SyncService" android:exported="true">"#;
        assert_eq!(
            parts(line),
            [
                Part::Punctuation("<".into()),
                Part::Tag("receiver".into()),
                Part::Punctuation(" ".into()),
                Part::Attribute("android:name".into()),
                Part::Punctuation("=".into()),
                Part::Value("\".sync.SyncService\"".into()),
                Part::Punctuation(" ".into()),
                Part::Attribute("android:exported".into()),
                Part::Punctuation("=".into()),
                Part::Value("\"true\"".into()),
                Part::Punctuation(">".into()),
            ]
        );
        assert_eq!(parts("</receiver>"), [Part::Punctuation("</".into()), Part::Tag("receiver".into()), Part::Punctuation(">".into())]);
        assert_eq!(parts("text"), [Part::Text("text".into())]);
    }
}
