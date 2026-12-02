//! llvm-objdump's disassembly: running it over an address range (or one
//! symbol of an object file) and parsing what it prints.
//!
//! The output looks like this (Intel syntax on x86, `-l` adding the source
//! lines as `;` comments; a tab before the mnemonic and before its operands,
//! shown here as spaces):
//!
//! ```text
//! 0000000140001aa0 <render::Queue::submit(render::Cmd)>:
//! ; C:/src/render/queue.cpp:7
//! 140001aa0:      sub     rsp, 0x38
//! 140001ad0:      jb      0x140001add <render::Queue::submit(render::Cmd)+0x3d>
//! 140001ab8:      lea     rcx, [rip + 0x2b5c]     # 0x140004010 <.rdata+0x10>
//! ```

use std::{ops::Range, path::Path};

use crate::{
    Arch,
    isa::{self, Flow},
    process::{self, Cancel, RunError},
};

/// One decoded instruction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Insn {
    pub addr: u64,
    /// "vaddss", "b.ne", "rep stosb".
    pub mnemonic: String,
    /// The operands as printed, without the symbol and address comments.
    pub operands: String,
    /// The address a direct jump, branch or call goes to.
    pub target: Option<u64>,
    /// What objdump annotated it with (`<memcpy>`, `# 0x140004010 <…>`).
    pub comment: Option<String>,
    /// The source line `-l` printed before it, when it ran with `-l`.
    pub source: Option<(String, u32)>,
}

const PREFIXES: [&str; 9] = ["rep", "repe", "repz", "repne", "repnz", "lock", "notrack", "bnd", "data16"];

/// Parse llvm-objdump's `-d` output. Lines that are no instruction (symbol
/// headers, section titles, blank lines) are skipped; `-l`'s `; file:line`
/// comments attach to the instructions after them.
pub fn parse(text: &str, arch: Arch) -> Vec<Insn> {
    let mut insns = Vec::new();
    let mut source: Option<(String, u32)> = None;
    for raw in text.lines() {
        let line = raw.trim_end();
        let trimmed = line.trim_start();
        if let Some(comment) = trimmed.strip_prefix("; ") {
            if let Some((path, number)) = comment.rsplit_once(':')
                && let Ok(number) = number.trim().parse::<u32>()
                && !path.is_empty()
            {
                source = Some((path.to_owned(), number));
            }
            continue;
        }
        let digits = trimmed.bytes().take_while(u8::is_ascii_hexdigit).count();
        if digits == 0 || trimmed.as_bytes().get(digits) != Some(&b':') {
            continue;
        }
        let Ok(addr) = u64::from_str_radix(&trimmed[..digits], 16) else {
            continue;
        };
        let rest = trimmed[digits + 1..].trim();
        if rest.is_empty() || rest == "..." {
            continue;
        }
        let mut fields = rest.split('\t').map(str::trim).filter(|field| !field.is_empty());
        let Some(first) = fields.next() else {
            continue;
        };
        // "lock\tcmpxchg\t…" or "rep stosb\t…".
        let mut mnemonic = first.to_owned();
        let mut operands: String = fields.collect::<Vec<_>>().join(" ");
        if PREFIXES.contains(&first) && !operands.is_empty() {
            let (next, more) = operands.split_once(' ').unwrap_or((operands.as_str(), ""));
            mnemonic = format!("{first} {next}");
            operands = more.trim().to_owned();
        }
        let (operands, comment) = split_comment(&operands, arch);
        let target = match isa::flow(arch, &mnemonic, &operands) {
            Flow::Jump | Flow::Branch | Flow::Call => branch_target(&operands),
            _ => None,
        };
        let operands = match target {
            // The target's address is shown as a label or name instead.
            Some(_) => strip_target(&operands),
            None => operands,
        };
        insns.push(Insn {
            addr,
            mnemonic,
            operands,
            target,
            comment,
            source: source.clone(),
        });
    }
    insns
}

