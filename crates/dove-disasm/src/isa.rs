//! What an instruction does, from its mnemonic and operands as llvm-objdump
//! prints them (Intel syntax on x86): how it moves control ([`flow`]), which
//! registers it reads and writes and whether it touches memory
//! ([`access`]), its vector width ([`simd`]), and a one-line description
//! ([`describe`]) for the instruction tooltip.
//!
//! x86-64 and AArch64 are covered in depth; 32-bit x86 and ARM and RISC-V
//! get their control flow (which is what loops and jump arrows need).

use crate::Arch;

/// How an instruction moves control.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flow {
    /// Falls through to the next instruction.
    Next,
    /// Always jumps (to its target, when it names one).
    Jump,
    /// Jumps when a condition holds, else falls through.
    Branch,
    /// Calls and comes back.
    Call,
    /// Leaves the function.
    Return,
    /// Stops (ud2, brk): nothing follows at run time.
    Trap,
}

impl Flow {
    /// Whether the instruction ends a basic block.
    pub fn ends_block(self) -> bool {
        matches!(self, Flow::Jump | Flow::Branch | Flow::Return | Flow::Trap)
    }

    /// Whether control can reach the next instruction.
    pub fn falls_through(self) -> bool {
        matches!(self, Flow::Next | Flow::Branch | Flow::Call)
    }
}

/// x86 condition codes, with the words for "Jump if …".
const X86_CONDITIONS: [(&str, &str); 30] = [
    ("e", "equal"),
    ("z", "zero"),
    ("ne", "not equal"),
    ("nz", "not zero"),
    ("a", "above (unsigned >)"),
    ("nbe", "above (unsigned >)"),
    ("ae", "above or equal (unsigned >=)"),
    ("nb", "above or equal (unsigned >=)"),
    ("nc", "no carry"),
    ("b", "below (unsigned <)"),
    ("nae", "below (unsigned <)"),
    ("c", "carry"),
    ("be", "below or equal (unsigned <=)"),
    ("na", "below or equal (unsigned <=)"),
    ("g", "greater (signed >)"),
    ("nle", "greater (signed >)"),
    ("ge", "greater or equal (signed >=)"),
    ("nl", "greater or equal (signed >=)"),
    ("l", "less (signed <)"),
    ("nge", "less (signed <)"),
    ("le", "less or equal (signed <=)"),
    ("ng", "less or equal (signed <=)"),
    ("s", "negative"),
    ("ns", "not negative"),
    ("o", "overflow"),
    ("no", "no overflow"),
    ("p", "parity"),
    ("pe", "parity even"),
    ("np", "no parity"),
    ("po", "parity odd"),
];

fn x86_condition(code: &str) -> Option<&'static str> {
    X86_CONDITIONS
        .iter()
        .find(|(name, _)| *name == code)
        .map(|(_, words)| *words)
}

/// AArch64 condition codes (`b.ne`, `csel … ne`).
const ARM_CONDITIONS: [(&str, &str); 16] = [
    ("eq", "equal"),
    ("ne", "not equal"),
    ("cs", "carry set (unsigned >=)"),
    ("hs", "unsigned higher or same"),
    ("cc", "carry clear (unsigned <)"),
    ("lo", "unsigned lower"),
    ("mi", "negative"),
    ("pl", "positive or zero"),
    ("vs", "overflow"),
    ("vc", "no overflow"),
    ("hi", "unsigned higher"),
    ("ls", "unsigned lower or same"),
    ("ge", "signed greater or equal"),
    ("lt", "signed less than"),
    ("gt", "signed greater than"),
    ("le", "signed less or equal"),
];

fn arm_condition(code: &str) -> Option<&'static str> {
    ARM_CONDITIONS
        .iter()
        .find(|(name, _)| *name == code)
        .map(|(_, words)| *words)
}

/// How `mnemonic` moves control.
pub fn flow(arch: Arch, mnemonic: &str, operands: &str) -> Flow {
    let m = mnemonic.to_ascii_lowercase();
    // Prefixes (notrack jmp, bnd ret, rep ret) don't change the flow.
    let m = m.rsplit(' ').next().unwrap_or(&m);
    match arch {
        Arch::X86_64 | Arch::X86 => match m {
            "jmp" | "jmpq" | "ljmp" => Flow::Jump,
            "call" | "callq" | "lcall" => Flow::Call,
            "ret" | "retq" | "retf" | "iret" | "iretq" | "iretd" | "sysret" | "sysexit" => Flow::Return,
            "ud2" | "ud1" | "ud0" | "hlt" => Flow::Trap,
            "loop" | "loope" | "loopne" | "loopz" | "loopnz" | "jcxz" | "jecxz" | "jrcxz" => Flow::Branch,
            _ if m.starts_with('j') && x86_condition(&m[1..]).is_some() => Flow::Branch,
            _ => Flow::Next,
        },
        Arch::Aarch64 => match m {
            "b" => Flow::Jump,
            "br" | "braa" | "brab" | "braaz" | "brabz" => Flow::Jump,
            "bl" | "blr" | "blraa" | "blrab" | "blraaz" | "blrabz" => Flow::Call,
            "ret" | "retaa" | "retab" | "eret" => Flow::Return,
            "brk" | "udf" | "hlt" => Flow::Trap,
            "cbz" | "cbnz" | "tbz" | "tbnz" => Flow::Branch,
            _ if (m.starts_with("b.") || m.starts_with("bc.")) => Flow::Branch,
            _ => Flow::Next,
        },
        Arch::Arm => {
            let base = m.trim_end_matches(".w").trim_end_matches(".n");
            match base {
                "b" => Flow::Jump,
                "bl" | "blx" => Flow::Call,
                "bx" if operands.trim() == "lr" => Flow::Return,
                "bx" => Flow::Jump,
                "cbz" | "cbnz" => Flow::Branch,
                "pop" | "ldm" | "ldmia" if operands.contains("pc") => Flow::Return,
                "udf" | "bkpt" => Flow::Trap,
                _ if base.len() == 3 && base.starts_with('b') && arm_condition(&base[1..]).is_some() => Flow::Branch,
                _ => Flow::Next,
            }
        }
        Arch::RiscV => match m {
            "j" => Flow::Jump,
            "jr" if operands.trim() == "ra" => Flow::Return,
            "jr" => Flow::Jump,
            "ret" | "mret" | "sret" => Flow::Return,
            "jal" | "call" | "tail" => {
                // `jal zero, x` is a jump, `jal ra, x` (or just `jal x`) a call.
                if m == "tail" || operands.trim_start().starts_with("zero,") {
                    Flow::Jump
                } else {
                    Flow::Call
                }
            }
            "jalr" => {
                if operands.trim_start().starts_with("zero") {
                    Flow::Jump
                } else {
                    Flow::Call
                }
            }
            "ebreak" | "unimp" => Flow::Trap,
            _ if m.starts_with('b') && m.len() >= 3 => Flow::Branch,
            _ => Flow::Next,
        },
        Arch::Other => Flow::Next,
    }
}

