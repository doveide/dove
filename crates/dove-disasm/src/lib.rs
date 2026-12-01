//! Disassembly for dove, for any native binary (PE, ELF, Mach-O; C, C++,
//! Rust, Go, Zig, Swift…):
//!
//! - [`binary`]: the binary's functions and source lines (DWARF, `.dSYM`, PDB);
//! - [`objdump`]: llvm-objdump's disassembly of a function, parsed;
//! - [`cfg`]: basic blocks, dominators, loops and their nesting;
//! - [`lanes`]: the jump arrows' lanes;
//! - [`isa`]: what an instruction does, for loops, the analysis and tooltips;
//! - [`analysis`] and [`mca`]: a loop's facts and its llvm-mca simulation;
//! - [`compile`]: LLVM IR, optimisation remarks and comparison builds;
//! - [`hot`]: the profiler's per-instruction samples;
//! - [`tools`]: finding (and installing) the LLVM tools.
//!
//! [`Listing::load`] puts the pieces of one function together.

pub mod analysis;
pub mod binary;
pub mod cfg;
pub mod compile;
pub mod hot;
pub mod isa;
pub mod lanes;
pub mod mca;
pub mod objdump;
pub mod process;
pub mod tools;

use std::path::{Path, PathBuf};

pub use binary::{Binary, Function, LineMap};
pub use hot::{HotSamples, ModuleHits};
pub use objdump::Insn;

/// An instruction set.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Arch {
    X86_64,
    X86,
    Aarch64,
    Arm,
    RiscV,
    Other,
}

impl Arch {
    /// "x86-64", for the pane's labels.
    pub fn label(self) -> &'static str {
        match self {
            Arch::X86_64 => "x86-64",
            Arch::X86 => "x86",
            Arch::Aarch64 => "arm64",
            Arch::Arm => "arm",
            Arch::RiscV => "risc-v",
            Arch::Other => "unknown",
        }
    }
}

/// One function, disassembled, with its control flow and source lines.
#[derive(Clone, Debug)]
pub struct Listing {
    pub function: Function,
    pub arch: Arch,
    pub insns: Vec<Insn>,
    pub cfg: cfg::Cfg,
    /// Each instruction's (file index, line).
    pub lines: Vec<Option<(u32, u32)>>,
    pub files: Vec<PathBuf>,
    /// The label of each block a jump lands on (".LBB0_4"), by block.
    pub labels: Vec<Option<String>>,
    /// Where the code shown ends (before trailing padding).
    pub end: u64,
}

impl Listing {
    /// Disassemble `binary`'s function `index` with llvm-objdump.
    pub fn load(binary: &Binary, index: usize, objdump: &Path, cancel: &process::Cancel) -> Result<Listing, String> {
        let function = binary
            .functions
            .get(index)
            .cloned()
            .ok_or("No such function")?;
        let insns = objdump::disassemble(objdump, &binary.path, binary.arch, function.range(), cancel)?;
        let line_map = binary.lines(function.range());
        Ok(Self::assemble(function, binary.arch, insns, |addr| line_map.at(addr), line_map.files.clone()))
    }

    /// A listing of instructions disassembled elsewhere (with `-l` lines).
    pub fn from_objdump(function: Function, arch: Arch, insns: Vec<Insn>) -> Listing {
        let mut files: Vec<PathBuf> = Vec::new();
        let lines: Vec<Option<(u32, u32)>> = insns
            .iter()
            .map(|insn| {
                let (path, line) = insn.source.as_ref()?;
                let path = PathBuf::from(path);
                let ix = match files.iter().position(|file| *file == path) {
                    Some(ix) => ix,
                    None => {
                        files.push(path);
                        files.len() - 1
                    }
                };
                Some((ix as u32, *line))
            })
            .collect();
        let mut listing = Self::assemble(function, arch, insns, |_| None, files);
        listing.lines = lines;
        listing
    }

    fn assemble(
        function: Function,
        arch: Arch,
        mut insns: Vec<Insn>,
        line_at: impl Fn(u64) -> Option<(u32, u32)>,
        files: Vec<PathBuf>,
    ) -> Listing {
        let end = trim_padding(arch, &mut insns).unwrap_or(function.range().end);
        let cfg = cfg::Cfg::build(arch, &insns);
        let labels = cfg
            .blocks
            .iter()
            .enumerate()
            .map(|(ix, block)| block.is_target.then(|| format!(".LBB0_{ix}")))
            .collect();
        let lines = insns.iter().map(|insn| line_at(insn.addr)).collect();
        Listing {
            function,
            arch,
            insns,
            cfg,
            lines,
            files,
            labels,
            end,
        }
    }

    /// Bytes of code shown.
    pub fn bytes(&self) -> u64 {
        self.insns.first().map_or(0, |first| self.end.saturating_sub(first.addr))
    }

    /// The source file most of the function's lines come from.
    pub fn main_file(&self) -> Option<(u32, &Path)> {
        let mut counts = vec![0usize; self.files.len()];
        for (file, _) in self.lines.iter().flatten() {
            counts[*file as usize] += 1;
        }
        let (ix, count) = counts.iter().enumerate().max_by_key(|(_, count)| **count)?;
        (*count > 0).then(|| (ix as u32, self.files[ix].as_path()))
    }

    /// Loop `lp`'s instructions (indices, by address) and, for each, whether
    /// the instruction after it in memory is in the loop too.
    pub fn loop_body(&self, lp: usize) -> (Vec<usize>, Vec<bool>) {
        let Some(lp) = self.cfg.loops.get(lp) else {
            return (Vec::new(), Vec::new());
        };
        let mut body = self.cfg.loop_insns(lp);
        body.sort_unstable();
        let falls = body
            .iter()
            .map(|&ix| self.cfg.block_of.get(ix + 1).is_some_and(|block| lp.contains(*block)))
            .collect();
        (body, falls)
    }

    /// The innermost loop around instruction `insn`, else the first
    /// innermost loop of the function.
    pub fn loop_for(&self, insn: Option<usize>) -> Option<usize> {
        insn.and_then(|insn| self.cfg.innermost_loop(insn))
            .or_else(|| self.cfg.innermost_loops().into_iter().next())
    }
}

/// Drop the int3/nop padding after the function's last jump or return;
/// where the padding started, when there was some.
fn trim_padding(arch: Arch, insns: &mut Vec<Insn>) -> Option<u64> {
    let mut start = None;
    while let Some(last) = insns.last() {
        let padding = match arch {
            Arch::X86_64 | Arch::X86 => last.mnemonic == "int3" || last.mnemonic.starts_with("nop"),
            Arch::Aarch64 | Arch::Arm => last.mnemonic == "nop" || last.mnemonic == "udf",
            _ => last.mnemonic == "nop" || last.mnemonic == "unimp",
        };
        let before_ends = insns.len() >= 2 && {
            let previous = &insns[insns.len() - 2];
            let flow = isa::flow(arch, &previous.mnemonic, &previous.operands);
            !flow.falls_through() || previous.mnemonic == "int3" || previous.mnemonic.starts_with("nop")
        };
        if padding && before_ends {
            start = insns.pop().map(|insn| insn.addr);
        } else {
            break;
        }
    }
    start
}
