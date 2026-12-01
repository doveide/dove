//! A function's control flow: basic blocks, their edges, dominators, and
//! the loops (back-edges and their natural loops, nested).

use crate::{
    Arch,
    isa::{self, Flow},
    objdump::Insn,
};

/// A run of instructions entered only at the top and left only at the
/// bottom.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    /// Instruction indices, `start..end`.
    pub start: usize,
    pub end: usize,
    pub succs: Vec<usize>,
    pub preds: Vec<usize>,
    /// A jump or branch in the function lands here (it gets a label).
    pub is_target: bool,
}

/// A natural loop: its header and every block that can reach a back-edge
/// to it without passing the header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Loop {
    pub header: usize,
    /// Sorted block indices, the header included.
    pub blocks: Vec<usize>,
    /// The blocks whose edge goes back to the header.
    pub latches: Vec<usize>,
    /// The loop directly around this one.
    pub parent: Option<usize>,
    /// 1 for an outermost loop.
    pub depth: u32,
}

impl Loop {
    pub fn contains(&self, block: usize) -> bool {
        self.blocks.binary_search(&block).is_ok()
    }
}

/// A function's blocks and loops.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cfg {
    pub blocks: Vec<Block>,
    /// The block each instruction is in.
    pub block_of: Vec<usize>,
    pub loops: Vec<Loop>,
    /// Some cycle has no single entry (it shows as no loop).
    pub irreducible: bool,
}

impl Cfg {
    /// Build the graph of `insns` (one function, by address).
    pub fn build(arch: Arch, insns: &[Insn]) -> Cfg {
        if insns.is_empty() {
            return Cfg::default();
        }
        let index_of = |addr: u64| insns.binary_search_by_key(&addr, |insn| insn.addr).ok();
        let flows: Vec<Flow> = insns
            .iter()
            .map(|insn| isa::flow(arch, &insn.mnemonic, &insn.operands))
            .collect();
        let mut leader = vec![false; insns.len()];
        let mut targeted = vec![false; insns.len()];
        leader[0] = true;
        for (ix, insn) in insns.iter().enumerate() {
            let flow = flows[ix];
            if matches!(flow, Flow::Jump | Flow::Branch)
                && let Some(target) = insn.target.and_then(index_of)
            {
                leader[target] = true;
                targeted[target] = true;
            }
            if flow.ends_block() && ix + 1 < insns.len() {
                leader[ix + 1] = true;
            }
        }
        let starts: Vec<usize> = (0..insns.len()).filter(|ix| leader[*ix]).collect();
        let mut blocks: Vec<Block> = starts
            .iter()
            .enumerate()
            .map(|(bx, &start)| Block {
                start,
                end: starts.get(bx + 1).copied().unwrap_or(insns.len()),
                succs: Vec::new(),
                preds: Vec::new(),
                is_target: targeted[start],
            })
            .collect();
        let mut block_of = vec![0; insns.len()];
        for (bx, block) in blocks.iter().enumerate() {
            for slot in &mut block_of[block.start..block.end] {
                *slot = bx;
            }
        }
        for bx in 0..blocks.len() {
            let last = blocks[bx].end - 1;
            let flow = flows[last];
            let mut succs = Vec::new();
            if matches!(flow, Flow::Jump | Flow::Branch)
                && let Some(target) = insns[last].target.and_then(index_of)
            {
                succs.push(block_of[target]);
            }
            if flow.falls_through() && bx + 1 < blocks.len() {
                succs.push(bx + 1);
            }
            succs.dedup();
            for &succ in &succs {
                blocks[succ].preds.push(bx);
            }
            blocks[bx].succs = succs;
        }
        let mut cfg = Cfg {
            blocks,
            block_of,
            loops: Vec::new(),
            irreducible: false,
        };
        cfg.find_loops();
        cfg
    }

    /// Blocks reachable from the entry, in reverse postorder.
    fn reverse_postorder(&self) -> Vec<usize> {
        let mut seen = vec![false; self.blocks.len()];
        let mut order = Vec::with_capacity(self.blocks.len());
        // Iterative DFS: (block, next successor to visit).
        let mut stack = vec![(0usize, 0usize)];
        seen[0] = true;
        while let Some((block, next)) = stack.pop() {
            if let Some(&succ) = self.blocks[block].succs.get(next) {
                stack.push((block, next + 1));
                if !seen[succ] {
                    seen[succ] = true;
                    stack.push((succ, 0));
                }
            } else {
                order.push(block);
            }
        }
        order.reverse();
        order
    }