/// The operands, split at the top-level commas (not those inside `[…]`,
/// `{…}` or `(…)`).
pub fn split_operands(operands: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut start = 0;
    for (ix, ch) in operands.char_indices() {
        match ch {
            '[' | '{' | '(' => depth += 1,
            ']' | '}' | ')' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(operands[start..ix].trim());
                start = ix + 1;
            }
            _ => {}
        }
    }
    let last = operands[start..].trim();
    if !last.is_empty() {
        parts.push(last);
    }
    parts
}

/// Registers an instruction reads and writes, by family (`eax` is `rax`,
/// `w3` is `x3`, `ymm2` is `xmm2`), and whether it loads or stores.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Access {
    pub reads: Vec<String>,
    pub writes: Vec<String>,
    pub load: bool,
    pub store: bool,
}

fn push_unique(list: &mut Vec<String>, reg: String) {
    if !list.contains(&reg) {
        list.push(reg);
    }
}

/// Registers named in `text`, by family, in order.
fn registers(arch: Arch, text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (range, family) in register_spans(arch, text) {
        let _ = range;
        push_unique(&mut out, family);
    }
    out
}

/// Each register in `operands`: its byte range and its family.
pub fn register_spans(arch: Arch, operands: &str) -> Vec<(std::ops::Range<usize>, String)> {
    let mut out = Vec::new();
    let bytes = operands.as_bytes();
    let mut ix = 0;
    while ix < bytes.len() {
        let ch = bytes[ix];
        if ch.is_ascii_alphabetic() || ch == b'_' {
            let start = ix;
            while ix < bytes.len() && (bytes[ix].is_ascii_alphanumeric() || bytes[ix] == b'_' || bytes[ix] == b'(') {
                // st(0): keep the parenthesised index.
                if bytes[ix] == b'(' {
                    match operands[ix..].find(')') {
                        Some(end) => ix += end,
                        None => break,
                    }
                }
                ix += 1;
            }
            // Arrangement suffixes (v0.4s, z1.d) belong to the register.
            let word = &operands[start..ix];
            if let Some(family) = register_family(arch, word) {
                let mut end = ix;
                if bytes.get(ix) == Some(&b'.')
                    && matches!(arch, Arch::Aarch64)
                    && let Some(len) = operands[ix + 1..]
                        .find(|c: char| !c.is_ascii_alphanumeric())
                        .or(Some(operands.len() - ix - 1))
                {
                    end = ix + 1 + len;
                }
                // `0x1f` is no register even though `x1f` would look like one.
                let after_digit = start > 0 && bytes[start - 1].is_ascii_digit();
                if !after_digit {
                    out.push((start..end, family));
                }
                ix = end;
            }
        } else {
            ix += 1;
        }
    }
    out
}

/// The family of register `name` (the widest name of what it aliases), or
/// `None` when `name` is no register.
pub fn register_family(arch: Arch, name: &str) -> Option<String> {
    let n = name.to_ascii_lowercase();
    match arch {
        Arch::X86_64 | Arch::X86 => x86_family(&n),
        Arch::Aarch64 => arm64_family(&n),
        Arch::Arm => {
            let ok = matches!(n.as_str(), "sp" | "lr" | "pc" | "fp" | "ip" | "sb" | "sl")
                || numbered(&n, "r", 15)
                || numbered(&n, "s", 31)
                || numbered(&n, "d", 31)
                || numbered(&n, "q", 15);
            ok.then_some(n)
        }
        Arch::RiscV => {
            let abi = [
                "zero", "ra", "sp", "gp", "tp", "fp", "t0", "t1", "t2", "t3", "t4", "t5", "t6", "s0", "s1", "s2", "s3",
                "s4", "s5", "s6", "s7", "s8", "s9", "s10", "s11", "a0", "a1", "a2", "a3", "a4", "a5", "a6", "a7",
            ];
            let ok = abi.contains(&n.as_str())
                || numbered(&n, "x", 31)
                || numbered(&n, "f", 31)
                || numbered(&n, "ft", 11)
                || numbered(&n, "fa", 7)
                || numbered(&n, "fs", 11)
                || numbered(&n, "v", 31);
            ok.then_some(n)
        }
        Arch::Other => None,
    }
}

/// `name` is `prefix` followed by a number up to `max`.
fn numbered(name: &str, prefix: &str, max: u32) -> bool {
    name.strip_prefix(prefix)
        .filter(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|rest| rest.parse::<u32>().ok())
        .is_some_and(|n| n <= max)
}

fn x86_family(n: &str) -> Option<String> {
    const LEGACY: [(&str, [&str; 4]); 8] = [
        ("rax", ["eax", "ax", "al", "ah"]),
        ("rbx", ["ebx", "bx", "bl", "bh"]),
        ("rcx", ["ecx", "cx", "cl", "ch"]),
        ("rdx", ["edx", "dx", "dl", "dh"]),
        ("rsi", ["esi", "si", "sil", "sil"]),
        ("rdi", ["edi", "di", "dil", "dil"]),
        ("rbp", ["ebp", "bp", "bpl", "bpl"]),
        ("rsp", ["esp", "sp", "spl", "spl"]),
    ];
    for (family, aliases) in LEGACY {
        if n == family || aliases.contains(&n) {
            return Some(family.to_owned());
        }
    }
    if let Some(rest) = n.strip_prefix('r') {
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        let suffix = &rest[digits.len()..];
        if let Ok(number) = digits.parse::<u32>()
            && (8..=31).contains(&number)
            && matches!(suffix, "" | "d" | "w" | "b")
        {
            return Some(format!("r{number}"));
        }
    }
    for prefix in ["xmm", "ymm", "zmm"] {
        if numbered(n, prefix, 31) {
            return Some(format!("xmm{}", &n[3..]));
        }
    }
    if numbered(n, "k", 7) || numbered(n, "mm", 7) {
        return Some(n.to_owned());
    }
    if matches!(n, "rip" | "eip") {
        return Some("rip".to_owned());
    }
    if n.starts_with("st(") || n == "st" {
        return Some(n.to_owned());
    }
    None
}

fn arm64_family(n: &str) -> Option<String> {
    match n {
        "sp" | "wsp" => return Some("sp".into()),
        "lr" => return Some("x30".into()),
        "fp" => return Some("x29".into()),
        // The zero registers are no dependency.
        "xzr" | "wzr" => return None,
        _ => {}
    }
    if numbered(n, "x", 30) || numbered(n, "w", 30) {
        return Some(format!("x{}", &n[1..]));
    }
    for prefix in ["v", "q", "d", "s", "h", "b"] {
        if numbered(n, prefix, 31) {
            return Some(format!("v{}", &n[1..]));
        }
    }
    if numbered(n, "z", 31) || numbered(n, "p", 15) {
        return Some(n.to_owned());
    }
    None
}

/// Whether `operand` addresses memory.
fn is_memory(arch: Arch, operand: &str) -> bool {
    match arch {
        Arch::X86_64 | Arch::X86 => operand.contains('['),
        Arch::Aarch64 | Arch::Arm => operand.starts_with('['),
        Arch::RiscV => operand.contains('('),
        Arch::Other => false,
    }
}

