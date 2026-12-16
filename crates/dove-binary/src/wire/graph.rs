//! A function's control-flow graph as the decompiler saved it
//! (`read_pinned_function` with the decompile's `graph_artifact_id`): its
//! basic blocks with their instructions and successors, read page by page.
//!
//! The engine lists successors as addresses only; what an edge is (the
//! jump taken, the fall-through, the only way on, a switch case) is derived
//! here from the order and the block's last instruction, as Zword's own
//! client does: a conditional branch lists `[target, next]`.

use serde_json::{Value, json};

use super::common::{Status, hex, page_number, parse_address, reply_message, string_list};
use super::decompile::{hex_size, instruction_bytes};
use super::text;

/// Blocks per page: the tool's largest page.
pub const PAGE_BLOCKS: usize = 16;
/// Blocks read at most: every block of nearly any function; pages stop
/// here.
pub const MAX_BLOCKS: usize = 4096;

/// `read_pinned_function` arguments: one page of the graph saved as
/// `artifact_id` for the function starting at `address`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadPinnedFunction {
    pub binary_id: String,
    pub address: u64,
    pub artifact_id: String,
    /// In blocks.
    pub offset: usize,
}

impl ReadPinnedFunction {
    pub fn arguments(&self) -> Value {
        json!({
            "binary_id": self.binary_id,
            "address": hex(self.address),
            "artifact_id": self.artifact_id,
            "offset": self.offset,
            "limit": PAGE_BLOCKS,
        })
    }
}

/// How control leaves an instruction (the engine's `flow` label).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Flow {
    Next,
    Call,
    IndirectCall,
    ConditionalBranch,
    Branch,
    IndirectBranch,
    Return,
    Trap,
    /// A label this client doesn't know (opaque, invalid, an ISA's own).
    Other(String),
}

impl Flow {
    pub fn parse(value: &Value) -> Flow {
        match value.as_str().unwrap_or_default() {
            "next" => Flow::Next,
            "call" => Flow::Call,
            "indirect_call" => Flow::IndirectCall,
            "conditional_branch" => Flow::ConditionalBranch,
            "branch" => Flow::Branch,
            "indirect_branch" => Flow::IndirectBranch,
            "return" => Flow::Return,
            "trap" => Flow::Trap,
            other => Flow::Other(text::label(other)),
        }
    }

    pub fn is_call(&self) -> bool {
        matches!(self, Flow::Call | Flow::IndirectCall)
    }
}

/// One instruction of a block (observed bytes, decoded text).
#[derive(Debug, Clone, PartialEq)]
pub struct GraphInstruction {
    pub address: u64,
    pub size: u64,
    /// Hexadecimal digits.
    pub bytes: String,
    /// The disassembly as the engine writes it (escaped).
    pub text: String,
    pub flow: Flow,
    /// Where control goes next, as the engine recorded it.
    pub successors: Vec<u64>,
    /// The imported function a call through an import slot reaches.
    pub import: Option<String>,
    /// An indirect jump the engine read a jump table for.
    pub jump_table: bool,
}

impl GraphInstruction {
    pub fn parse(value: &Value) -> Option<GraphInstruction> {
        let address = parse_address(&value["address"])?;
        let bytes = instruction_bytes(value).unwrap_or_default();
        let size = value["size"].as_u64().unwrap_or_else(|| hex_size(&bytes));
        Some(GraphInstruction {
            address,
            size,
            bytes,
            text: text::listing(value["text"].as_str().unwrap_or_default()).0,
            flow: Flow::parse(&value["flow"]),
            successors: addresses(&value["successors"]),
            import: value["pe_import"]["target"]["name"]["text"].as_str().map(text::label),
            jump_table: !value["jump_table"].is_null(),
        })
    }

    /// The address after it.
    pub fn end(&self) -> u64 {
        self.address.saturating_add(self.size.max(1))
    }

    /// A direct call's or branch's destination: the successor that is not
    /// the next instruction, else (a call, whose successor is only the
    /// return) the address its operand names.
    pub fn target(&self) -> Option<u64> {
        match self.flow {
            Flow::Call | Flow::ConditionalBranch | Flow::Branch => {
                self.successors.iter().copied().find(|&to| to != self.end()).or_else(|| operand_address(&self.text))
            }
            _ => None,
        }
    }
}

