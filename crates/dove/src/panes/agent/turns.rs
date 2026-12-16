//! The transcript as the agent block draws it: turns (a prompt and what
//! followed it), each split into parts (the prompt, runs of thinking and tool
//! calls drawn as a work log, tool cards, prose, images, plans and notices),
//! and each work log grouped into steps (consecutive reads merge into one
//! "Read" with file chips; a search, an edit, a command and every other tool
//! are a step each).
//!
//! Pure functions over [`Shape`]s, so the grouping is cheap and testable.

use std::ops::Range;

use dove_agents::{Item, ToolKind};

/// What kind of item an index holds, all the grouping looks at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Shape {
    User,
    /// A user message the runtime added mid-turn (a `<flock-briefing>` of
    /// mail from other agents, a `<system-reminder>`): part of the work, not
    /// a new turn.
    Injected,
    Assistant,
    /// An answer with no text yet (or only whitespace, which models send
    /// before a tool call): nothing to draw, and no break in a work log.
    Blank,
    Thinking,
    Tool(ToolKind),
    /// A tool call with a card (debug, service, build, lsp, web): drawn on
    /// its own, between the work logs.
    Card,
    /// A further file a card's call edited (a rename's): its card lists it.
    Covered,
    Plan,
    Notice,
    /// The record of a binary action you allowed ("You let AI run tar
    /// once"): shown before the work it allowed, which goes on in one log.
    Allowed,
    Image,
}

/// Whether a user message's text is the runtime's, not the user's.
pub(crate) fn is_injected(text: &str) -> bool {
    let text = text.trim_start();
    text.starts_with("<flock-briefing>") || text.starts_with("<system-reminder>")
}

pub(crate) fn shape(item: &Item) -> Shape {
    match item {
        Item::User { text, .. } if is_injected(text) => Shape::Injected,
        Item::User { .. } => Shape::User,
        Item::Assistant { text, .. } if text.trim().is_empty() => Shape::Blank,
        Item::Assistant { .. } => Shape::Assistant,
        Item::Thinking { .. } => Shape::Thinking,
        // An agent showing you a place in a binary: its excerpt is a card.
        Item::Tool(call) if call.card.is_some() || crate::ai::binary::shows_a_place(call) => Shape::Card,
        Item::Tool(call) => Shape::Tool(call.kind),
        Item::Plan { .. } => Shape::Plan,
        Item::Notice { text, .. } if dove_agent::permissions::binary::allowed(text).is_some() => Shape::Allowed,
        Item::Notice { .. } => Shape::Notice,
        Item::Image { .. } => Shape::Image,
    }
}

/// Every item's shape. The further files a card's call edited are covered
/// by the card: their items' ids are the call's with `-2`, `-3`… after it.
pub(crate) fn shapes(items: &[Item]) -> Vec<Shape> {
    let mut shapes = Vec::with_capacity(items.len());
    let mut card: Option<&str> = None;
    for item in items {
        let covered = match (item, card) {
            (Item::Tool(call), Some(card)) if call.card.is_none() => {
                call.id.strip_prefix(card).and_then(|rest| rest.strip_prefix('-')).is_some_and(|n| n.parse::<u32>().is_ok())
            }
            _ => false,
        };
        if covered {
            shapes.push(Shape::Covered);
            continue;
        }
        card = match item {
            Item::Tool(call) if call.card.is_some() => Some(&call.id),
            _ => None,
        };
        shapes.push(shape(item));
    }
    shapes
}

/// One part of a turn, by item index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Part {
    User(usize),
    /// Consecutive thinking and tool calls: one work log.
    Work(Range<usize>),
    Prose(usize),
    Image(usize),
    Plan(usize),
    Notice(usize),
    /// A tool call's card.
    Card(usize),
}

/// A prompt and everything up to the next one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Turn {
    /// The prompt that opened it; `None` for items before the first prompt
    /// (a resumed session's notices, a start error).
    pub user: Option<usize>,
    pub range: Range<usize>,
    pub parts: Vec<Part>,
}

