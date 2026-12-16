//! What a block's card shows (frame A5): its title, how many instructions
//! it has, and its rows. A long block shows what moves the flow (its first
//! instruction, its calls, its compare and branch) and folds the runs
//! between into "… 6 more: ReadFile arguments", naming what the folded
//! instructions do when their shape says so (x86-64: saving registers,
//! the stack frame and cookie, a call's arguments). The fold opens on a
//! click.

use dove_binary::wire::graph::{Block, Flow, GraphInstruction};

/// Blocks up to this many instructions show every one.
const WHOLE: usize = 5;

/// A card's height: its header, then 16 px a row.
pub const HEAD_HEIGHT: f32 = 24.;
pub const ROW_HEIGHT: f32 = 16.;
/// Border, header, rows' top padding, rows, bottom padding, border.
pub fn height(rows: usize) -> f32 {
    1. + HEAD_HEIGHT + 4. + ROW_HEIGHT * rows as f32 + 6. + 1.
}

/// The middle of the last row, from the card's top.
pub fn last_row_middle(rows: usize) -> f32 {
    1. + HEAD_HEIGHT + 4. + ROW_HEIGHT * rows.saturating_sub(1) as f32 + ROW_HEIGHT / 2.
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Row {
    /// The block's instruction at this index.
    Instruction(usize),
    /// Instructions folded away: "… 6 more: ReadFile arguments".
    More { count: usize, words: String },
}

impl Row {
    pub fn more_label(count: usize, words: &str) -> String {
        if words.is_empty() { format!("\u{2026} {count} more") } else { format!("\u{2026} {count} more: {words}") }
    }
}

/// The rows of `block`; `open` shows every instruction. `name` names a
/// call's destination ("ReadFile").
pub fn rows(block: &Block, entry: bool, open: bool, name: &dyn Fn(&GraphInstruction) -> Option<String>) -> Vec<Row> {
    let count = block.instructions.len();
    if open || count <= WHOLE {
        return (0..count).map(Row::Instruction).collect();
    }
    let kept = |index: usize| {
        let instruction = &block.instructions[index];
        (index == 0 && !entry) || index + 2 >= count || instruction.flow.is_call()
    };
    let mut rows = Vec::new();
    let mut index = 0;
    while index < count {
        if kept(index) {
            rows.push(Row::Instruction(index));
            index += 1;
            continue;
        }
        let start = index;
        while index < count && !kept(index) {
            index += 1;
        }
        if index - start == 1 {
            rows.push(Row::Instruction(start));
        } else {
            let next = block.instructions.get(index).filter(|next| next.flow.is_call());
            rows.push(Row::More { count: index - start, words: words(&block.instructions[start..index], next, name) });
        }
    }
    rows
}

/// What a folded run does, as far as its shape says.
fn words(run: &[GraphInstruction], call: Option<&GraphInstruction>, name: &dyn Fn(&GraphInstruction) -> Option<String>) -> String {
    let mut found: Vec<&str> = Vec::new();
    let mut note = |word: &'static str| {
        if !found.contains(&word) {
            found.push(word);
        }
    };
    for instruction in run {
        let text = instruction.text.to_ascii_lowercase();
        let (mnemonic, operands) = text.split_once(' ').unwrap_or((&text, ""));
        let (first, second) = operands.split_once(',').unwrap_or((operands, ""));
        let first = first.trim_start_matches("qword ptr ").trim_start_matches("dword ptr ");
        match mnemonic {
            "push" if CALLEE_SAVED.contains(&first) => note("save registers"),
            "pop" if CALLEE_SAVED.contains(&first) => note("restore registers"),
            "mov" if first.starts_with("[rsp+") && CALLEE_SAVED.contains(&second) => note("save registers"),
            "mov" if CALLEE_SAVED.contains(&first) && (second.starts_with("[r11+") || second.starts_with("[rsp+")) && call.is_none() => {
                note("restore registers")
            }
            "sub" | "add" if first == "rsp" => note("stack frame"),
            "xor" if second == "rsp" => note("stack cookie"),
            _ if call.is_some() && (ARGUMENTS.contains(&first) || STACK_ARGUMENTS.iter().any(|slot| first.starts_with(slot))) => {
                note("arguments")
            }
            _ => {}
        }
    }
    if found == ["arguments"]
        && let Some(name) = call.and_then(name)
    {
        return format!("{name} arguments");
    }
    found.join(", ")
}

/// x86-64 registers a callee keeps (Microsoft and System V).
const CALLEE_SAVED: [&str; 8] = ["rbx", "rbp", "rsi", "rdi", "r12", "r13", "r14", "r15"];
/// Where a call's first arguments go (Microsoft x64, then System V's).
const ARGUMENTS: [&str; 22] = [
    "rcx", "ecx", "cx", "cl", "rdx", "edx", "dx", "dl", "r8", "r8d", "r8w", "r8b", "r9", "r9d", "r9w", "r9b", "rdi", "edi", "rsi", "esi",
    "xmm0", "xmm1",
];
/// The stack slots of a Microsoft x64 call's fifth and later arguments.
const STACK_ARGUMENTS: [&str; 4] = ["[rsp+20h]", "[rsp+28h]", "[rsp+30h]", "[rsp+38h]"];