    /// Immediate dominators (Cooper, Harvey and Kennedy's iteration);
    /// `None` for unreachable blocks.
    fn dominators(&self, rpo: &[usize]) -> Vec<Option<usize>> {
        let mut position = vec![usize::MAX; self.blocks.len()];
        for (ix, &block) in rpo.iter().enumerate() {
            position[block] = ix;
        }
        let mut idom: Vec<Option<usize>> = vec![None; self.blocks.len()];
        idom[0] = Some(0);
        let intersect = |idom: &[Option<usize>], mut a: usize, mut b: usize| {
            while a != b {
                while position[a] > position[b] {
                    a = idom[a].unwrap_or(0);
                }
                while position[b] > position[a] {
                    b = idom[b].unwrap_or(0);
                }
            }
            a
        };
        let mut changed = true;
        while changed {
            changed = false;
            for &block in rpo.iter().skip(1) {
                let mut new = None;
                for &pred in &self.blocks[block].preds {
                    if idom[pred].is_none() {
                        continue;
                    }
                    new = Some(match new {
                        None => pred,
                        Some(current) => intersect(&idom, pred, current),
                    });
                }
                if new.is_some() && idom[block] != new {
                    idom[block] = new;
                    changed = true;
                }
            }
        }
        idom
    }

    fn dominates(idom: &[Option<usize>], a: usize, mut b: usize) -> bool {
        loop {
            if a == b {
                return true;
            }
            match idom[b] {
                Some(parent) if parent != b => b = parent,
                _ => return false,
            }
        }
    }

    fn find_loops(&mut self) {
        let rpo = self.reverse_postorder();
        let idom = self.dominators(&rpo);
        let mut position = vec![usize::MAX; self.blocks.len()];
        for (ix, &block) in rpo.iter().enumerate() {
            position[block] = ix;
        }
        // Back-edges, grouped by header.
        let mut by_header: Vec<(usize, Vec<usize>)> = Vec::new();
        for &block in &rpo {
            for &succ in &self.blocks[block].succs {
                if Self::dominates(&idom, succ, block) {
                    match by_header.iter_mut().find(|(header, _)| *header == succ) {
                        Some((_, latches)) => latches.push(block),
                        None => by_header.push((succ, vec![block])),
                    }
                } else if position[succ] <= position[block] {
                    // A retreating edge into a block that doesn't dominate.
                    self.irreducible = true;
                }
            }
        }
        let mut loops: Vec<Loop> = by_header
            .into_iter()
            .map(|(header, latches)| {
                let mut body = vec![false; self.blocks.len()];
                body[header] = true;
                let mut work: Vec<usize> = latches.clone();
                while let Some(block) = work.pop() {
                    if body[block] {
                        continue;
                    }
                    body[block] = true;
                    work.extend(self.blocks[block].preds.iter().copied().filter(|pred| idom[*pred].is_some()));
                }
                let blocks: Vec<usize> = (0..self.blocks.len()).filter(|bx| body[*bx]).collect();
                Loop {
                    header,
                    blocks,
                    latches,
                    parent: None,
                    depth: 1,
                }
            })
            .collect();
        // Outer loops first, then by address.
        loops.sort_by(|a, b| b.blocks.len().cmp(&a.blocks.len()).then(a.header.cmp(&b.header)));
        for ix in 0..loops.len() {
            let parent = (0..loops.len())
                .filter(|&other| other != ix)
                .filter(|&other| {
                    loops[other].blocks.len() > loops[ix].blocks.len()
                        && loops[ix].blocks.iter().all(|block| loops[other].contains(*block))
                })
                .min_by_key(|&other| loops[other].blocks.len());
            loops[ix].parent = parent;
        }
        for ix in 0..loops.len() {
            let mut depth = 1;
            let mut current = loops[ix].parent;
            while let Some(parent) = current {
                depth += 1;
                current = loops[parent].parent;
            }
            loops[ix].depth = depth;
        }
        loops.sort_by(|a, b| a.header.cmp(&b.header).then(a.depth.cmp(&b.depth)));
        // Re-point parents after the sort.
        let headers: Vec<(usize, usize)> = loops.iter().map(|lp| (lp.header, lp.blocks.len())).collect();
        let mut parents = Vec::with_capacity(loops.len());
        for lp in &loops {
            let parent = headers
                .iter()
                .enumerate()
                .filter(|(_, (_, size))| *size > lp.blocks.len())
                .filter(|(other, _)| lp.blocks.iter().all(|block| loops[*other].contains(*block)))
                .min_by_key(|(_, (_, size))| *size)
                .map(|(ix, _)| ix);
            parents.push(parent);
        }
        for (lp, parent) in loops.iter_mut().zip(parents) {
            lp.parent = parent;
        }
        self.loops = loops;
    }

    /// The innermost loop around instruction `insn`.
    pub fn innermost_loop(&self, insn: usize) -> Option<usize> {
        let block = *self.block_of.get(insn)?;
        self.loops
            .iter()
            .enumerate()
            .filter(|(_, lp)| lp.contains(block))
            .max_by_key(|(_, lp)| lp.depth)
            .map(|(ix, _)| ix)
    }