/// What `mnemonic` reads, writes, loads and stores.
pub fn access(arch: Arch, mnemonic: &str, operands: &str) -> Access {
    let m = mnemonic.to_ascii_lowercase();
    let m = m.rsplit(' ').next().unwrap_or(&m).to_owned();
    let ops = split_operands(operands);
    let mut access = Access::default();
    match arch {
        Arch::X86_64 | Arch::X86 => x86_access(&m, &ops, &mut access),
        Arch::Aarch64 => arm64_access(&m, &ops, &mut access),
        _ => {
            // First operand written, the rest read: right for most RISC code.
            for (ix, op) in ops.iter().enumerate() {
                let regs = registers(arch, op);
                if ix == 0 && !is_memory(arch, op) && flow(arch, &m, operands) == Flow::Next {
                    access.writes.extend(regs);
                } else {
                    access.reads.extend(regs);
                }
                if is_memory(arch, op) {
                    if m.starts_with('s') {
                        access.store = true;
                    } else {
                        access.load = true;
                    }
                }
            }
        }
    }
    access
}

/// x86 mnemonics that only compare or test (no register written).
fn x86_reads_only(m: &str) -> bool {
    let base = m.strip_prefix('v').unwrap_or(m);
    matches!(
        base,
        "cmp" | "test" | "bt" | "ucomiss" | "ucomisd" | "comiss" | "comisd" | "ptest" | "testps" | "testpd"
    ) || m.starts_with('j')
        || matches!(m, "call" | "push" | "jmp")
}

/// x86 mnemonics whose destination is written without being read first.
fn x86_writes_only(m: &str, operand_count: usize) -> bool {
    if m.starts_with("mov")
        || m.starts_with("cvt")
        || m.starts_with("vcvt")
        || m.starts_with("set")
        || m.starts_with("vbroadcast")
        || m.starts_with("vpbroadcast")
        || m.starts_with("pmovzx")
        || m.starts_with("pmovsx")
        || m.starts_with("vpmovzx")
        || m.starts_with("vpmovsx")
        || matches!(m, "lea" | "pop" | "lzcnt" | "tzcnt" | "popcnt" | "bsf" | "bsr" | "sqrtps" | "sqrtpd")
    {
        return true;
    }
    // Three-operand AVX forms write the destination from the sources (FMA
    // and the merging forms aside).
    if m.starts_with('v') && operand_count >= 3 {
        return !(m.starts_with("vfmadd")
            || m.starts_with("vfmsub")
            || m.starts_with("vfnmadd")
            || m.starts_with("vfnmsub")
            || m.starts_with("vpdpbusd")
            || m.starts_with("vpdpwssd")
            || m.starts_with("vpermi2")
            || m.starts_with("vpermt2"));
    }
    // imul r, r/m, imm.
    m == "imul" && operand_count == 3
}

/// `xor eax, eax` and friends: the result is zero whatever the register held.
fn x86_zero_idiom(m: &str, ops: &[&str]) -> bool {
    let base = m.strip_prefix('v').unwrap_or(m);
    let zeroing = matches!(
        base,
        "xor" | "sub" | "pxor" | "xorps" | "xorpd" | "psubb" | "psubw" | "psubd" | "psubq" | "pcmpgtb" | "pcmpgtd"
    );
    zeroing && ops.len() >= 2 && ops[1..].iter().all(|op| op.eq_ignore_ascii_case(ops[0]))
}

fn x86_access(m: &str, ops: &[&str], access: &mut Access) {
    let arch = Arch::X86_64;
    if m == "lea" {
        if let Some(dest) = ops.first() {
            access.writes.extend(registers(arch, dest));
        }
        for op in ops.iter().skip(1) {
            access.reads.extend(registers(arch, op));
        }
        return;
    }
    if m.starts_with("nop") || m == "int3" || m == "endbr64" {
        return;
    }
    if x86_zero_idiom(m, ops) {
        access.writes.extend(registers(arch, ops[0]));
        return;
    }
    let reads_only = x86_reads_only(m);
    let writes_only = x86_writes_only(m, ops.len());
    for (ix, op) in ops.iter().enumerate() {
        let memory = is_memory(arch, op);
        let regs = registers(arch, op);
        if memory {
            // Address registers are read whatever happens to the memory.
            access.reads.extend(regs);
            if ix == 0 && !reads_only {
                access.store = true;
                if !writes_only {
                    access.load = true;
                }
            } else {
                access.load = true;
            }
        } else if ix == 0 && !reads_only {
            if !writes_only {
                access.reads.extend(regs.iter().cloned());
            }
            access.writes.extend(regs);
        } else {
            access.reads.extend(regs);
        }
    }
    // Stack traffic.
    match m {
        "push" | "call" => {
            access.store = m == "push";
            push_unique(&mut access.reads, "rsp".into());
            push_unique(&mut access.writes, "rsp".into());
        }
        "pop" | "ret" => {
            access.load = true;
            push_unique(&mut access.reads, "rsp".into());
            push_unique(&mut access.writes, "rsp".into());
        }
        _ => {}
    }
    dedup(access);
}

fn dedup(access: &mut Access) {
    let mut reads = Vec::new();
    for reg in access.reads.drain(..) {
        push_unique(&mut reads, reg);
    }
    access.reads = reads;
    let mut writes = Vec::new();
    for reg in access.writes.drain(..) {
        push_unique(&mut writes, reg);
    }
    access.writes = writes;
}

fn arm64_access(m: &str, ops: &[&str], access: &mut Access) {
    let arch = Arch::Aarch64;
    let flow = flow(arch, m, "");
    let is_load = m.starts_with("ld") && !m.starts_with("ldaxr") || m.starts_with("ldaxr") || m.starts_with("ldar");
    let is_store = m.starts_with("st");
    // Accumulating forms read their destination.
    let accumulates = matches!(
        m,
        "fmla" | "fmls" | "mla" | "mls" | "sdot" | "udot" | "bfdot" | "movk" | "bfi" | "bfxil" | "ins" | "smlal" | "umlal"
    );
    let compares = matches!(m, "cmp" | "cmn" | "tst" | "fcmp" | "fcmpe" | "ccmp" | "ccmn" | "fccmp");
    if m.starts_with("nop") || m == "hint" {
        return;
    }
    // `eor v0.16b, v0.16b, v0.16b`, `sub x0, x0, x0`.
    if matches!(m, "eor" | "sub") && ops.len() == 3 && ops[1] == ops[0] && ops[2] == ops[0] {
        access.writes.extend(registers(arch, ops[0]));
        return;
    }
    let mut dests = 0;
    if !(is_store || compares || flow != Flow::Next) {
        // ldp/ldnp write two registers; everything else one.
        dests = if m.starts_with("ldp") || m.starts_with("ldnp") || m.starts_with("ld1") { 2 } else { 1 };
        if m.starts_with("ld1") || m.starts_with("ld2") || m.starts_with("ld3") || m.starts_with("ld4") {
            // ld1 {v0.4s, v1.4s}, [x0]: the register list is one operand.
            dests = 1;
        }
    }
    for (ix, op) in ops.iter().enumerate() {
        let regs = registers(arch, op);
        if op.starts_with('[') {
            access.reads.extend(regs.iter().cloned());
            if op.ends_with('!') {
                // Pre-index writeback.
                access.writes.extend(regs);
            }
            if is_load {
                access.load = true;
            }
            if is_store {
                access.store = true;
            }
        } else if ix < dests {
            if accumulates {
                access.reads.extend(regs.iter().cloned());
            }
            access.writes.extend(regs);
        } else {
            access.reads.extend(regs);
        }
    }
    // Post-index writeback: `ldr x0, [x1], #8`.
    if (is_load || is_store)
        && let Some(position) = ops.iter().position(|op| op.starts_with('['))
        && position + 1 < ops.len()
    {
        access.writes.extend(registers(arch, ops[position]));
    }
    dedup(access);
}

