//! Which lines of the C each block of the graph is (frame A5: "Follows the
//! graph: block 1 is lines 4–10"). No tool says; the C's lines cite the
//! instructions they came from, so a line belongs to the block holding
//! the instruction it rests on: its branch for a condition, its call for a
//! call, else the lowest instruction it cites.
//!
//! A line citing only the frame set-up (a local's slot is first written by
//! the prologue's `push rdi` / `sub rsp`) says nothing about where it runs:
//! it goes with the next line that does say, as a statement does with the
//! one it sits before.

use dove_binary::wire::{
    decompile::PseudoLine,
    graph::{Block, Flow},
};

/// The C lines of one block, 1-based.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BlockLines {
    pub lines: Vec<usize>,
    /// The line of its branch (`if (v2 == -1) {`), drawn darker.
    pub branch: Option<usize>,
}

/// Each block's lines, in the order of `blocks`.
pub fn map(blocks: &[Block], lines: &[PseudoLine]) -> Vec<BlockLines> {
    let holding = |address: u64| blocks.iter().position(|block| block.contains(address));
    let prologue = prologue(blocks.first());
    // Per line: its block, and whether that block is only the frame's.
    let homes: Vec<Option<(usize, bool)>> = lines
        .iter()
        .map(|line| {
            if let Some(block) = line.control.as_ref().and_then(|control| holding(control.address)) {
                return Some((block, false));
            }
            if let Some(block) = line.call_sites.iter().rev().find_map(|site| holding(site.address)) {
                return Some((block, false));
            }
            let source = line.source.as_ref()?;
            Some((holding(source.address)?, prologue.contains(&source.address)))
        })
        .collect();
    let mut out = vec![BlockLines::default(); blocks.len()];
    for (index, home) in homes.iter().enumerate() {
        let block = match *home {
            Some((block, false)) => block,
            Some((block, true)) => {
                homes[index + 1..].iter().find_map(|home| home.filter(|(_, frame)| !frame).map(|(block, _)| block)).unwrap_or(block)
            }
            None => continue,
        };
        out[block].lines.push(index + 1);
    }
    for (block, found) in blocks.iter().zip(&mut out) {
        let last = block.instructions.last();
        found.branch = last
            .and_then(|last| lines.iter().position(|line| line.control.as_ref().is_some_and(|control| control.contains(last.address))))
            .map(|index| index + 1)
            .filter(|line| found.lines.contains(line))
            .or_else(|| {
                last.filter(|last| matches!(last.flow, Flow::ConditionalBranch | Flow::IndirectBranch))
                    .and_then(|_| found.lines.last().copied())
            });
    }
    out
}

/// The addresses of the entry block's frame set-up: its leading pushes,
/// register saves to the stack and stack allocation.
fn prologue(entry: Option<&Block>) -> Vec<u64> {
    let Some(entry) = entry else {
        return Vec::new();
    };
    entry
        .instructions
        .iter()
        .take_while(|instruction| {
            let text = instruction.text.to_ascii_lowercase();
            let (mnemonic, operands) = text.split_once(' ').unwrap_or((&text, ""));
            match mnemonic {
                "push" => true,
                "sub" => operands.starts_with("rsp,"),
                "mov" => operands.starts_with("[rsp+") || operands.starts_with("rbp,rsp"),
                _ => false,
            }
        })
        .map(|instruction| instruction.address)
        .collect()
}

/// The sync bar's words: "Follows the graph: block 1 is lines 4–10".
/// `number` is the block's 1-based number.
pub fn sync_words(number: usize, found: &BlockLines) -> String {
    match (found.lines.iter().min(), found.lines.iter().max()) {
        (Some(first), Some(last)) if first == last => format!("Follows the graph: block {number} is line {first}"),
        (Some(first), Some(last)) => format!("Follows the graph: block {number} is lines {first}\u{2013}{last}"),
        _ => format!("Follows the graph: block {number} has no lines of its own"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dove_binary::wire::decompile::Decompilation;
    use serde_json::json;
    use std::prelude::rust_2024::test;

    /// A decompile reply in the engine's shape for the switch fixture:
    /// lines citing its instructions as `with_evidence` does.
    fn switch_code() -> Decompilation {
        let at = |address: &str, size: u64| json!({"address": address, "size": size, "bytes": "90".repeat(size as usize)});
        Decompilation::parse(&json!({"status": "complete", "address": "0x180001000", "lines": [
            {"text": "uint64_t adjust_sample(uint32_t rcx, uint32_t rdx) {", "source": null},
            {"text": "    uint32_t v1 = rcx & 7;", "source": at("0x180001010", 3)},
            {"text": "    local_c = rdx;", "source": at("0x180001008", 4)},
            {"text": "    switch (v1) {", "source": at("0x180001019", 3), "control_address": "0x18000101c"},
            {"text": "    case 0:", "source": null},
            {"text": "        return rdx | 0x52;", "source": at("0x180001036", 3)},
            {"text": "    default:", "source": null},
            {"text": "        return rdx >> 5;", "source": at("0x18000109a", 3)},
            {"text": "    }", "source": null},
            {"text": "}", "source": null}
        ]}))
    }

    #[test]
    fn blocks_are_the_lines_their_instructions_became() {
        let graph = super::super::switch_graph();
        let code = switch_code();
        let found = map(&graph.blocks, &code.lines);
        // The entry: its line citing only the frame runs with the switch.
        assert_eq!(found[0].lines, vec![2, 3, 4]);
        assert_eq!(found[0].branch, Some(4), "`switch (v1) {{` cites the `ja`");
        assert_eq!(sync_words(1, &found[0]), "Follows the graph: block 1 is lines 2\u{2013}4");
        let block = |address: u64| graph.block_starting(address).unwrap();
        assert_eq!(found[block(0x180001032)].lines, vec![6]);
        assert_eq!(found[block(0x180001032)].branch, None, "a case jumps on without a branch");
        assert_eq!(
            sync_words(block(0x180001032) + 1, &found[block(0x180001032)]),
            format!("Follows the graph: block {} is line 6", block(0x180001032) + 1)
        );
        assert_eq!(found[block(0x180001096)].lines, vec![8]);
        // The table dispatch and the join are no line of their own.
        assert!(found[block(0x18000101e)].lines.is_empty() && found[block(0x1800010a1)].lines.is_empty());
        // Every line citing an instruction is in exactly one block.
        let mut all: Vec<usize> = found.iter().flat_map(|block| block.lines.iter().copied()).collect();
        all.sort_unstable();
        assert_eq!(all, vec![2, 3, 4, 6, 8]);
    }

    #[test]
    fn without_a_cited_branch_a_conditional_blocks_last_line_is_its_branch() {
        let graph = super::super::switch_graph();
        let mut code = switch_code();
        code.lines[3].control = None;
        assert_eq!(map(&graph.blocks, &code.lines)[0].branch, Some(4));
    }

    #[test]
    fn a_block_without_lines_says_so() {
        assert_eq!(sync_words(3, &BlockLines::default()), "Follows the graph: block 3 has no lines of its own");
    }
}