/// Split `shapes` into turns and parts.
pub(crate) fn turns(shapes: &[Shape]) -> Vec<Turn> {
    let mut turns: Vec<Turn> = Vec::new();
    for (ix, shape) in shapes.iter().enumerate() {
        if *shape == Shape::User || turns.is_empty() {
            turns.push(Turn { user: (*shape == Shape::User).then_some(ix), range: ix..ix, parts: Vec::new() });
        }
        let turn = turns.last_mut().expect("pushed above");
        turn.range.end = ix + 1;
        let part = match shape {
            Shape::User => Part::User(ix),
            Shape::Blank | Shape::Covered => continue,
            Shape::Thinking | Shape::Tool(_) | Shape::Injected => {
                if let Some(Part::Work(range)) = turn.parts.last_mut() {
                    range.end = ix + 1;
                    continue;
                }
                Part::Work(ix..ix + 1)
            }
            Shape::Assistant => Part::Prose(ix),
            Shape::Image => Part::Image(ix),
            Shape::Plan => Part::Plan(ix),
            Shape::Notice => Part::Notice(ix),
            Shape::Allowed => {
                // Before the work log it was asked in (its calls, and the
                // cards of calls the log joins, an engine call's among
                // them); the log goes on.
                let tail = turn.parts.iter().rev().take_while(|part| matches!(part, Part::Work(_) | Part::Card(_))).count();
                turn.parts.insert(turn.parts.len() - tail, Part::Notice(ix));
                continue;
            }
            Shape::Card => Part::Card(ix),
        };
        turn.parts.push(part);
    }
    turns
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    use Shape::*;

    #[test]
    fn a_binary_record_goes_before_its_work_which_goes_on() {
        let shapes = [User, Tool(ToolKind::Read), Allowed, Tool(ToolKind::Read), Allowed, Tool(ToolKind::Read), Assistant];
        assert_eq!(turns(&shapes)[0].parts, vec![Part::User(0), Part::Notice(2), Part::Notice(4), Part::Work(1..6), Part::Prose(6)]);
        // C3: the engine's calls are cards the log joins; the record goes
        // above all of them, so one log follows it.
        let shapes = [User, Blank, Card, Card, Card, Allowed, Blank, Card, Assistant];
        assert_eq!(
            turns(&shapes)[0].parts,
            vec![Part::User(0), Part::Notice(5), Part::Card(2), Part::Card(3), Part::Card(4), Part::Card(7), Part::Prose(8)]
        );
    }

    #[test]
    fn items_split_into_turns_and_parts() {
        let shapes =
            [Notice, User, Thinking, Tool(ToolKind::Read), Tool(ToolKind::Read), Assistant, Tool(ToolKind::Edit), Image, User, Assistant];
        let turns = turns(&shapes);
        assert_eq!(
            turns,
            vec![
                Turn { user: None, range: 0..1, parts: vec![Part::Notice(0)] },
                Turn {
                    user: Some(1),
                    range: 1..8,
                    parts: vec![Part::User(1), Part::Work(2..5), Part::Prose(5), Part::Work(6..7), Part::Image(7)],
                },
                Turn { user: Some(8), range: 8..10, parts: vec![Part::User(8), Part::Prose(9)] },
            ]
        );
    }

    #[test]
    fn a_running_turn_ends_on_its_work_log() {
        let shapes = [User, Assistant, Tool(ToolKind::Execute), Thinking];
        let turns = turns(&shapes);
        assert_eq!(turns[0].parts.last(), Some(&Part::Work(2..4)));
    }

    fn user(text: &str) -> Item {
        Item::User { id: "u".into(), text: text.into(), attachments: Vec::new() }
    }

    fn assistant(text: &str) -> Item {
        Item::Assistant { id: "a".into(), text: text.into() }
    }

    fn tool(kind: ToolKind) -> Item {
        Item::Tool(dove_agents::ToolCall {
            id: "t".into(),
            kind,
            title: "task".into(),
            status: dove_agents::ToolStatus::Done,
            output: String::new(),
            locations: Vec::new(),
            diff: None,
            duration: None,
            card: None,
            input: None,
            exit: None,
        })
    }

    #[test]
    fn prose_between_tool_calls_stays_visible() {
        let items = [
            user("explain it"),
            assistant("Here:\n```mermaid\nflowchart LR\n  a --> b\n```\n"),
            tool(ToolKind::Read),
            tool(ToolKind::Task),
            assistant("Done."),
        ];
        let shapes: Vec<Shape> = items.iter().map(shape).collect();
        let turns = turns(&shapes);
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].parts, vec![Part::User(0), Part::Prose(1), Part::Work(2..4), Part::Prose(4)]);
    }

    #[test]
    fn briefings_and_blank_answers_stay_inside_the_turns_work() {
        let items = [
            user("make it configurable"),
            Item::Thinking { id: "th".into(), text: "plan".into() },
            assistant("The diagram:\n```mermaid\ngraph TD\n```\n"),
            tool(ToolKind::Task),
            assistant("\n\n"),
            user("<flock-briefing>\nNew messages for @Flock.\n"),
            tool(ToolKind::Read),
            assistant("All done; the flowchart is above."),
        ];
        let shapes: Vec<Shape> = items.iter().map(shape).collect();
        assert_eq!(shapes[4], Blank);
        assert_eq!(shapes[5], Injected);
        let turns = turns(&shapes);
        assert_eq!(turns.len(), 1, "a briefing is no new turn");
        assert_eq!(turns[0].parts, vec![Part::User(0), Part::Work(1..2), Part::Prose(2), Part::Work(3..7), Part::Prose(7)]);
    }

    #[test]
    fn a_carded_call_is_its_own_part_and_covers_its_further_edits() {
        let card = dove_agents::ToolCard::Lsp(dove_agents::LspCard::Rename {
            from: "spans".into(),
            to: "pieces".into(),
            server: "rust-analyzer".into(),
            edits: 4,
            files: Vec::new(),
        });
        let with_id = |id: &str, kind: ToolKind, card: Option<dove_agents::ToolCard>| {
            let Item::Tool(mut call) = tool(kind) else { unreachable!() };
            call.id = id.into();
            call.card = card;
            Item::Tool(call)
        };
        let items = [
            user("rename it"),
            with_id("dove-tool-1", ToolKind::Read, None),
            with_id("dove-tool-2", ToolKind::Edit, Some(card)),
            with_id("dove-tool-2-2", ToolKind::Edit, None),
            with_id("dove-tool-3", ToolKind::Read, None),
            with_id("dove-tool-30", ToolKind::Edit, None),
        ];
        let shapes = shapes(&items);
        assert_eq!(shapes[2..], [Card, Covered, Tool(ToolKind::Read), Tool(ToolKind::Edit)]);
        assert_eq!(turns(&shapes)[0].parts, vec![Part::User(0), Part::Work(1..2), Part::Card(2), Part::Work(4..6)]);
    }
}