    /// Instruction indices of `lp`, in address order.
    pub fn loop_insns(&self, lp: &Loop) -> Vec<usize> {
        lp.blocks
            .iter()
            .flat_map(|&block| self.blocks[block].start..self.blocks[block].end)
            .collect()
    }

    /// The innermost loops (no loop nested inside).
    pub fn innermost_loops(&self) -> Vec<usize> {
        (0..self.loops.len())
            .filter(|&ix| !self.loops.iter().any(|other| other.parent == Some(ix)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn insn(addr: u64, mnemonic: &str, target: Option<u64>) -> Insn {
        Insn {
            addr,
            mnemonic: mnemonic.into(),
            operands: String::new(),
            target,
            comment: None,
            source: None,
        }
    }

    /// The frame's total_weight: a test/je guard, one loop with a branch
    /// over its body.
    fn total_weight() -> Vec<Insn> {
        vec![
            insn(0x00, "test", None),
            insn(0x03, "je", Some(0x2a)),       // → .LBB0_1
            insn(0x05, "shl", None),
            insn(0x09, "vxorps", None),
            insn(0x0d, "xor", None),
            insn(0x0f, "cmp", None),            // .LBB0_4 (loop header)
            insn(0x14, "je", Some(0x1c)),       // → .LBB0_6
            insn(0x16, "vaddss", None),
            insn(0x1c, "add", None),            // .LBB0_6
            insn(0x20, "cmp", None),
            insn(0x23, "jne", Some(0x0f)),      // back-edge
            insn(0x25, "ret", None),
            insn(0x2a, "vxorps", None),         // .LBB0_1
            insn(0x2e, "ret", None),
        ]
    }

    #[test]
    fn finds_the_loop_and_its_blocks() {
        let insns = total_weight();
        let cfg = Cfg::build(Arch::X86_64, &insns);
        // test/je | shl..xor | cmp/je | vaddss | add/cmp/jne | ret | vxorps/ret
        assert_eq!(cfg.blocks.len(), 7);
        assert!(cfg.blocks[2].is_target && cfg.blocks[4].is_target && cfg.blocks[6].is_target);
        assert!(!cfg.blocks[1].is_target);
        assert_eq!(cfg.loops.len(), 1);
        let lp = &cfg.loops[0];
        assert_eq!(lp.header, 2);
        assert_eq!(lp.blocks, [2, 3, 4]);
        assert_eq!(lp.latches, [4]);
        assert_eq!(lp.depth, 1);
        assert!(!cfg.irreducible);
        assert_eq!(cfg.innermost_loop(7), Some(0));
        assert_eq!(cfg.innermost_loop(0), None);
        assert_eq!(cfg.loop_insns(lp), (5..=10).collect::<Vec<_>>());
    }

    #[test]
    fn nests_loops() {
        // for i { for j { body } }
        let insns = vec![
            insn(0x00, "xor", None),
            insn(0x02, "xor", None),            // outer header
            insn(0x04, "add", None),            // inner header
            insn(0x06, "cmp", None),
            insn(0x08, "jne", Some(0x04)),      // inner back-edge
            insn(0x0a, "inc", None),
            insn(0x0c, "cmp", None),
            insn(0x0e, "jne", Some(0x02)),      // outer back-edge
            insn(0x10, "ret", None),
        ];
        let cfg = Cfg::build(Arch::X86_64, &insns);
        assert_eq!(cfg.loops.len(), 2);
        let outer = cfg.loops.iter().position(|lp| lp.depth == 1).unwrap();
        let inner = cfg.loops.iter().position(|lp| lp.depth == 2).unwrap();
        assert_eq!(cfg.loops[inner].parent, Some(outer));
        assert!(cfg.loops[outer].blocks.len() > cfg.loops[inner].blocks.len());
        assert_eq!(cfg.innermost_loop(3), Some(inner));
        assert_eq!(cfg.innermost_loop(6), Some(outer));
        assert_eq!(cfg.innermost_loops(), [inner]);
    }

    #[test]
    fn a_jump_into_the_middle_of_a_cycle_is_irreducible() {
        // entry branches to either A or B; A ↔ B.
        let insns = vec![
            insn(0x00, "je", Some(0x08)),       // → B
            insn(0x02, "nop", None),            // A
            insn(0x04, "jmp", Some(0x08)),      // A → B
            insn(0x08, "nop", None),            // B
            insn(0x0a, "jne", Some(0x02)),      // B → A
            insn(0x0c, "ret", None),
        ];
        let cfg = Cfg::build(Arch::X86_64, &insns);
        assert!(cfg.irreducible);
    }
}