/// The SIMD shape of an instruction that computes on vectors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Simd {
    /// Register width in bits (scalar operations: the element's).
    pub bits: u32,
    /// Several elements at once.
    pub packed: bool,
    pub float: bool,
    /// The element's width in bits, when the mnemonic says.
    pub element: Option<u32>,
}

/// Whether the instruction only moves data around rather than computing.
fn is_move(m: &str) -> bool {
    let base = m.strip_prefix('v').unwrap_or(m);
    base.starts_with("mov")
        || base.starts_with("broadcast")
        || base.starts_with("pbroadcast")
        || base.starts_with("unpck")
        || base.starts_with("punpck")
        || base.starts_with("shuf")
        || base.starts_with("pshuf")
        || base.starts_with("perm")
        || base.starts_with("insert")
        || base.starts_with("extract")
        || base.starts_with("pextr")
        || base.starts_with("pinsr")
        || base.starts_with("blend")
        || base.starts_with("cvt")
        || matches!(base, "ldr" | "str" | "ldp" | "stp" | "ld1" | "st1" | "dup" | "ins" | "umov" | "fmov" | "zip1" | "zip2")
}

/// The SIMD shape of a computing instruction (`None` for scalar integer
/// code, moves and zero idioms).
pub fn simd(arch: Arch, mnemonic: &str, operands: &str) -> Option<Simd> {
    let m = mnemonic.to_ascii_lowercase();
    if is_move(&m) {
        return None;
    }
    match arch {
        Arch::X86_64 | Arch::X86 => {
            let ops = split_operands(operands);
            if x86_zero_idiom(&m, &ops) {
                return None;
            }
            let base = m.strip_prefix('v').unwrap_or(&m);
            let width = if operands.contains("zmm") {
                512
            } else if operands.contains("ymm") {
                256
            } else if operands.contains("xmm") {
                128
            } else {
                return None;
            };
            if base.ends_with("ss") && !base.ends_with("pss") {
                return Some(Simd {
                    bits: 32,
                    packed: false,
                    float: true,
                    element: Some(32),
                });
            }
            if base.ends_with("sd") && !base.starts_with("pmaddw") {
                return Some(Simd {
                    bits: 64,
                    packed: false,
                    float: true,
                    element: Some(64),
                });
            }
            if base.ends_with("ps") {
                return Some(Simd {
                    bits: width,
                    packed: true,
                    float: true,
                    element: Some(32),
                });
            }
            if base.ends_with("pd") {
                return Some(Simd {
                    bits: width,
                    packed: true,
                    float: true,
                    element: Some(64),
                });
            }
            if base.starts_with('p') {
                let element = match base.chars().last() {
                    Some('b') => Some(8),
                    Some('w') => Some(16),
                    Some('d') => Some(32),
                    Some('q') => Some(64),
                    _ => None,
                };
                return Some(Simd {
                    bits: width,
                    packed: true,
                    float: false,
                    element,
                });
            }
            None
        }
        Arch::Aarch64 => {
            // v0.4s: 128-bit; v0.2s: 64-bit; z0.s: scalable (shown as 128).
            if let Some(arrangement) = operands
                .split(|c: char| c == ',' || c.is_whitespace() || c == '{' || c == '}')
                .find_map(|op| op.strip_prefix('v').and_then(|rest| rest.split_once('.')).map(|(_, a)| a))
            {
                let (count, kind) = arrangement.split_at(arrangement.len().saturating_sub(1));
                let count: u32 = count.parse().unwrap_or(1);
                let element = match kind {
                    "b" => 8,
                    "h" => 16,
                    "s" => 32,
                    "d" => 64,
                    _ => return None,
                };
                if matches!(m.as_str(), "eor" | "movi") && operands.contains("#0") {
                    return None;
                }
                return Some(Simd {
                    bits: count * element,
                    packed: count > 1,
                    float: m.starts_with('f'),
                    element: Some(element),
                });
            }
            if operands.split(',').any(|op| {
                let op = op.trim();
                op.starts_with('z') && op.contains('.')
            }) {
                return Some(Simd {
                    bits: 128,
                    packed: true,
                    float: m.starts_with('f'),
                    element: None,
                });
            }
            if m.starts_with('f') && !m.starts_with("fmov") && !m.starts_with("fcvt") {
                let first = operands.split(',').next().unwrap_or("").trim();
                let element = match first.chars().next() {
                    Some('s') => 32,
                    Some('d') => 64,
                    Some('h') => 16,
                    _ => return None,
                };
                return Some(Simd {
                    bits: element,
                    packed: false,
                    float: true,
                    element: Some(element),
                });
            }
            None
        }
        _ => None,
    }
}

/// A one-line description of `mnemonic` ("Add scalar single-precision
/// float"), or `None` for instructions this table doesn't know.
pub fn describe(arch: Arch, mnemonic: &str) -> Option<String> {
    let m = mnemonic.to_ascii_lowercase();
    match arch {
        Arch::X86_64 | Arch::X86 => describe_x86(&m),
        Arch::Aarch64 => describe_arm64(&m),
        _ => None,
    }
}