/// What an edge of the graph is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EdgeKind {
    /// A conditional branch's jump, taken.
    Taken,
    /// A conditional branch's fall-through: not taken.
    NotTaken,
    /// The only way on (a jump, or running into the next block).
    Always,
    /// One case of a switch (an indirect jump through a table, or more
    /// than two ways on).
    Switch,
}

/// One basic block.
#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    pub start: u64,
    pub instructions: Vec<GraphInstruction>,
    pub successors: Vec<u64>,
}

impl Block {
    pub fn parse(value: &Value) -> Option<Block> {
        let start = parse_address(&value["start"])?;
        let instructions = value["instructions"].as_array()?.iter().map(GraphInstruction::parse).collect::<Option<Vec<_>>>()?;
        Some(Block { start, instructions, successors: addresses(&value["successors"]) })
    }

    /// The address after its last instruction.
    pub fn end(&self) -> u64 {
        self.instructions.last().map_or(self.start, GraphInstruction::end)
    }

    pub fn contains(&self, address: u64) -> bool {
        self.instructions.iter().any(|instruction| (instruction.address..instruction.end()).contains(&address))
    }

    /// Its distinct successors, in the engine's order, each with what the
    /// edge to it is.
    pub fn exits(&self) -> Vec<(u64, EdgeKind)> {
        let mut distinct: Vec<u64> = Vec::with_capacity(self.successors.len());
        for &to in &self.successors {
            if !distinct.contains(&to) {
                distinct.push(to);
            }
        }
        let last = self.instructions.last();
        let switch = last.is_some_and(|last| last.jump_table || last.flow == Flow::IndirectBranch);
        match distinct.len() {
            2 if !switch => {
                // A conditional branch is listed `[target, next]`; the next
                // instruction is the fall-through wherever it is listed.
                let fall = if last.is_some_and(|last| last.size > 0 && distinct[0] == last.end()) { 0 } else { 1 };
                distinct
                    .into_iter()
                    .enumerate()
                    .map(|(index, to)| (to, if index == fall { EdgeKind::NotTaken } else { EdgeKind::Taken }))
                    .collect()
            }
            1 if !switch => vec![(distinct[0], EdgeKind::Always)],
            _ => distinct.into_iter().map(|to| (to, EdgeKind::Switch)).collect(),
        }
    }
}

/// One page of `read_pinned_function`.
#[derive(Debug, Clone, PartialEq)]
pub struct GraphPage {
    pub status: Status,
    /// `x86_64`, `aarch64`…
    pub architecture: Option<String>,
    pub offset: usize,
    pub block_count: usize,
    pub instruction_count: usize,
    pub blocks: Vec<Block>,
    pub next_offset: Option<usize>,
    pub warnings: Vec<String>,
}

impl GraphPage {
    /// A page, or the engine's message when the reply has none (an
    /// unknown pin, a file without native code).
    pub fn parse(reply: &Value) -> Result<GraphPage, String> {
        let status = Status::parse(&reply["status"]);
        let (Some(block_count), Some(rows)) = (page_number(&reply["block_count"]), reply["blocks"].as_array()) else {
            return Err(reply_message(reply, "Dove couldn't read this function's graph."));
        };
        let blocks = rows.iter().map(Block::parse).collect::<Option<Vec<_>>>().ok_or("A block of the graph could not be read.")?;
        Ok(GraphPage {
            status,
            architecture: reply["architecture"].as_str().map(text::label),
            offset: page_number(&reply["offset"]).unwrap_or_default(),
            block_count,
            instruction_count: page_number(&reply["instruction_count"]).unwrap_or_default(),
            blocks,
            next_offset: page_number(&reply["next_offset"]),
            warnings: string_list(&reply["warnings"]),
        })
    }
}

/// A function's graph, as far as read.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FunctionGraph {
    pub entry: u64,
    pub status: Status,
    pub architecture: Option<String>,
    /// In the engine's order: the entry first, then by address.
    pub blocks: Vec<Block>,
    pub block_count: usize,
    pub instruction_count: usize,
    pub warnings: Vec<String>,
}

impl FunctionGraph {
    pub fn new(entry: u64) -> FunctionGraph {
        FunctionGraph { entry, ..FunctionGraph::default() }
    }

