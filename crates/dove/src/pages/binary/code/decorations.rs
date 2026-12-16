//! Line decorations: what other features draw on the C view's lines (the
//! emulator's ran lines and their badges, the debugger's breakpoints,
//! paused line and live values, the graph's selected block, a package's
//! notes). Each feature sets its own list under its
//! [`Source`] and clears it; the view merges the lists of every source.
//!
//! Merging: sources stack in [`Source`] order, a later one over an earlier
//! one. A line's background, change bar, marker dot and number tint are
//! the topmost source's that sets them; its badges, inline values and the
//! views under it are every source's, in that order.

use std::collections::{BTreeMap, HashMap};

use dove_binary::wire::decompile::PseudoLine;
use gpui_kit::assets::IconName;
use gpui_kit::*;

/// Who decorates: one list each. Later ones draw over earlier ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Source {
    /// The sidebar's search hits in this function (B2).
    Search,
    /// The block selected in the graph beside the C (A5).
    Graph,
    /// The emulator's last run (C2).
    Emulator,
    /// Breakpoints, the paused line and live values (C3).
    Debugger,
    /// A package's notes under a line (D1's native-code card).
    Packages,
}

/// The lines a decoration is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum At {
    /// A line, counted from 1 as the gutter numbers it.
    Line(usize),
    /// Every line citing the instruction at this address.
    Address(u64),
}

/// A pill at the line's right end ("▷ returned 3").
#[derive(Clone, Debug, PartialEq)]
pub struct Badge {
    pub icon: Option<IconName>,
    pub text: SharedString,
    /// The text and icon; the pill is this at 12%.
    pub color: Hsla,
}

/// What one source draws on a line.
#[derive(Clone)]
pub struct Decoration {
    pub at: At,
    /// The whole row.
    pub background: Option<Hsla>,
    /// The 3px change bar between the line number and the code.
    pub bar: Option<Hsla>,
    /// A dot in the marker column before the number (a breakpoint). Any
    /// marker makes room for the column on every line.
    pub marker: Option<Hsla>,
    /// The address's colour, and the number lit as on the selected line
    /// (the paused line).
    pub emphasis: Option<Hsla>,
    pub badge: Option<Badge>,
    /// A value after the code, in the mono address colour
    /// ("v1 = 0x55d0c8a3e200").
    pub inline: Option<SharedString>,
    /// A view under the line, the source's own.
    pub below: Option<AnyView>,
    /// Selected, the line shows no card of its instructions: its marking
    /// says where you are (the paused line, C3).
    pub quiet: bool,
}

impl Decoration {
    pub fn new(at: At) -> Self {
        Self { at, background: None, bar: None, marker: None, emphasis: None, badge: None, inline: None, below: None, quiet: false }
    }

    /// Line `line`, counted from 1.
    pub fn line(line: usize) -> Self {
        Self::new(At::Line(line))
    }

    /// The lines citing the instruction at `address`.
    pub fn address(address: u64) -> Self {
        Self::new(At::Address(address))
    }

    pub fn background(mut self, color: Hsla) -> Self {
        self.background = Some(color);
        self
    }

    pub fn bar(mut self, color: Hsla) -> Self {
        self.bar = Some(color);
        self
    }

    pub fn marker(mut self, color: Hsla) -> Self {
        self.marker = Some(color);
        self
    }

    pub fn emphasis(mut self, color: Hsla) -> Self {
        self.emphasis = Some(color);
        self
    }

    pub fn badge(mut self, icon: Option<IconName>, text: impl Into<SharedString>, color: Hsla) -> Self {
        self.badge = Some(Badge { icon, text: text.into(), color });
        self
    }

    pub fn inline(mut self, text: impl Into<SharedString>) -> Self {
        self.inline = Some(text.into());
        self
    }

    pub fn below(mut self, view: AnyView) -> Self {
        self.below = Some(view);
        self
    }

    pub fn quiet(mut self) -> Self {
        self.quiet = true;
        self
    }
}

/// What a line looks like once every source's decorations are merged.
#[derive(Clone, Default)]
pub struct Look {
    pub background: Option<Hsla>,
    pub bar: Option<Hsla>,
    pub marker: Option<Hsla>,
    pub emphasis: Option<Hsla>,
    pub badges: Vec<Badge>,
    pub inline: Vec<SharedString>,
    pub below: Vec<AnyView>,
    pub quiet: bool,
}