fn describe_x86(m: &str) -> Option<String> {
    if let Some(prefix) = ["lock ", "rep ", "repe ", "repne ", "notrack ", "bnd "]
        .iter()
        .find(|prefix| m.starts_with(**prefix))
    {
        let inner = describe_x86(&m[prefix.len()..])?;
        return Some(format!("{inner} ({})", prefix.trim()));
    }
    let plain = [
        ("mov", "Move"),
        ("movabs", "Move a 64-bit immediate"),
        ("movzx", "Move with zero extension"),
        ("movsx", "Move with sign extension"),
        ("movsxd", "Move doubleword with sign extension"),
        ("lea", "Load effective address"),
        ("add", "Add"),
        ("adc", "Add with carry"),
        ("sub", "Subtract"),
        ("sbb", "Subtract with borrow"),
        ("imul", "Signed multiply"),
        ("mul", "Unsigned multiply"),
        ("idiv", "Signed divide"),
        ("div", "Unsigned divide"),
        ("inc", "Increment by 1"),
        ("dec", "Decrement by 1"),
        ("neg", "Two's complement negate"),
        ("not", "Bitwise NOT"),
        ("and", "Bitwise AND"),
        ("or", "Bitwise OR"),
        ("xor", "Bitwise XOR"),
        ("andn", "Bitwise AND NOT"),
        ("shl", "Shift left"),
        ("sal", "Shift arithmetic left"),
        ("shr", "Shift logical right"),
        ("sar", "Shift arithmetic right"),
        ("rol", "Rotate left"),
        ("ror", "Rotate right"),
        ("shld", "Double-precision shift left"),
        ("shrd", "Double-precision shift right"),
        ("shlx", "Shift left without affecting flags"),
        ("shrx", "Shift logical right without affecting flags"),
        ("sarx", "Shift arithmetic right without affecting flags"),
        ("rorx", "Rotate right without affecting flags"),
        ("bt", "Bit test"),
        ("bts", "Bit test and set"),
        ("btr", "Bit test and reset"),
        ("btc", "Bit test and complement"),
        ("bsf", "Bit scan forward"),
        ("bsr", "Bit scan reverse"),
        ("tzcnt", "Count trailing zero bits"),
        ("lzcnt", "Count leading zero bits"),
        ("popcnt", "Count set bits"),
        ("bswap", "Byte swap"),
        ("cmp", "Compare (subtract, set flags)"),
        ("test", "Logical compare (AND, set flags)"),
        ("xchg", "Exchange"),
        ("cmpxchg", "Compare and exchange"),
        ("xadd", "Exchange and add"),
        ("cdq", "Sign-extend eax into edx:eax"),
        ("cqo", "Sign-extend rax into rdx:rax"),
        ("cdqe", "Sign-extend eax into rax"),
        ("cwde", "Sign-extend ax into eax"),
        ("push", "Push onto the stack"),
        ("pop", "Pop from the stack"),
        ("call", "Call a function"),
        ("ret", "Return from the function"),
        ("jmp", "Jump"),
        ("nop", "No operation (alignment padding)"),
        ("int3", "Breakpoint trap (padding between functions)"),
        ("ud2", "Undefined instruction: traps on purpose"),
        ("hlt", "Halt"),
        ("pause", "Spin-loop hint"),
        ("endbr64", "Indirect-branch target marker (CET)"),
        ("leave", "Tear down the stack frame"),
        ("syscall", "System call"),
        ("cpuid", "CPU identification"),
        ("rdtsc", "Read the time-stamp counter"),
        ("prefetcht0", "Prefetch into all cache levels"),
        ("prefetcht1", "Prefetch into L2 and up"),
        ("prefetcht2", "Prefetch into L3 and up"),
        ("prefetchnta", "Prefetch, non-temporal"),
        ("pdep", "Parallel bit deposit"),
        ("pext", "Parallel bit extract"),
        ("bzhi", "Zero high bits from an index"),
        ("blsr", "Reset the lowest set bit"),
        ("blsi", "Isolate the lowest set bit"),
        ("stosb", "Store string bytes"),
        ("stosq", "Store string quadwords"),
        ("movsb", "Move string bytes"),
        ("movsq", "Move string quadwords"),
        ("vzeroupper", "Zero the upper halves of the ymm registers"),
        ("ptest", "Packed bit test, set flags"),
        ("vptest", "Packed bit test, set flags"),
        ("movd", "Move a doubleword between general and vector registers"),
        ("movq", "Move a quadword between general and vector registers"),
        ("pmovmskb", "Gather the sign bits of packed bytes"),
        ("movmskps", "Gather the sign bits of packed singles"),
        ("movmskpd", "Gather the sign bits of packed doubles"),
        ("psadbw", "Sum of absolute differences of bytes"),
        ("pmaddwd", "Multiply and add packed 16-bit integers"),
        ("pmaddubsw", "Multiply and add packed bytes"),
        ("pshufb", "Shuffle bytes"),
        ("pshufd", "Shuffle doublewords"),
        ("palignr", "Align and concatenate bytes"),
    ];
    if let Some((_, words)) = plain.iter().find(|(name, _)| *name == m) {
        return Some((*words).to_owned());
    }
    if let Some(stripped) = m.strip_prefix('v')
        && let Some((_, words)) = plain.iter().find(|(name, _)| *name == stripped)
    {
        return Some((*words).to_owned());
    }
    if let Some(code) = m.strip_prefix("cmov")
        && let Some(words) = x86_condition(code)
    {
        return Some(format!("Move if {words}"));
    }
    if let Some(code) = m.strip_prefix("set")
        && let Some(words) = x86_condition(code)
    {
        return Some(format!("Set byte if {words}"));
    }
    if let Some(code) = m.strip_prefix('j')
        && let Some(words) = x86_condition(code)
    {
        return Some(format!("Jump if {words}"));
    }
    describe_x86_vector(m.strip_prefix('v').unwrap_or(m))
}