/// Split the trailing `# …` (x86) or `// …` (ARM) comment and a trailing
/// `<symbol+off>` off the operands.
fn split_comment(operands: &str, arch: Arch) -> (String, Option<String>) {
    let marker = match arch {
        Arch::X86_64 | Arch::X86 => " # ",
        _ => " // ",
    };
    let (body, mut comment) = match operands.find(marker) {
        Some(ix) => (operands[..ix].trim_end(), Some(operands[ix + marker.len()..].trim().to_owned())),
        None => (operands, None),
    };
    let body = body.trim_end();
    if body.ends_with('>')
        && let Some(open) = body.rfind(" <")
    {
        let symbol = body[open + 1..].to_owned();
        comment = Some(match comment {
            Some(comment) => format!("{symbol} {comment}"),
            None => symbol,
        });
        return (body[..open].trim_end().to_owned(), comment);
    }
    (body.to_owned(), comment)
}

/// The address a jump names: its last operand, in hex.
fn branch_target(operands: &str) -> Option<u64> {
    let last = isa::split_operands(operands).last().copied()?;
    let last = last.trim_start_matches('#');
    let hex = last.strip_prefix("0x").unwrap_or(last);
    if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u64::from_str_radix(hex, 16).ok()
}

/// The operands without their last (the target address).
fn strip_target(operands: &str) -> String {
    let parts = isa::split_operands(operands);
    parts[..parts.len().saturating_sub(1)].join(", ")
}

fn arch_args(arch: Arch) -> &'static [&'static str] {
    match arch {
        Arch::X86_64 | Arch::X86 => &["--x86-asm-syntax=intel"],
        _ => &[],
    }
}

/// Disassemble `range` of `binary`.
pub fn disassemble(
    objdump: &Path,
    binary: &Path,
    arch: Arch,
    range: Range<u64>,
    cancel: &Cancel,
) -> Result<Vec<Insn>, String> {
    let mut command = process::hidden(objdump);
    command
        .args(["-d", "--no-show-raw-insn", "--print-imm-hex"])
        .args(arch_args(arch))
        .arg(format!("--start-address=0x{:x}", range.start))
        .arg(format!("--stop-address=0x{:x}", range.end))
        .arg(binary);
    let output = process::run(&mut command, None, cancel).map_err(|err| match err {
        RunError::Cancelled => "Cancelled".to_owned(),
        RunError::Spawn(message) => message,
    })?;
    if !output.success && output.stdout.trim().is_empty() {
        return Err(first_line(&output.stderr, "llvm-objdump failed"));
    }
    Ok(parse(&output.stdout, arch)
        .into_iter()
        .filter(|insn| range.contains(&insn.addr))
        .collect())
}

/// Disassemble the symbol `symbol` (its mangled name) of an object file,
/// with its source lines (`-l`). Used for the code a comparison build
/// compiled, which is never linked.
pub fn disassemble_symbol(
    objdump: &Path,
    object: &Path,
    arch: Arch,
    symbol: &str,
    cancel: &Cancel,
) -> Result<Vec<Insn>, String> {
    let mut command = process::hidden(objdump);
    command
        .args(["-d", "-l", "--no-show-raw-insn", "--print-imm-hex"])
        .args(arch_args(arch))
        .arg(format!("--disassemble-symbols={symbol}"))
        .arg(object);
    let output = process::run(&mut command, None, cancel).map_err(|err| err.to_string())?;
    let insns = parse(&output.stdout, arch);
    if insns.is_empty() {
        return Err(first_line(&output.stderr, "The comparison build has no such function"));
    }
    Ok(insns)
}