/// Every source's decorations.
#[derive(Default)]
pub struct Decorations {
    sources: BTreeMap<Source, Vec<Decoration>>,
}

impl Decorations {
    /// Replace `source`'s decorations. True when anything changed.
    pub fn set(&mut self, source: Source, decorations: Vec<Decoration>) -> bool {
        if decorations.is_empty() {
            return self.sources.remove(&source).is_some();
        }
        self.sources.insert(source, decorations);
        true
    }

    /// Some line has a marker: the marker column shows.
    pub fn has_markers(&self) -> bool {
        self.sources.values().flatten().any(|decoration| decoration.marker.is_some())
    }

    /// The merged look of each decorated line of `lines`, by line index
    /// (from 0).
    pub fn resolve(&self, lines: &[PseudoLine]) -> HashMap<usize, Look> {
        let mut looks: HashMap<usize, Look> = HashMap::new();
        // Sources come in order, so a later one overwrites.
        for decoration in self.sources.values().flatten() {
            let indices: Vec<usize> = match decoration.at {
                At::Line(line) => line.checked_sub(1).filter(|index| *index < lines.len()).into_iter().collect(),
                At::Address(address) => lines.iter().enumerate().filter(|(_, line)| line.cites(address)).map(|(index, _)| index).collect(),
            };
            for index in indices {
                let look = looks.entry(index).or_default();
                look.background = decoration.background.or(look.background);
                look.bar = decoration.bar.or(look.bar);
                look.marker = decoration.marker.or(look.marker);
                look.emphasis = decoration.emphasis.or(look.emphasis);
                look.badges.extend(decoration.badge.clone());
                look.inline.extend(decoration.inline.clone());
                look.below.extend(decoration.below.clone());
                look.quiet |= decoration.quiet;
            }
        }
        looks
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::prelude::rust_2024::test;

    fn lines() -> Vec<PseudoLine> {
        [
            json!({"text": "uint64_t f(uint64_t rcx) {"}),
            json!({"text": "    v1 = g(rcx);", "source": {"address": "0x10", "bytes": "90"}, "call_sites": [{"address": "0x14", "bytes": "e8000000"}]}),
            json!({"text": "    return v1;", "source": {"address": "0x20", "bytes": "c3"}}),
        ]
        .iter()
        .map(|value| PseudoLine::parse(value).0)
        .collect()
    }

    #[test]
    fn later_sources_win_one_of_a_kind_and_every_source_adds_its_badges() {
        let green = hsla(0.4, 1., 0.5, 1.);
        let yellow = hsla(0.15, 1., 0.5, 1.);
        let blue = hsla(0.6, 1., 0.5, 1.);
        let mut decorations = Decorations::default();
        decorations.set(Source::Graph, vec![Decoration::line(2).background(blue)]);
        decorations.set(
            Source::Emulator,
            vec![Decoration::address(0x14).bar(green).badge(Some(IconName::Play), "returned 3", green), Decoration::line(9).bar(green)],
        );
        decorations.set(Source::Debugger, vec![Decoration::line(2).background(yellow).marker(hsla(0., 1., 0.5, 1.)).inline("v1 = 0x55")]);
        let looks = decorations.resolve(&lines());
        let second = &looks[&1];
        assert_eq!(second.background, Some(yellow), "the debugger draws over the graph");
        assert_eq!(second.bar, Some(green), "only the emulator sets the bar");
        assert_eq!(second.badges.iter().map(|badge| badge.text.as_ref()).collect::<Vec<_>>(), ["returned 3"]);
        assert_eq!(second.inline, [SharedString::from("v1 = 0x55")]);
        assert_eq!(looks.len(), 1, "an address no line cites and a line past the end draw nothing");
        assert!(decorations.has_markers());
        // Clearing a source takes only its own.
        assert!(decorations.set(Source::Debugger, Vec::new()));
        let looks = decorations.resolve(&lines());
        assert_eq!(looks[&1].background, Some(blue));
        assert!(!decorations.has_markers());
        assert!(!decorations.set(Source::Debugger, Vec::new()), "nothing left to clear");
    }
}