/// SSE/AVX arithmetic: a stem ("add", "fmadd231") and a type suffix.
fn describe_x86_vector(m: &str) -> Option<String> {
    let types = [
        ("ss", "scalar single-precision float"),
        ("sd", "scalar double-precision float"),
        ("ps", "packed single-precision floats"),
        ("pd", "packed double-precision floats"),
    ];
    let stems = [
        ("add", "Add"),
        ("sub", "Subtract"),
        ("mul", "Multiply"),
        ("div", "Divide"),
        ("min", "Minimum of"),
        ("max", "Maximum of"),
        ("sqrt", "Square root of"),
        ("rcp", "Approximate reciprocal of"),
        ("rsqrt", "Approximate reciprocal square root of"),
        ("and", "Bitwise AND of"),
        ("andn", "Bitwise AND NOT of"),
        ("or", "Bitwise OR of"),
        ("xor", "Bitwise XOR of"),
        ("mov", "Move"),
        ("movu", "Move unaligned"),
        ("mova", "Move aligned"),
        ("movnt", "Non-temporal store of"),
        ("cmp", "Compare"),
        ("ucomi", "Unordered compare, setting flags,"),
        ("comi", "Compare, setting flags,"),
        ("hadd", "Horizontal add of"),
        ("hsub", "Horizontal subtract of"),
        ("addsub", "Alternately add and subtract"),
        ("shuf", "Shuffle"),
        ("unpckl", "Interleave the low halves of"),
        ("unpckh", "Interleave the high halves of"),
        ("blend", "Blend"),
        ("blendv", "Variable blend of"),
        ("round", "Round"),
        ("dp", "Dot product of"),
        ("broadcast", "Broadcast"),
        ("perm", "Permute"),
        ("permil", "Permute in lanes"),
        ("gather", "Gather"),
        ("scatter", "Scatter"),
        ("compress", "Compress"),
        ("expand", "Expand"),
    ];
    for (suffix, kind) in types {
        let Some(stem) = m.strip_suffix(suffix) else {
            continue;
        };
        // vfmadd231ps: fused multiply-add, the digits say the operand order.
        let fma = [
            ("fmadd", "Fused multiply-add"),
            ("fmsub", "Fused multiply-subtract"),
            ("fnmadd", "Fused negated multiply-add"),
            ("fnmsub", "Fused negated multiply-subtract"),
            ("fmaddsub", "Fused multiply, alternately add and subtract,"),
        ];
        let digits = stem.trim_end_matches(|c: char| c.is_ascii_digit());
        if let Some((_, words)) = fma.iter().find(|(name, _)| *name == digits) {
            return Some(format!("{words} of {kind}"));
        }
        if let Some((_, words)) = stems.iter().find(|(name, _)| *name == stem) {
            return Some(format!("{words} {kind}"));
        }
    }
    // Packed integers: padd, psub, pmull, pcmpeq… with b/w/d/q.
    let int_stems = [
        ("padd", "Add packed"),
        ("padds", "Add with signed saturation packed"),
        ("paddus", "Add with unsigned saturation packed"),
        ("psub", "Subtract packed"),
        ("pmull", "Multiply (low half) packed"),
        ("pmulh", "Multiply (high half) packed"),
        ("pmuludq", "Multiply unsigned packed"),
        ("pcmpeq", "Compare for equality packed"),
        ("pcmpgt", "Compare signed greater-than packed"),
        ("pmaxs", "Maximum of signed packed"),
        ("pmaxu", "Maximum of unsigned packed"),
        ("pmins", "Minimum of signed packed"),
        ("pminu", "Minimum of unsigned packed"),
        ("psll", "Shift left packed"),
        ("psrl", "Shift logical right packed"),
        ("psra", "Shift arithmetic right packed"),
        ("pabs", "Absolute value of packed"),
        ("pavg", "Average of packed"),
        ("punpckl", "Interleave the low halves of packed"),
        ("punpckh", "Interleave the high halves of packed"),
        ("pbroadcast", "Broadcast a"),
        ("pmovzx", "Zero-extend packed"),
        ("pmovsx", "Sign-extend packed"),
    ];
    let elements = [("b", "8-bit"), ("w", "16-bit"), ("d", "32-bit"), ("q", "64-bit")];
    for (suffix, size) in elements {
        if let Some(stem) = m.strip_suffix(suffix)
            && let Some((_, words)) = int_stems.iter().find(|(name, _)| *name == stem)
        {
            return Some(format!("{words} {size} integers"));
        }
    }
    let bitwise = [
        ("pand", "Bitwise AND of packed integers"),
        ("pandn", "Bitwise AND NOT of packed integers"),
        ("por", "Bitwise OR of packed integers"),
        ("pxor", "Bitwise XOR of packed integers"),
        ("movdqa", "Move aligned packed integers"),
        ("movdqu", "Move unaligned packed integers"),
        ("movdqu8", "Move unaligned packed bytes"),
        ("movdqu32", "Move unaligned packed doublewords"),
        ("movdqa64", "Move aligned packed quadwords"),
    ];
    bitwise
        .iter()
        .find(|(name, _)| *name == m)
        .map(|(_, words)| (*words).to_owned())
        .or_else(|| {
            let cvt = m.strip_prefix("cvt")?;
            let unit = |code: &str| match code {
                "si" => Some("integer"),
                "ss" => Some("single float"),
                "sd" => Some("double float"),
                "ps" => Some("packed singles"),
                "pd" => Some("packed doubles"),
                "dq" => Some("packed integers"),
                _ => None,
            };
            let truncate = cvt.starts_with('t');
            let cvt = cvt.trim_start_matches('t');
            let (from, to) = cvt.split_once('2')?;
            Some(format!(
                "Convert {} to {}{}",
                unit(from)?,
                unit(to.trim_end_matches('q'))?,
                if truncate { ", truncating" } else { "" }
            ))
        })
}

fn describe_arm64(m: &str) -> Option<String> {
    let table = [
        ("add", "Add"),
        ("adds", "Add, setting flags"),
        ("sub", "Subtract"),
        ("subs", "Subtract, setting flags"),
        ("mul", "Multiply"),
        ("madd", "Multiply-add"),
        ("msub", "Multiply-subtract"),
        ("smull", "Signed multiply long"),
        ("umull", "Unsigned multiply long"),
        ("smulh", "Signed multiply high"),
        ("umulh", "Unsigned multiply high"),
        ("sdiv", "Signed divide"),
        ("udiv", "Unsigned divide"),
        ("and", "Bitwise AND"),
        ("ands", "Bitwise AND, setting flags"),
        ("orr", "Bitwise OR"),
        ("orn", "Bitwise OR NOT"),
        ("eor", "Bitwise exclusive OR"),
        ("eon", "Bitwise exclusive OR NOT"),
        ("bic", "Bit clear (AND NOT)"),
        ("lsl", "Logical shift left"),
        ("lsr", "Logical shift right"),
        ("asr", "Arithmetic shift right"),
        ("ror", "Rotate right"),
        ("mov", "Move"),
        ("movz", "Move wide with zero"),
        ("movk", "Move wide with keep"),
        ("movn", "Move wide with NOT"),
        ("mvn", "Bitwise NOT"),
        ("neg", "Negate"),
        ("cmp", "Compare (subtract, set flags)"),
        ("cmn", "Compare negative (add, set flags)"),
        ("tst", "Test bits (AND, set flags)"),
        ("ccmp", "Conditional compare"),
        ("csel", "Conditional select"),
        ("csinc", "Conditional select increment"),
        ("csinv", "Conditional select invert"),
        ("csneg", "Conditional select negate"),
        ("cset", "Conditional set"),
        ("cinc", "Conditional increment"),
        ("ldr", "Load register"),
        ("ldrb", "Load byte"),
        ("ldrh", "Load halfword"),
        ("ldrsb", "Load signed byte"),
        ("ldrsh", "Load signed halfword"),
        ("ldrsw", "Load signed word"),
        ("ldur", "Load register (unscaled offset)"),
        ("ldp", "Load pair of registers"),
        ("ldnp", "Load pair, non-temporal"),
        ("ldar", "Load-acquire register"),
        ("ldaxr", "Load-acquire exclusive register"),
        ("str", "Store register"),
        ("strb", "Store byte"),
        ("strh", "Store halfword"),
        ("stur", "Store register (unscaled offset)"),
        ("stp", "Store pair of registers"),
        ("stlr", "Store-release register"),
        ("stlxr", "Store-release exclusive register"),
        ("adrp", "Address of a 4 KB page"),
        ("adr", "Address relative to the PC"),
        ("b", "Branch"),
        ("bl", "Branch with link (call)"),
        ("br", "Branch to register"),
        ("blr", "Branch with link to register (indirect call)"),
        ("ret", "Return from the function"),
        ("cbz", "Compare and branch if zero"),
        ("cbnz", "Compare and branch if not zero"),
        ("tbz", "Test bit and branch if zero"),
        ("tbnz", "Test bit and branch if not zero"),
        ("nop", "No operation (alignment padding)"),
        ("brk", "Breakpoint trap"),
        ("fadd", "Floating-point add"),
        ("fsub", "Floating-point subtract"),
        ("fmul", "Floating-point multiply"),
        ("fdiv", "Floating-point divide"),
        ("fmadd", "Fused floating-point multiply-add"),
        ("fmsub", "Fused floating-point multiply-subtract"),
        ("fmla", "Fused floating-point multiply-accumulate (vector)"),
        ("fmls", "Fused floating-point multiply-subtract (vector)"),
        ("fneg", "Floating-point negate"),
        ("fabs", "Floating-point absolute value"),
        ("fsqrt", "Floating-point square root"),
        ("fmin", "Floating-point minimum"),
        ("fmax", "Floating-point maximum"),
        ("fminnm", "Floating-point minimum number"),
        ("fmaxnm", "Floating-point maximum number"),
        ("fcmp", "Floating-point compare"),
        ("fcsel", "Floating-point conditional select"),
        ("fmov", "Floating-point move"),
        ("fcvt", "Floating-point convert precision"),
        ("fcvtzs", "Convert float to signed integer, rounding toward zero"),
        ("fcvtzu", "Convert float to unsigned integer, rounding toward zero"),
        ("scvtf", "Convert signed integer to float"),
        ("ucvtf", "Convert unsigned integer to float"),
        ("faddp", "Floating-point add pairwise"),
        ("addp", "Add pairwise"),
        ("addv", "Add across vector"),
        ("uaddlv", "Unsigned add long across vector"),
        ("ld1", "Load vector elements"),
        ("st1", "Store vector elements"),
        ("dup", "Duplicate to all lanes"),
        ("ins", "Insert a vector element"),
        ("umov", "Move a vector element to a general register"),
        ("movi", "Move an immediate to vector lanes"),
        ("mla", "Multiply-accumulate (vector)"),
        ("sdot", "Signed dot product"),
        ("udot", "Unsigned dot product"),
        ("ext", "Extract from a pair of vectors"),
        ("tbl", "Table vector lookup"),
        ("zip1", "Interleave the low halves"),
        ("zip2", "Interleave the high halves"),
        ("uzp1", "Unzip the even elements"),
        ("uzp2", "Unzip the odd elements"),
        ("sxtw", "Sign-extend word"),
        ("uxtw", "Zero-extend word"),
        ("sxtb", "Sign-extend byte"),
        ("uxtb", "Zero-extend byte"),
        ("ubfx", "Unsigned bitfield extract"),
        ("sbfx", "Signed bitfield extract"),
        ("bfi", "Bitfield insert"),
        ("clz", "Count leading zeros"),
        ("cnt", "Count set bits per byte"),
        ("rbit", "Reverse bits"),
        ("rev", "Reverse bytes"),
    ];
    if let Some((_, words)) = table.iter().find(|(name, _)| *name == m) {
        return Some((*words).to_owned());
    }
    let condition = m.strip_prefix("b.").or_else(|| m.strip_prefix("bc."))?;
    arm_condition(condition).map(|words| format!("Branch if {words}"))
}

