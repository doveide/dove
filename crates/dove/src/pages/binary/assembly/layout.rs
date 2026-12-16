//! The assembly listing's layout, decided without a window: which row holds
//! an address, and the jump arrows between rows with their lanes.

use dove_binary::wire::instructions::Instruction;
use dove_disasm::lanes::{self, Arrow};

/// Jump arrow lanes in the gutter.
pub const MAX_LANES: usize = 4;

/// A jump drawn from one row to another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArrowRow {
    pub from: usize,
    pub to: usize,
    pub lane: usize,
    /// The jump goes up (a loop).
    pub backward: bool,
}

/// One arrow's piece in a row's gutter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArrowPart {
    pub lane: usize,
    /// The row is the jump (`starts`) or its target (`ends`).
    pub starts: bool,
    pub ends: bool,
    /// The row is the arrow's top or bottom end.
    pub top: bool,
    pub bottom: bool,
    pub backward: bool,
    pub from: usize,
    pub to: usize,
}

/// The row of the instruction holding `address` (rows are sorted by
/// address).
pub fn row_at(instructions: &[Instruction], address: u64) -> Option<usize> {
    let index = instructions.partition_point(|instruction| instruction.end() <= address);
    instructions.get(index).filter(|instruction| instruction.contains(address)).map(|_| index)
}

/// Arrows for the branches whose target is a row of the listing. Calls
/// leave the function and get no arrow.
pub fn arrows(instructions: &[Instruction]) -> Vec<ArrowRow> {
    let jumps: Vec<Arrow> = instructions
        .iter()
        .enumerate()
        .filter_map(|(from, instruction)| {
            let target = instruction.target.as_ref().filter(|target| !target.is_call())?;
            let to = instructions.binary_search_by_key(&target.address, |row| row.address).ok()?;
            (to != from).then_some(Arrow { from, to })
        })
        .collect();
    let assigned = lanes::assign(&jumps, MAX_LANES);
    jumps
        .iter()
        .zip(assigned)
        .map(|(arrow, lane)| ArrowRow { from: arrow.from, to: arrow.to, lane, backward: arrow.is_backward() })
        .collect()
}

/// Whether the flow leaves `instruction` other than to the next one and
/// back: a branch (taken or not) or a return. A call comes back.
pub fn leaves(instruction: &Instruction) -> bool {
    let mnemonic = super::format::split(&instruction.text).0.to_ascii_lowercase();
    super::format::is_branch(&mnemonic) && !mnemonic.contains("call")
}

/// Each row that starts a block: a branch lands on it, or the flow left
/// the row before.
pub fn block_starts(instructions: &[Instruction], arrows: &[ArrowRow]) -> Vec<bool> {
    let mut starts: Vec<bool> = (0..instructions.len()).map(|row| row > 0 && leaves(&instructions[row - 1])).collect();
    for arrow in arrows {
        if let Some(start) = starts.get_mut(arrow.to) {
            *start = true;
        }
    }
    starts
}

/// The pieces of arrows passing through `row`.
pub fn arrows_through(arrows: &[ArrowRow], row: usize) -> Vec<ArrowPart> {
    arrows
        .iter()
        .filter(|arrow| arrow.from.min(arrow.to) <= row && row <= arrow.from.max(arrow.to))
        .map(|arrow| ArrowPart {
            lane: arrow.lane,
            starts: arrow.from == row,
            ends: arrow.to == row,
            top: arrow.from.min(arrow.to) == row,
            bottom: arrow.from.max(arrow.to) == row,
            backward: arrow.backward,
            from: arrow.from,
            to: arrow.to,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use dove_binary::wire::instructions::Target;

    use super::*;

    fn instruction(address: u64, size: u64, target: Option<(u64, &str)>) -> Instruction {
        Instruction {
            address,
            size,
            text: "op".to_owned(),
            target: target.map(|(address, kind)| Target { address, kind: kind.to_owned(), name: None }),
            ..Instruction::default()
        }
    }

    #[test]
    fn an_address_inside_an_instruction_finds_its_row() {
        let rows = [instruction(0x10, 2, None), instruction(0x12, 5, None), instruction(0x17, 1, None)];
        assert_eq!(row_at(&rows, 0x12), Some(1));
        assert_eq!(row_at(&rows, 0x16), Some(1));
        assert_eq!(row_at(&rows, 0x17), Some(2));
        assert_eq!(row_at(&rows, 0x18), None);
        assert_eq!(row_at(&rows, 0x0f), None);
    }

    #[test]
    fn branches_inside_the_listing_get_arrows_calls_do_not() {
        let rows = [
            instruction(0x10, 2, None),
            instruction(0x12, 2, Some((0x18, "branch"))),
            instruction(0x14, 5, Some((0x2000, "call"))),
            instruction(0x19, 2, Some((0x10, "branch"))),
            instruction(0x1b, 2, Some((0x9000, "branch"))),
        ];
        // 0x18 is not a row: no arrow for the first jump.
        let arrows = arrows(&rows);
        assert_eq!(arrows, [ArrowRow { from: 3, to: 0, lane: 0, backward: true }]);
        let parts = arrows_through(&arrows, 1);
        assert_eq!(parts.len(), 1);
        assert!(!parts[0].starts && !parts[0].ends && !parts[0].top && !parts[0].bottom);
        assert!(arrows_through(&arrows, 0)[0].ends);
        assert!(arrows_through(&arrows, 4).is_empty());
    }

    #[test]
    fn blocks_start_after_a_branch_and_where_one_lands() {
        let mut rows = vec![
            instruction(0x10, 2, None),
            instruction(0x12, 2, Some((0x18, "branch"))),
            instruction(0x14, 4, None),
            instruction(0x18, 5, Some((0x3000, "call"))),
            instruction(0x1d, 1, None),
        ];
        rows[1].text = "je short 0000000000000018h".to_owned();
        rows[3].text = "call 0000000000003000h".to_owned();
        rows[4].text = "ret".to_owned();
        let arrows = arrows(&rows);
        assert_eq!(block_starts(&rows, &arrows), [false, false, true, true, false]);
        assert!(leaves(&rows[1]) && leaves(&rows[4]) && !leaves(&rows[3]) && !leaves(&rows[0]));
    }

    #[test]
    fn overlapping_jumps_take_different_lanes() {
        let rows = [
            instruction(0x10, 2, Some((0x16, "branch"))),
            instruction(0x12, 2, Some((0x14, "branch"))),
            instruction(0x14, 2, None),
            instruction(0x16, 2, None),
        ];
        let arrows = arrows(&rows);
        assert_eq!(arrows.len(), 2);
        assert_ne!(arrows[0].lane, arrows[1].lane);
        assert!(arrows.iter().all(|arrow| !arrow.backward));
    }
}