    /// Add the next page; the offset of the page after it, while there is
    /// one to read. A page out of order, or of another count, is refused.
    pub fn append(&mut self, page: GraphPage) -> Result<Option<usize>, String> {
        if page.offset != self.blocks.len() || (!self.blocks.is_empty() && page.block_count != self.block_count) {
            return Err("The graph changed while its pages loaded.".to_owned());
        }
        if self.blocks.is_empty() || page.status == Status::Partial {
            self.status = page.status;
        }
        self.architecture = self.architecture.take().or(page.architecture);
        self.block_count = page.block_count;
        self.instruction_count = page.instruction_count;
        let room = MAX_BLOCKS.saturating_sub(self.blocks.len());
        self.blocks.extend(page.blocks.into_iter().take(room));
        for warning in page.warnings {
            if !self.warnings.contains(&warning) {
                self.warnings.push(warning);
            }
        }
        Ok(page.next_offset.filter(|&next| next == self.blocks.len() && next < MAX_BLOCKS))
    }

    /// The block starting at `address`.
    pub fn block_starting(&self, address: u64) -> Option<usize> {
        self.blocks.iter().position(|block| block.start == address)
    }

    /// The block holding the instruction at `address`.
    pub fn block_holding(&self, address: u64) -> Option<usize> {
        self.blocks.iter().position(|block| block.contains(address))
    }
}

/// The address a direct call or branch names: `call 0000000140023AE0h`,
/// `jmp short 0x401000`.
fn operand_address(text: &str) -> Option<u64> {
    let operand = text.split_whitespace().last()?;
    match operand.strip_suffix(['h', 'H']) {
        Some(digits) => u64::from_str_radix(digits, 16).ok(),
        None => u64::from_str_radix(operand.strip_prefix("0x")?, 16).ok(),
    }
}