/// "15 instructions".
pub fn count_words(count: usize) -> String {
    if count == 1 { "1 instruction".to_owned() } else { format!("{count} instructions") }
}

/// A card's title: the function's name on the entry, `loc_…` on a block
/// a jump reaches, the bare address on one only fallen into.
pub fn title(block: &Block, entry: Option<&str>, jumped_to: bool) -> String {
    match entry {
        Some(name) => name.to_owned(),
        None if jumped_to => format!("loc_{:x}", block.start),
        None => format!("{:x}", block.start),
    }
}

/// Whether a branch (not a fall-through) reaches `start`.
pub fn jumped_to(blocks: &[Block], start: u64) -> bool {
    blocks.iter().any(|block| {
        block.instructions.last().is_some_and(|last| {
            matches!(last.flow, Flow::Branch | Flow::ConditionalBranch | Flow::IndirectBranch)
                // A table's case may start right after its jump.
                && last.successors.iter().any(|&to| to == start && (last.flow == Flow::IndirectBranch || to != last.end()))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    fn import(instruction: &GraphInstruction) -> Option<String> {
        instruction.import.clone()
    }

    #[test]
    fn a_long_block_folds_what_doesnt_move_the_flow() {
        let graph = super::super::switch_graph();
        // The entry: its frame folds; the compare and `ja` show.
        assert_eq!(
            rows(&graph.blocks[0], true, false, &import),
            vec![Row::More { count: 7, words: "stack frame".into() }, Row::Instruction(7), Row::Instruction(8),]
        );
        // Case 5 keeps its first instruction and its last two.
        let case = &graph.blocks[graph.block_starting(0x180001075).unwrap()];
        assert_eq!(
            rows(case, false, false, &import),
            vec![Row::Instruction(0), Row::More { count: 3, words: String::new() }, Row::Instruction(4), Row::Instruction(5),]
        );
        // Opened, or short, every instruction shows.
        assert_eq!(rows(case, false, true, &import).len(), 6);
        assert_eq!(rows(graph.blocks.last().unwrap(), false, false, &import).len(), 3);
        assert_eq!(Row::more_label(6, "ReadFile arguments"), "\u{2026} 6 more: ReadFile arguments");
        assert_eq!(Row::more_label(2, ""), "\u{2026} 2 more");
    }

    #[test]
    fn a_calls_arguments_fold_under_its_name() {
        let block = Block::parse(&serde_json::json!({"start": "0x401000", "successors": [], "instructions": [
            {"address": "0x401000", "size": 3, "bytes": "4889c3", "flow": "next", "successors": ["0x401003"], "text": "mov rbx,rax"},
            {"address": "0x401003", "size": 3, "bytes": "4889d9", "flow": "next", "successors": ["0x401006"], "text": "mov rcx,rbx"},
            {"address": "0x401006", "size": 5, "bytes": "ba00040000", "flow": "next", "successors": ["0x40100b"], "text": "mov edx,400h"},
            {"address": "0x40100b", "size": 3, "bytes": "4d31c0", "flow": "next", "successors": ["0x40100e"], "text": "xor r8,r8"},
            {"address": "0x40100e", "size": 6, "bytes": "ff15ec0f0000", "flow": "indirect_call", "successors": ["0x401014"],
                "text": "call qword ptr [402000h]", "pe_import": {"target": {"name": {"text": "ReadFile"}}}},
            {"address": "0x401014", "size": 2, "bytes": "85c0", "flow": "next", "successors": ["0x401016"], "text": "test eax,eax"},
            {"address": "0x401016", "size": 1, "bytes": "c3", "flow": "return", "successors": [], "text": "ret"}
        ]}))
        .unwrap();
        assert_eq!(
            rows(&block, false, false, &import),
            vec![
                Row::Instruction(0),
                Row::More { count: 3, words: "ReadFile arguments".into() },
                Row::Instruction(4),
                Row::Instruction(5),
                Row::Instruction(6),
            ]
        );
    }

    #[test]
    fn titles_name_the_entry_and_the_blocks_jumps_reach() {
        let graph = super::super::switch_graph();
        assert_eq!(title(&graph.blocks[0], Some("adjust_sample"), false), "adjust_sample");
        assert!(!jumped_to(&graph.blocks, 0x18000101e), "only fallen into");
        assert_eq!(title(&graph.blocks[1], None, false), "18000101e");
        // The first case starts right after `jmp rax`, yet the table reaches it.
        assert!(jumped_to(&graph.blocks, 0x180001032));
        assert!(jumped_to(&graph.blocks, 0x180001096), "`ja` reaches the default");
        assert!(jumped_to(&graph.blocks, 0x1800010a1));
        assert_eq!(title(graph.blocks.last().unwrap(), None, true), "loc_1800010a1");
        assert_eq!(count_words(15), "15 instructions");
        assert_eq!(count_words(1), "1 instruction");
        assert_eq!(height(2), 68.);
        assert_eq!(height(4), 100.);
    }
}