/// What register `name` is ("xmm0 · 128-bit SSE register"), with its role
/// in the calling convention of the binary's platform when it has one.
pub fn describe_register(arch: Arch, name: &str, windows: bool) -> Option<String> {
    let n = name.to_ascii_lowercase();
    let n = n.split('.').next().unwrap_or(&n).to_owned();
    match arch {
        Arch::X86_64 | Arch::X86 => {
            let family = x86_family(&n)?;
            let width = if n.starts_with('r') && !n.ends_with('d') && !n.ends_with('w') && !n.ends_with('b') {
                "64-bit"
            } else if n.starts_with('e') || n.ends_with('d') {
                "32-bit"
            } else if n.starts_with("xmm") {
                "128-bit"
            } else if n.starts_with("ymm") {
                "256-bit"
            } else if n.starts_with("zmm") {
                "512-bit"
            } else if n.ends_with('l') || n.ends_with('h') || n.ends_with('b') {
                "8-bit"
            } else {
                "16-bit"
            };
            let kind = if n.starts_with("xmm") {
                "SSE register".to_owned()
            } else if n.starts_with("ymm") {
                "AVX register".to_owned()
            } else if n.starts_with("zmm") {
                "AVX-512 register".to_owned()
            } else if n.starts_with('k') {
                return Some("AVX-512 mask register".into());
            } else if family == "rip" {
                return Some("Instruction pointer".into());
            } else if family == n {
                "general register".to_owned()
            } else {
                format!("part of {family}")
            };
            let args: &[&str] = if windows {
                &["rcx", "rdx", "r8", "r9"]
            } else {
                &["rdi", "rsi", "rdx", "rcx", "r8", "r9"]
            };
            let role = match family.as_str() {
                "rsp" => Some("stack pointer".to_owned()),
                "rbp" => Some("frame pointer".to_owned()),
                "rax" => Some("return value".to_owned()),
                _ => args
                    .iter()
                    .position(|reg| *reg == family)
                    .map(|ix| format!("{} integer argument", ordinal(ix + 1))),
            }
            .or_else(|| {
                let vector: u32 = family.strip_prefix("xmm")?.parse().ok()?;
                let float_args = if windows { 4 } else { 8 };
                (vector < float_args).then(|| {
                    if vector == 0 {
                        "1st float argument and float return value".to_owned()
                    } else {
                        format!("{} float argument", ordinal(vector as usize + 1))
                    }
                })
            });
            Some(match role {
                Some(role) => format!("{width} {kind} · {role}"),
                None => format!("{width} {kind}"),
            })
        }
        Arch::Aarch64 => {
            let family = arm64_family(&n)?;
            let kind = match n.chars().next()? {
                'x' => "64-bit general register",
                'w' => "32-bit view of a general register",
                'v' | 'q' => "128-bit vector register",
                'd' => "64-bit view of a vector register",
                's' if n != "sp" => "32-bit view of a vector register",
                'h' => "16-bit view of a vector register",
                'b' => "8-bit view of a vector register",
                'z' => "SVE vector register",
                'p' => "SVE predicate register",
                _ => "stack pointer",
            };
            let number: Option<u32> = family[1..].parse().ok();
            let role = match (family.chars().next(), number) {
                (Some('x'), Some(0)) => Some("1st argument and return value".to_owned()),
                (Some('x'), Some(n @ 1..=7)) => Some(format!("{} argument", ordinal(n as usize + 1))),
                (Some('x'), Some(29)) => Some("frame pointer".to_owned()),
                (Some('x'), Some(30)) => Some("link register (return address)".to_owned()),
                (Some('v'), Some(n @ 0..=7)) => Some(format!("{} float/vector argument", ordinal(n as usize + 1))),
                _ => None,
            };
            Some(match role {
                Some(role) => format!("{kind} · {role}"),
                None => kind.to_owned(),
            })
        }
        _ => register_family(arch, &n).map(|_| "register".to_owned()),
    }
}

