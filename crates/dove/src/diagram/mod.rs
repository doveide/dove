//! Mermaid diagrams drawn natively in the agent chat: `flowchart`/`graph`
//! (with subgraphs, every common node shape, link styles and labels, and
//! `classDef` highlights) and `sequenceDiagram`.
//!
//! [`Diagram::parse`] reads the source (`None` when it isn't a diagram dove
//! draws, so the caller shows the source instead), and [`render`] draws it as
//! the canvas of the chat's diagram card.

mod layout;
mod parse;
mod render;

use std::{
    cell::RefCell,
    hash::{DefaultHasher, Hash, Hasher},
    rc::Rc,
};

use gpui_kit::SharedString;

pub use render::render;

/// A parsed diagram. Cheap to clone; it keeps its laid-out scene, so parse it
/// once per source and render it every frame.
#[derive(Clone, Debug)]
pub struct Diagram(Rc<Inner>);

#[derive(Debug)]
struct Inner {
    title: Option<String>,
    body: parse::Body,
    /// Hash of the source: the id of the diagram's scroll area.
    id: u64,
    /// The scene, and the fonts it was measured with.
    scene: RefCell<Option<(SharedString, SharedString, Rc<layout::Scene>)>>,
}

impl Diagram {
    /// Parse mermaid source; `None` for unsupported or malformed diagrams.
    pub fn parse(src: &str) -> Option<Self> {
        let parsed = parse::parse(src)?;
        let mut hasher = DefaultHasher::new();
        src.hash(&mut hasher);
        Some(Self(Rc::new(Inner {
            title: parsed.title,
            body: parsed.body,
            id: hasher.finish(),
            scene: RefCell::default(),
        })))
    }

    /// The title from a `%% title:` comment, front matter, `accTitle` or a
    /// sequence `title`.
    pub fn title(&self) -> Option<&str> {
        self.0.title.as_deref()
    }

    /// The diagram type, for the card header: "flowchart" or "sequence".
    pub fn kind_label(&self) -> &'static str {
        match self.0.body {
            parse::Body::Flowchart(_) => "flowchart",
            parse::Body::Sequence(_) => "sequence",
        }
    }
}