fn addresses(value: &Value) -> Vec<u64> {
    value.as_array().map(|items| items.iter().filter_map(parse_address).collect()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn insn(address: u64, size: u64, flow: &str, successors: &[u64]) -> Value {
        let successors: Vec<String> = successors.iter().map(|&to| hex(to)).collect();
        json!({"address": hex(address), "size": size, "bytes": "90".repeat(size as usize), "flow": flow, "successors": successors, "text": "x"})
    }

    fn block(start: u64, instructions: Vec<Value>, successors: &[u64]) -> Block {
        let successors: Vec<String> = successors.iter().map(|&to| hex(to)).collect();
        Block::parse(&json!({"start": hex(start), "instructions": instructions, "successors": successors})).unwrap()
    }

    #[test]
    fn a_conditional_branch_jumps_to_its_target_and_falls_through_to_the_next_instruction() {
        // As the engine lists a conditional branch: [target, next].
        let je = block(0x10, vec![insn(0x10, 6, "conditional_branch", &[0x40, 0x16])], &[0x40, 0x16]);
        assert_eq!(je.exits(), vec![(0x40, EdgeKind::Taken), (0x16, EdgeKind::NotTaken)]);
        // The order doesn't matter: the next instruction falls through.
        let swapped = block(0x10, vec![insn(0x10, 6, "conditional_branch", &[0x16, 0x40])], &[0x16, 0x40]);
        assert_eq!(swapped.exits(), vec![(0x16, EdgeKind::NotTaken), (0x40, EdgeKind::Taken)]);
        let jmp = block(0x20, vec![insn(0x20, 2, "branch", &[0x40])], &[0x40, 0x40]);
        assert_eq!(jmp.exits(), vec![(0x40, EdgeKind::Always)], "a repeated successor is one edge");
        let into_next = block(0x30, vec![insn(0x30, 1, "next", &[0x31])], &[0x31]);
        assert_eq!(into_next.exits(), vec![(0x31, EdgeKind::Always)]);
        let ret = block(0x40, vec![insn(0x40, 1, "return", &[])], &[]);
        assert!(ret.exits().is_empty());
    }

    #[test]
    fn a_jump_table_or_many_ways_on_is_a_switch() {
        let many = block(0x10, vec![insn(0x10, 2, "indirect_branch", &[])], &[0x20, 0x30, 0x40]);
        assert_eq!(many.exits(), vec![(0x20, EdgeKind::Switch), (0x30, EdgeKind::Switch), (0x40, EdgeKind::Switch)]);
        let mut table = insn(0x10, 3, "indirect_branch", &[0x20, 0x30]);
        table["jump_table"] = json!({"table_address": "0x900"});
        let two_cases = block(0x10, vec![table], &[0x20, 0x30]);
        assert!(two_cases.instructions[0].jump_table);
        assert_eq!(two_cases.exits(), vec![(0x20, EdgeKind::Switch), (0x30, EdgeKind::Switch)]);
    }

    fn recorded(json: &str) -> Value {
        serde_json::from_str(json).unwrap()
    }

    /// The graph of the switch fixture (`adjust_sample`): three pages.
    fn switch_graph() -> FunctionGraph {
        let mut graph = FunctionGraph::new(0x180001000);
        for page in [
            include_str!("../../tests/fixtures/graph-switch-0.json"),
            include_str!("../../tests/fixtures/graph-switch-1.json"),
            include_str!("../../tests/fixtures/graph-switch-2.json"),
        ] {
            graph.append(GraphPage::parse(&recorded(page)).unwrap()).unwrap();
        }
        graph
    }

    #[test]
    fn the_switch_fixtures_graph_reads_in_three_pages() {
        let first = GraphPage::parse(&recorded(include_str!("../../tests/fixtures/graph-switch-0.json"))).unwrap();
        let mut graph = FunctionGraph::new(0x180001000);
        assert_eq!(graph.append(first.clone()).unwrap(), Some(4));
        let args = ReadPinnedFunction { binary_id: "ab".into(), address: 0x180001000, artifact_id: "cd".into(), offset: 4 }.arguments();
        assert_eq!(args, json!({"binary_id": "ab", "address": "0x180001000", "artifact_id": "cd", "offset": 4, "limit": 16}));
        // A page that doesn't follow is refused.
        assert!(graph.append(first).is_err());

        let graph = switch_graph();
        assert_eq!((graph.blocks.len(), graph.block_count, graph.instruction_count), (11, 11, 49));
        assert_eq!(graph.status, Status::Complete);
        assert_eq!(graph.architecture.as_deref(), Some("x86_64"));
        // `ja` to the default case, else into the table dispatch.
        let entry = &graph.blocks[0];
        assert_eq!((entry.start, entry.instructions.len(), entry.end()), (0x180001000, 9, 0x18000101e));
        assert_eq!(entry.exits(), vec![(0x180001096, EdgeKind::Taken), (0x18000101e, EdgeKind::NotTaken)]);
        assert_eq!(entry.instructions[8].target(), Some(0x180001096));
        // `jmp rax` through the jump table: seven cases.
        let dispatch = &graph.blocks[1];
        assert!(dispatch.instructions.last().unwrap().jump_table);
        let cases = dispatch.exits();
        assert_eq!(cases.len(), 7);
        assert!(cases.iter().all(|(_, kind)| *kind == EdgeKind::Switch));
        // Each case jumps to the join; the default runs into it.
        assert_eq!(graph.blocks[2].exits(), vec![(0x1800010a1, EdgeKind::Always)]);
        let default = &graph.blocks[graph.block_starting(0x180001096).unwrap()];
        assert_eq!(default.exits(), vec![(0x1800010a1, EdgeKind::Always)]);
        let join = graph.blocks.last().unwrap();
        assert_eq!((join.start, join.exits()), (0x1800010a1, vec![]));
        assert_eq!(join.instructions.last().unwrap().flow, Flow::Return);
        assert_eq!(graph.block_holding(0x180001079), graph.block_starting(0x180001075));
        assert_eq!(graph.block_starting(0x180001079), None);
    }

    #[test]
    fn calls_name_their_import_or_their_target() {
        // A call through an import slot, as the engine writes it.
        let slot = GraphInstruction::parse(&json!({"address": "0x401000", "size": 6, "bytes": "ff1500100000", "flow": "indirect_call",
            "successors": ["0x401006"], "text": "call qword ptr [402000h]",
            "pe_import": {"target": {"name": {"text": "CloseHandle"}, "slot_address": "0x402000"}}}))
        .unwrap();
        assert_eq!((slot.flow.is_call(), slot.import.as_deref(), slot.target()), (true, Some("CloseHandle"), None));
        // A direct call lists only its return as a successor: the operand names it.
        let direct = GraphInstruction::parse(&json!({"address": "0x401010", "size": 5, "bytes": "e8eb0f0000", "flow": "call",
            "successors": ["0x401015"], "text": "call 0000000000402000h"}))
        .unwrap();
        assert_eq!(direct.target(), Some(0x402000));
        assert_eq!(direct.import, None);
    }

    #[test]
    fn a_reply_without_a_graph_says_why() {
        let reply = json!({"status": "not_found", "message": "no graph pinned as cd"});
        assert_eq!(GraphPage::parse(&reply).unwrap_err(), "no graph pinned as cd");
    }
}