fn ordinal(n: usize) -> String {
    let suffix = match (n % 10, n % 100) {
        (1, 11) | (2, 12) | (3, 13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    };
    format!("{n}{suffix}")
}

/// The widest SIMD the machine dove runs on supports ("AVX2"), when it
/// runs the binary's architecture.
pub fn host_simd(arch: Arch) -> Option<(&'static str, u32)> {
    #[cfg(target_arch = "x86_64")]
    {
        if matches!(arch, Arch::X86_64 | Arch::X86) {
            if std::arch::is_x86_feature_detected!("avx512f") {
                return Some(("AVX-512", 512));
            }
            if std::arch::is_x86_feature_detected!("avx2") {
                return Some(("AVX2", 256));
            }
            if std::arch::is_x86_feature_detected!("avx") {
                return Some(("AVX", 256));
            }
            return Some(("SSE2", 128));
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        if matches!(arch, Arch::Aarch64) {
            if std::arch::is_aarch64_feature_detected!("sve") {
                return Some(("SVE", 128));
            }
            return Some(("NEON", 128));
        }
    }
    let _ = arch;
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const X: Arch = Arch::X86_64;
    const A: Arch = Arch::Aarch64;

    #[test]
    fn control_flow() {
        assert_eq!(flow(X, "jne", "0x1400"), Flow::Branch);
        assert_eq!(flow(X, "jmp", "0x1400"), Flow::Jump);
        assert_eq!(flow(X, "call", "0x1400"), Flow::Call);
        assert_eq!(flow(X, "ret", ""), Flow::Return);
        assert_eq!(flow(X, "notrack jmp", "rax"), Flow::Jump);
        assert_eq!(flow(X, "add", "rax, 8"), Flow::Next);
        assert_eq!(flow(A, "b.ne", "0x100"), Flow::Branch);
        assert_eq!(flow(A, "cbz", "w0, 0x100"), Flow::Branch);
        assert_eq!(flow(A, "bl", "0x100"), Flow::Call);
        assert_eq!(flow(A, "ret", ""), Flow::Return);
        assert_eq!(flow(A, "b", "0x100"), Flow::Jump);
        assert_eq!(flow(Arch::RiscV, "bnez", "a0, 0x10"), Flow::Branch);
    }

    #[test]
    fn x86_reads_and_writes() {
        let vaddss = access(X, "vaddss", "xmm0, xmm0, dword ptr [rdi + rax]");
        assert_eq!(vaddss.writes, ["xmm0"]);
        assert_eq!(vaddss.reads, ["xmm0", "rdi", "rax"]);
        assert!(vaddss.load && !vaddss.store);

        let add = access(X, "add", "rax, 8");
        assert_eq!((add.reads.as_slice(), add.writes.as_slice()), (&["rax".to_owned()][..], &["rax".to_owned()][..]));

        let zero = access(X, "vxorps", "xmm0, xmm0, xmm0");
        assert!(zero.reads.is_empty());
        assert_eq!(zero.writes, ["xmm0"]);

        let cmp = access(X, "cmp", "byte ptr [rdi + rax + 4], 0");
        assert!(cmp.writes.is_empty() && cmp.load && !cmp.store);

        let store = access(X, "mov", "qword ptr [rsp + 0x28], rcx");
        assert!(store.store && !store.load);
        assert_eq!(store.reads, ["rsp", "rcx"]);

        let mov = access(X, "mov", "eax, dword ptr [rcx]");
        assert_eq!(mov.writes, ["rax"]);
        assert_eq!(mov.reads, ["rcx"]);
    }

    #[test]
    fn arm64_reads_and_writes() {
        let ldr = access(A, "ldr", "s1, [x0], #4");
        assert!(ldr.load);
        assert!(ldr.writes.contains(&"v1".to_owned()) && ldr.writes.contains(&"x0".to_owned()));
        let fadd = access(A, "fadd", "s0, s0, s1");
        assert_eq!(fadd.writes, ["v0"]);
        assert_eq!(fadd.reads, ["v0", "v1"]);
        let fmla = access(A, "fmla", "v0.4s, v1.4s, v2.4s");
        assert_eq!(fmla.reads, ["v0", "v1", "v2"]);
        let str_ = access(A, "str", "w8, [sp, #12]");
        assert!(str_.store && str_.writes.is_empty());
        let subs = access(A, "subs", "x2, x2, #1");
        assert_eq!(subs.writes, ["x2"]);
    }

    #[test]
    fn vector_widths() {
        let scalar = simd(X, "vaddss", "xmm0, xmm0, dword ptr [rdi]").unwrap();
        assert!(!scalar.packed && scalar.float);
        let packed = simd(X, "vaddps", "ymm0, ymm0, ymmword ptr [rdi]").unwrap();
        assert_eq!((packed.bits, packed.packed), (256, true));
        assert_eq!(simd(X, "vxorps", "xmm0, xmm0, xmm0"), None);
        assert_eq!(simd(X, "add", "rax, 8"), None);
        let neon = simd(A, "fadd", "v0.4s, v0.4s, v1.4s").unwrap();
        assert_eq!((neon.bits, neon.packed, neon.element), (128, true, Some(32)));
        let scalar = simd(A, "fadd", "s0, s0, s1").unwrap();
        assert!(!scalar.packed);
    }

    #[test]
    fn descriptions() {
        assert_eq!(describe(X, "vaddss").as_deref(), Some("Add scalar single-precision float"));
        assert_eq!(describe(X, "jne").as_deref(), Some("Jump if not equal"));
        assert_eq!(describe(X, "vfmadd231ps").as_deref(), Some("Fused multiply-add of packed single-precision floats"));
        assert_eq!(describe(X, "paddd").as_deref(), Some("Add packed 32-bit integers"));
        assert_eq!(describe(X, "cvtsi2sd").as_deref(), Some("Convert integer to double float"));
        assert_eq!(describe(A, "b.ne").as_deref(), Some("Branch if not equal"));
        assert_eq!(describe(A, "fmla").as_deref(), Some("Fused floating-point multiply-accumulate (vector)"));
    }

    #[test]
    fn register_names() {
        assert_eq!(register_family(X, "eax").as_deref(), Some("rax"));
        assert_eq!(register_family(X, "r10d").as_deref(), Some("r10"));
        assert_eq!(register_family(X, "ymm3").as_deref(), Some("xmm3"));
        assert_eq!(register_family(X, "byte"), None);
        assert_eq!(register_family(A, "w3").as_deref(), Some("x3"));
        assert_eq!(register_family(A, "q2").as_deref(), Some("v2"));
        let spans = register_spans(A, "v0.4s, v1.4s, [x0, #16]");
        assert_eq!(spans.iter().map(|(_, f)| f.as_str()).collect::<Vec<_>>(), ["v0", "v1", "x0"]);
        assert_eq!(&"v0.4s, v1"[spans[0].0.clone()], "v0.4s");
        assert_eq!(
            describe_register(X, "rdi", false).as_deref(),
            Some("64-bit general register · 1st integer argument")
        );
        assert_eq!(describe_register(X, "xmm0", true).as_deref(), Some("128-bit SSE register · 1st float argument and float return value"));
    }
}
