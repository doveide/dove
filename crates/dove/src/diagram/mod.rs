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

use std::{cell::RefCell, rc::Rc};

pub use render::render;

/// A parsed diagram. Cheap to clone; it keeps its laid-out scenes, so parse
/// it once per source and render it every frame.
#[derive(Clone, Debug)]
pub struct Diagram(Rc<Inner>);

#[derive(Debug)]
struct Inner {
    title: Option<String>,
    body: parse::Body,
    /// The scenes, and the fonts they were measured with.
    laid: RefCell<Option<render::Laid>>,
}

impl Diagram {
    /// Parse mermaid source; `None` for unsupported or malformed diagrams.
    pub fn parse(src: &str) -> Option<Self> {
        let parsed = parse::parse(src)?;
        Some(Self(Rc::new(Inner { title: parsed.title, body: parsed.body, laid: RefCell::default() })))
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