pub(crate) fn first_line(text: &str, fallback: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| fallback.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINGW_X86: &str = "
kestrel.exe:\tfile format coff-x86-64

Disassembly of section .text:

0000000140001aa0 <render::Queue::submit(render::Cmd)>:
; render::Queue::submit(render::Cmd)():
; C:/Users/dev/code/kestrel-demo/src/render/queue.cpp:7
140001aa0:     \tsub\trsp, 0x38
140001aa4:     \tmov\tqword ptr [rsp + 0x30], rdx
; C:/Users/dev/code/kestrel-demo/src/render/queue.cpp:8
140001ab8:     \tlea\trdx, [rsp + 0x30]
140001abd:     \tcall\t0x140001b50 <std::vector<render::Cmd>::push_back(render::Cmd&&)>
140001acc:     \tcmp\trax, 0x40
140001ad0:     \tjb\t0x140001add <render::Queue::submit(render::Cmd)+0x3d>
140001ad7:     \tlea\trcx, [rip + 0x2b5c]     # 0x140004010 <.rdata+0x10>
140001ad9:     \tlock\t\tcmpxchg\tqword ptr [rcx], rdx
140001add:     \tret
140001ade:     \t...
";

    #[test]
    fn parses_x86_intel_with_lines() {
        let insns = parse(MINGW_X86, Arch::X86_64);
        assert_eq!(insns.len(), 9);
        assert_eq!(insns[0].addr, 0x140001aa0);
        assert_eq!(insns[0].mnemonic, "sub");
        assert_eq!(insns[0].operands, "rsp, 0x38");
        assert_eq!(
            insns[0].source,
            Some(("C:/Users/dev/code/kestrel-demo/src/render/queue.cpp".to_owned(), 7))
        );
        assert_eq!(insns[2].source.as_ref().map(|(_, line)| *line), Some(8));
        let call = &insns[3];
        assert_eq!(call.target, Some(0x140001b50));
        assert_eq!(call.operands, "");
        assert_eq!(call.comment.as_deref(), Some("<std::vector<render::Cmd>::push_back(render::Cmd&&)>"));
        let jb = &insns[5];
        assert_eq!((jb.mnemonic.as_str(), jb.target), ("jb", Some(0x140001add)));
        let lea = &insns[6];
        assert_eq!(lea.operands, "rcx, [rip + 0x2b5c]");
        assert_eq!(lea.comment.as_deref(), Some("0x140004010 <.rdata+0x10>"));
        assert_eq!(insns[7].mnemonic, "lock cmpxchg");
        assert_eq!(insns[7].operands, "qword ptr [rcx], rdx");
        assert_eq!(insns[8].mnemonic, "ret");
        assert_eq!(insns[8].operands, "");
    }

    const ELF_ARM64: &str = "
a.out:\tfile format elf64-littleaarch64

Disassembly of section .text:

0000000000000710 <total_weight>:
     710:      \tcbz\tx1, 0x744 <total_weight+0x34>
     714:      \tmovi\td0, #0000000000000000
     718:      \tadd\tx8, x0, #0x4
     71c:      \tldrb\tw9, [x8]
     720:      \tcbz\tw9, 0x72c <total_weight+0x1c>
     724:      \tldur\ts1, [x8, #-0x4]
     728:      \tfadd\ts0, s0, s1
     72c:      \tadd\tx8, x8, #0x8
     730:      \tsubs\tx1, x1, #0x1
     734:      \tb.ne\t0x71c <total_weight+0xc>
     738:      \tret
     73c:      \tmov\tw0, #0x2a                // =42
";

    #[test]
    fn parses_arm64() {
        let insns = parse(ELF_ARM64, Arch::Aarch64);
        assert_eq!(insns.len(), 12);
        assert_eq!(insns[0].target, Some(0x744));
        assert_eq!(insns[0].operands, "x1");
        assert_eq!(insns[9].mnemonic, "b.ne");
        assert_eq!(insns[9].target, Some(0x71c));
        assert_eq!(insns[11].operands, "w0, #0x2a");
        assert_eq!(insns[11].comment.as_deref(), Some("=42"));
        assert!(insns.iter().all(|insn| insn.source.is_none()));
    }
}
