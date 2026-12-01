//! What a loop's instructions say about it: how many there are and of
//! which kind, how wide its vector code is, the values carried from one
//! iteration to the next (its dependency chains), how it counts (a trip
//! hint), and with llvm-mca's numbers what bounds it.

use std::path::Path;

use crate::{
    Arch, Listing,
    isa::{self, Flow, Simd},
    mca,
    objdump::Insn,
    process::Cancel,
    tools,
};

/// How many iterations llvm-mca simulates.
pub const ITERATIONS: u32 = 100;

/// Analyse loop `lp` of `listing`: its facts, then (with llvm-mca) its
/// simulated throughput and the latency of each carried chain.
pub fn analyze(listing: &Listing, lp: usize, mca_path: Option<&Path>, cancel: &Cancel) -> Analysis {
    let (body, falls) = listing.loop_body(lp);
    let insns: Vec<&Insn> = body.iter().map(|&ix| &listing.insns[ix]).collect();
    let mut facts = facts(listing.arch, &insns, &falls);
    let cpu = mca::cpu_for(listing.arch);
    let mut report = None;
    let mut cpu_label = None;
    if let Some(mca_path) = mca_path
        && mca::triple(listing.arch).is_some()
    {
        let asm = mca::assembly(listing.arch, &insns);
        report = mca::run(mca_path, listing.arch, cpu, &asm, ITERATIONS, cancel).ok();
        cpu_label = Some(match cpu {
            "native" => tools::host_cpu(mca_path).map_or_else(|| "this CPU".to_owned(), |cpu| tools::cpu_label(&cpu)),
            other => tools::cpu_label(other),
        });
        // Each chain's latency from its register forms (the loads aside).
        if !facts.chains.is_empty() {
            let mut chain_asm = String::new();
            if matches!(listing.arch, Arch::X86_64 | Arch::X86) {
                chain_asm.push_str(".intel_syntax noprefix\n");
            }
            let mut order = Vec::new();
            for (chain_ix, chain) in facts.chains.iter().enumerate() {
                for &ix in &chain.insns {
                    chain_asm.push_str(&register_form(listing.arch, insns[ix]));
                    chain_asm.push('\n');
                    order.push(chain_ix);
                }
            }
            if let Ok(timing) = mca::run(mca_path, listing.arch, cpu, &chain_asm, 1, cancel)
                && timing.insns.len() == order.len()
            {
                for (info, chain_ix) in timing.insns.iter().zip(order) {
                    let latency = facts.chains[chain_ix].latency.get_or_insert(0);
                    *latency += info.latency;
                }
            }
        }
    }
    Analysis {
        facts,
        mca: report,
        cpu: cpu_label,
        iterations: ITERATIONS,
    }
}

/// A value carried around the loop: the instructions that compute the
/// next iteration's value of `register` from this one's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chain {
    /// As the code names it ("xmm0").
    pub register: String,
    /// Indices into the loop's instructions, in order.
    pub insns: Vec<usize>,
    /// Their mnemonics.
    pub mnemonics: Vec<String>,
    /// Cycles one trip around takes, once llvm-mca measured it.
    pub latency: Option<u32>,
}

/// How a loop counts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trip {
    pub counter: String,
    /// Added each iteration (negative: counts down).
    pub step: i64,
    /// What it is compared with ("rsi", "0x40"); `None` counting to zero.
    pub bound: Option<String>,
}

impl Trip {
    /// "rax += 8 until rsi · ≈ rsi/8 trips".
    pub fn describe(&self) -> String {
        let step = self.step.unsigned_abs();
        let op = if self.step < 0 { "-=" } else { "+=" };
        match &self.bound {
            Some(bound) if step > 1 => format!("{} {op} {step} until {bound} · ≈ {bound}/{step} trips", self.counter),
            Some(bound) => format!("{} {op} {step} until {bound}", self.counter),
            None if step > 1 => format!("{} {op} {step} down to 0 · ≈ {}/{step} trips", self.counter, self.counter),
            None => format!("{} {op} {step} down to 0 · {} trips", self.counter, self.counter),
        }
    }
}

/// The static facts of a loop body.
#[derive(Clone, Debug, PartialEq)]
pub struct Facts {
    pub instructions: usize,
    pub branches: usize,
    pub loads: usize,
    pub stores: usize,
    pub calls: usize,
    /// The widest packed vector computation, if any.
    pub vector: Option<Simd>,
    /// It computes on scalar floats.
    pub scalar_float: bool,
    /// A conditional branch other than the one that loops: control flow
    /// inside the body, which keeps compilers from vectorizing.
    pub inner_branch: Option<usize>,
    pub chains: Vec<Chain>,
    pub trip: Option<Trip>,
}

impl Facts {
    /// The chain that bounds the loop: the longest (once measured), floats
    /// and vectors before integers on a tie.
    pub fn critical_chain(&self) -> Option<&Chain> {
        self.chains.iter().max_by_key(|chain| {
            let vector = chain.register.starts_with("xmm")
                || chain.register.starts_with("ymm")
                || chain.register.starts_with("zmm")
                || chain.register.starts_with('v')
                || chain.register.starts_with('s')
                || chain.register.starts_with('d');
            (chain.latency.unwrap_or(0), vector, chain.insns.len())
        })
    }
}

/// Facts about the loop body `insns` (in address order). `falls_inside[i]`
/// says whether the instruction after `insns[i]` in memory is in the loop
/// (so a branch's not-taken side stays in it).
pub fn facts(arch: Arch, insns: &[&Insn], falls_inside: &[bool]) -> Facts {
    let flows: Vec<Flow> = insns
        .iter()
        .map(|insn| isa::flow(arch, &insn.mnemonic, &insn.operands))
        .collect();
    let accesses: Vec<isa::Access> = insns
        .iter()
        .map(|insn| isa::access(arch, &insn.mnemonic, &insn.operands))
        .collect();
    let mut facts = Facts {
        instructions: insns.len(),
        branches: flows.iter().filter(|flow| matches!(flow, Flow::Jump | Flow::Branch)).count(),
        loads: accesses.iter().filter(|access| access.load).count(),
        stores: accesses.iter().filter(|access| access.store).count(),
        calls: flows.iter().filter(|flow| matches!(flow, Flow::Call)).count(),
        vector: None,
        scalar_float: false,
        inner_branch: None,
        chains: Vec::new(),
        trip: None,
    };
    for insn in insns {
        if let Some(simd) = isa::simd(arch, &insn.mnemonic, &insn.operands) {
            if simd.packed {
                if facts.vector.is_none_or(|widest| simd.bits > widest.bits) {
                    facts.vector = Some(simd);
                }
            } else if simd.float {
                facts.scalar_float = true;
            }
        }
    }
    let inside = |addr: u64| insns.iter().any(|insn| insn.addr == addr);
    let falls = |ix: usize| falls_inside.get(ix).copied().unwrap_or(false);
    // The exit test: the last conditional branch with one side leaving.
    let exit = (0..insns.len()).rev().find(|&ix| {
        flows[ix] == Flow::Branch && insns[ix].target.is_some_and(|target| inside(target) != falls(ix))
    });
    // Control flow inside the body: a conditional branch both of whose
    // sides stay in the loop (an `if`).
    facts.inner_branch = (0..insns.len())
        .find(|&ix| flows[ix] == Flow::Branch && insns[ix].target.is_some_and(inside) && falls(ix));
    facts.chains = chains(arch, insns, &accesses);
    facts.trip = exit.and_then(|exit| trip(arch, insns, exit));
    facts
}

/// Registers read before the loop writes them (so the read sees the last
/// iteration's value) and computed from themselves: recurrences.
fn chains(arch: Arch, insns: &[&Insn], accesses: &[isa::Access]) -> Vec<Chain> {
    let mut families: Vec<String> = Vec::new();
    for access in accesses {
        for reg in &access.writes {
            if !families.contains(reg) {
                families.push(reg.clone());
            }
        }
    }
    let mut chains = Vec::new();
    for family in families {
        if family == "rsp" || family == "sp" || family == "rip" {
            continue;
        }
        let first_write = accesses.iter().position(|access| access.writes.contains(&family));
        let read_before_write = accesses
            .iter()
            .enumerate()
            .any(|(ix, access)| access.reads.contains(&family) && first_write.is_none_or(|write| ix <= write));
        if !read_before_write {
            continue;
        }
        let recurrence: Vec<usize> = accesses
            .iter()
            .enumerate()
            .filter(|(_, access)| access.reads.contains(&family) && access.writes.contains(&family))
            .map(|(ix, _)| ix)
            .collect();
        if recurrence.is_empty() {
            continue;
        }
        let register = display_name(arch, &insns[recurrence[0]].operands, &family).unwrap_or(family.clone());
        chains.push(Chain {
            register,
            mnemonics: recurrence.iter().map(|&ix| insns[ix].mnemonic.clone()).collect(),
            insns: recurrence,
            latency: None,
        });
    }
    chains
}

/// How `operands` spells a register of `family` ("eax" for rax).
fn display_name(arch: Arch, operands: &str, family: &str) -> Option<String> {
    isa::register_spans(arch, operands)
        .into_iter()
        .find(|(_, f)| f == family)
        .map(|(range, _)| operands[range].split('.').next().unwrap_or("").to_owned())
}

fn parse_imm(text: &str) -> Option<i64> {
    let text = text.trim().trim_start_matches('#');
    let (negative, text) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let value = match text.strip_prefix("0x") {
        Some(hex) => i64::from_str_radix(hex, 16).ok()?,
        None => text.parse().ok()?,
    };
    Some(if negative { -value } else { value })
}

/// The counter the latch's compare (or flag-setting step) tests.
fn trip(arch: Arch, insns: &[&Insn], latch: usize) -> Option<Trip> {
    // The instruction setting the flags the latch reads (or the latch
    // itself for cbnz/tbz-style compare-and-branch).
    let latch_insn = insns[latch];
    let step_of = |register: &str| -> Option<i64> {
        let family = isa::register_family(arch, register)?;
        insns.iter().find_map(|insn| {
            let ops = isa::split_operands(&insn.operands);
            let m = insn.mnemonic.as_str();
            let dest = ops.first()?;
            let same = |op: &str| {
                isa::register_family(arch, op.split('.').next().unwrap_or(op)).as_deref() == Some(family.as_str())
            };
            if !same(dest) {
                return None;
            }
            match (m, ops.as_slice()) {
                ("inc", [_]) => Some(1),
                ("dec", [_]) => Some(-1),
                ("add" | "adds", [_, value]) => parse_imm(value),
                ("add" | "adds", [_, src, value]) if same(src) => parse_imm(value),
                ("sub" | "subs", [_, value]) => parse_imm(value).map(|v| -v),
                ("sub" | "subs", [_, src, value]) if same(src) => parse_imm(value).map(|v| -v),
                ("addi", [_, src, value]) if same(src) => parse_imm(value),
                ("lea", [_, address]) => {
                    let inner = address.trim_start_matches(|c| c != '[').trim_matches(|c| c == '[' || c == ']');
                    let (base, offset) = inner.split_once('+')?;
                    same(base.trim()).then(|| parse_imm(offset)).flatten()
                }
                _ => None,
            }
        })
    };
    let m = latch_insn.mnemonic.as_str();
    // Compare-and-branch on the counter itself.
    if matches!(m, "cbnz" | "cbz" | "bnez" | "beqz") {
        let counter = isa::split_operands(&latch_insn.operands).first()?.to_string();
        let step = step_of(&counter)?;
        return Some(Trip { counter, step, bound: None });
    }
    // Otherwise the last flag setter before the latch.
    let setter = insns[..latch].iter().rev().find(|insn| {
        let base = insn.mnemonic.as_str();
        matches!(
            base,
            "cmp" | "test" | "subs" | "adds" | "dec" | "inc" | "sub" | "add" | "cmn" | "tst"
        )
    })?;
    let ops = isa::split_operands(&setter.operands);
    match setter.mnemonic.as_str() {
        "cmp" | "cmn" => {
            // Which side changes in the loop?
            let (a, b) = (ops.first()?.to_string(), ops.get(1)?.to_string());
            if let Some(step) = step_of(&a) {
                Some(Trip { counter: a, step, bound: Some(b) })
            } else {
                let step = step_of(&b)?;
                Some(Trip { counter: b, step, bound: Some(a) })
            }
        }
        "test" if ops.len() == 2 && ops[0] == ops[1] => {
            let counter = ops[0].to_string();
            let step = step_of(&counter)?;
            Some(Trip { counter, step, bound: None })
        }
        "subs" | "dec" | "sub" | "adds" | "inc" | "add" => {
            let counter = ops.first()?.to_string();
            let step = step_of(&counter)?;
            Some(Trip { counter, step, bound: None })
        }
        _ => None,
    }
}

/// The loop's facts with llvm-mca's measurements.
#[derive(Clone, Debug, PartialEq)]
pub struct Analysis {
    pub facts: Facts,
    pub mca: Option<mca::Report>,
    /// The CPU modelled ("Alder Lake").
    pub cpu: Option<String>,
    pub iterations: u32,
}

/// What limits the loop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Bottleneck {
    /// A value carried between iterations: "vaddss → vaddss, 3 cycles".
    Dependency { chain: String, register: String, cycles: u32 },
    /// Execution ports.
    Ports { busiest: String },
    /// The front end feeding instructions: the throughput bound.
    Throughput,
    /// Nothing stands out.
    None,
}

impl Analysis {
    pub fn cycles_per_iteration(&self) -> Option<f32> {
        self.mca.as_ref().map(mca::Report::cycles_per_iteration)
    }

    /// What bounds the loop, from llvm-mca's bottleneck analysis and the
    /// critical chain.
    pub fn bottleneck(&self) -> Bottleneck {
        let Some(report) = &self.mca else {
            return Bottleneck::None;
        };
        let chain = self.facts.critical_chain();
        let cycles = report.cycles_per_iteration();
        if let Some(chain) = chain
            && let Some(latency) = chain.latency
            && (report.data_dependencies > report.resource_pressure || latency as f32 >= cycles * 0.75)
            && latency > 0
        {
            let names: Vec<&str> = chain.mnemonics.iter().map(String::as_str).collect();
            // Around and back to where it starts: "vaddss → vaddss"; an
            // unrolled run reads "addss ×4 → addss".
            let mut parts: Vec<String> = Vec::new();
            let mut ix = 0;
            while ix < names.len() {
                let run = names[ix..].iter().take_while(|name| **name == names[ix]).count();
                parts.push(if run > 1 { format!("{} ×{run}", names[ix]) } else { names[ix].to_owned() });
                ix += run;
            }
            let mut text = parts.join(" → ");
            text.push_str(" → ");
            text.push_str(names[0]);
            return Bottleneck::Dependency {
                chain: text,
                register: chain.register.clone(),
                cycles: latency,
            };
        }
        if report.resource_pressure > 5. && report.resource_pressure >= report.data_dependencies {
            let busiest = report
                .insns
                .iter()
                .filter(|info| !info.ports.is_empty())
                .max_by(|a, b| a.rthroughput.total_cmp(&b.rthroughput))
                .map(|info| info.ports.clone())
                .unwrap_or_default();
            return Bottleneck::Ports { busiest };
        }
        if report.block_rthroughput > 0. && cycles <= report.block_rthroughput * 1.15 {
            return Bottleneck::Throughput;
        }
        Bottleneck::None
    }
}

/// A recurrence instruction as llvm-mca should time it: its memory operand
/// swapped for a register of the destination's class, so the latency is
/// the computation's, not the load's.
pub fn register_form(arch: Arch, insn: &Insn) -> String {
    let ops = isa::split_operands(&insn.operands);
    if !matches!(arch, Arch::X86_64 | Arch::X86) || !ops.iter().any(|op| op.contains('[')) {
        return format!("{} {}", insn.mnemonic, insn.operands);
    }
    let dest = ops.first().copied().unwrap_or("");
    let scratch = if dest.starts_with("zmm") {
        if dest == "zmm15" { "zmm14" } else { "zmm15" }
    } else if dest.starts_with("ymm") {
        if dest == "ymm15" { "ymm14" } else { "ymm15" }
    } else if dest.starts_with("xmm") {
        if dest == "xmm15" { "xmm14" } else { "xmm15" }
    } else if dest.starts_with('r') && !dest.ends_with('d') && !dest.ends_with('w') && !dest.ends_with('b') {
        if dest == "r11" { "r10" } else { "r11" }
    } else if dest.starts_with('e') || dest.ends_with('d') {
        if dest == "r11d" { "r10d" } else { "r11d" }
    } else if dest.ends_with('w') || dest.len() == 2 && dest.ends_with('x') {
        "r11w"
    } else {
        "r11b"
    };
    let replaced: Vec<String> = ops
        .iter()
        .map(|op| if op.contains('[') { scratch.to_owned() } else { (*op).to_owned() })
        .collect();
    format!("{} {}", insn.mnemonic, replaced.join(", "))
}

/// The tooltip's sentence about `insn` (index into the loop's instructions)
/// in this loop, and whether the branch it names can be rewritten: "One add
/// per element: the branch on p.alive keeps the loop scalar."
pub fn insight(
    arch: Arch,
    analysis: &Analysis,
    insns: &[&Insn],
    ix: usize,
    branch_condition: Option<&str>,
) -> Option<(String, InsightKind)> {
    let insn = insns.get(ix)?;
    let simd = isa::simd(arch, &insn.mnemonic, &insn.operands);
    let facts = &analysis.facts;
    if let Some(simd) = simd
        && !simd.packed
        && simd.float
        && facts.vector.is_none()
        && facts.inner_branch.is_some()
    {
        let op = operation_word(&insn.mnemonic);
        let branch = match branch_condition {
            Some(condition) => format!("the branch on {condition}"),
            None => "the branch inside the loop".to_owned(),
        };
        return Some((
            format!("One {op} per element: {branch} keeps the loop scalar."),
            InsightKind::BranchKeepsScalar,
        ));
    }
    if let Some(chain) = facts.critical_chain()
        && chain.insns.contains(&ix)
        && let Some(latency) = chain.latency
    {
        let plural = if latency == 1 { "" } else { "s" };
        return Some((
            format!(
                "Each iteration waits {latency} cycle{plural} for the last one's {}: the loop can't run faster than this chain.",
                chain.register
            ),
            InsightKind::Chain,
        ));
    }
    if let Some(simd) = simd
        && simd.packed
        && let Some(element) = simd.element
    {
        let lanes = simd.bits / element;
        let kind = if simd.float { "float" } else { "integer" };
        return Some((
            format!("{lanes} × {element}-bit {kind} lanes per instruction ({}-bit vectors).", simd.bits),
            InsightKind::Vector,
        ));
    }
    if let Some(simd) = simd
        && !simd.packed
        && simd.float
        && facts.vector.is_none()
    {
        let op = operation_word(&insn.mnemonic);
        return Some((format!("One {op} per element: the loop runs scalar."), InsightKind::Scalar));
    }
    None
}

/// What [`insight`] found, for the tooltip's action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InsightKind {
    BranchKeepsScalar,
    Chain,
    Vector,
    Scalar,
}

/// "add" for vaddss, "multiply-add" for vfmadd231ps.
fn operation_word(mnemonic: &str) -> &'static str {
    let m = mnemonic.strip_prefix('v').unwrap_or(mnemonic);
    let m = m.strip_prefix('f').filter(|_| !m.starts_with("fma")).unwrap_or(m);
    if m.starts_with("fmadd") || m.starts_with("fma") || m.starts_with("mla") {
        "multiply-add"
    } else if m.starts_with("add") {
        "add"
    } else if m.starts_with("sub") {
        "subtract"
    } else if m.starts_with("mul") {
        "multiply"
    } else if m.starts_with("div") {
        "divide"
    } else if m.starts_with("min") {
        "min"
    } else if m.starts_with("max") {
        "max"
    } else if m.starts_with("sqrt") {
        "square root"
    } else {
        "operation"
    }
}

/// The condition of an `if (…)` on a source line ("p.alive"), for the
/// insight's wording.
pub fn branch_condition(source_line: &str) -> Option<String> {
    let text = source_line.trim();
    let bytes = text.as_bytes();
    // The keyword `if`, not "if" inside a word.
    let start = (0..bytes.len().saturating_sub(1)).find(|&ix| {
        &bytes[ix..ix + 2] == b"if"
            && (ix == 0 || !(bytes[ix - 1].is_ascii_alphanumeric() || bytes[ix - 1] == b'_'))
            && matches!(bytes.get(ix + 2), Some(b' ' | b'('))
    })?;
    let rest = text[start + 2..].trim_start();
    let condition = match rest.strip_prefix('(') {
        // C-like: up to the matching parenthesis.
        Some(inner) => {
            let mut depth = 1;
            let end = inner.char_indices().find_map(|(ix, ch)| {
                match ch {
                    '(' => depth += 1,
                    ')' => depth -= 1,
                    _ => {}
                }
                (depth == 0).then_some(ix)
            })?;
            inner[..end].trim()
        }
        // Rust/Go: `if p.alive {`.
        None => rest.split('{').next().unwrap_or(rest).trim(),
    };
    (!condition.is_empty() && condition.len() <= 40).then(|| condition.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn insn(addr: u64, mnemonic: &str, operands: &str, target: Option<u64>) -> Insn {
        Insn {
            addr,
            mnemonic: mnemonic.into(),
            operands: operands.into(),
            target,
            comment: None,
            source: None,
        }
    }

    fn frame_loop() -> Vec<Insn> {
        vec![
            insn(0x0f, "cmp", "byte ptr [rdi + rax + 4], 0", None),
            insn(0x14, "je", "", Some(0x1c)),
            insn(0x16, "vaddss", "xmm0, xmm0, dword ptr [rdi + rax]", None),
            insn(0x1c, "add", "rax, 8", None),
            insn(0x20, "cmp", "rsi, rax", None),
            insn(0x23, "jne", "", Some(0x0f)),
        ]
    }

    #[test]
    fn facts_of_the_frames_loop() {
        let body = frame_loop();
        let refs: Vec<&Insn> = body.iter().collect();
        // Only the latch's not-taken side (the return) leaves the loop.
        let facts = facts(Arch::X86_64, &refs, &[true, true, true, true, true, false]);
        assert_eq!(facts.instructions, 6);
        assert_eq!(facts.branches, 2);
        assert_eq!(facts.loads, 2);
        assert_eq!(facts.stores, 0);
        assert!(facts.scalar_float);
        assert!(facts.vector.is_none());
        assert_eq!(facts.inner_branch, Some(1));
        let registers: Vec<&str> = facts.chains.iter().map(|chain| chain.register.as_str()).collect();
        assert_eq!(registers, ["xmm0", "rax"]);
        assert_eq!(facts.chains[0].insns, [2]);
        let trip = facts.trip.clone().unwrap();
        assert_eq!(
            trip,
            Trip {
                counter: "rax".into(),
                step: 8,
                bound: Some("rsi".into())
            }
        );
        assert_eq!(trip.describe(), "rax += 8 until rsi · ≈ rsi/8 trips");
    }

    #[test]
    fn the_bottleneck_is_the_float_chain() {
        let body = frame_loop();
        let refs: Vec<&Insn> = body.iter().collect();
        let mut facts = facts(Arch::X86_64, &refs, &[true, true, true, true, true, false]);
        facts.chains[0].latency = Some(3);
        facts.chains[1].latency = Some(1);
        let analysis = Analysis {
            facts,
            mca: Some(mca::Report {
                iterations: 100,
                total_cycles: 204,
                data_dependencies: 60.,
                resource_pressure: 5.,
                block_rthroughput: 1.2,
                ..mca::Report::default()
            }),
            cpu: Some("Zen 4".into()),
            iterations: 100,
        };
        assert_eq!(
            analysis.bottleneck(),
            Bottleneck::Dependency {
                chain: "vaddss → vaddss".into(),
                register: "xmm0".into(),
                cycles: 3
            }
        );
        let (text, kind) = insight(Arch::X86_64, &analysis, &refs, 2, Some("p.alive")).unwrap();
        assert_eq!(text, "One add per element: the branch on p.alive keeps the loop scalar.");
        assert_eq!(kind, InsightKind::BranchKeepsScalar);
    }

    #[test]
    fn counts_down_loops() {
        let body = vec![
            insn(0x0, "ldr", "s1, [x0], #4", None),
            insn(0x4, "fadd", "s0, s0, s1", None),
            insn(0x8, "subs", "x1, x1, #1", None),
            insn(0xc, "b.ne", "", Some(0x0)),
        ];
        let refs: Vec<&Insn> = body.iter().collect();
        let facts = facts(Arch::Aarch64, &refs, &[true, true, true, false]);
        assert_eq!(facts.inner_branch, None);
        assert_eq!(facts.trip.unwrap().describe(), "x1 -= 1 down to 0 · x1 trips");
        assert!(facts.chains.iter().any(|chain| chain.register == "s0"));
    }

    #[test]
    fn memory_operands_become_registers_for_timing() {
        let vaddss = insn(0, "vaddss", "xmm0, xmm0, dword ptr [rdi + rax]", None);
        assert_eq!(register_form(Arch::X86_64, &vaddss), "vaddss xmm0, xmm0, xmm15");
        let add = insn(0, "add", "eax, dword ptr [rcx]", None);
        assert_eq!(register_form(Arch::X86_64, &add), "add eax, r11d");
    }

    #[test]
    fn conditions_from_source() {
        assert_eq!(branch_condition("        if (p.alive) sum += p.weight;").as_deref(), Some("p.alive"));
        assert_eq!(branch_condition("if p.alive && p.weight > 0.0 {").as_deref(), Some("p.alive && p.weight > 0.0"));
        assert_eq!(branch_condition("if p.alive {").as_deref(), Some("p.alive"));
        assert_eq!(branch_condition("sum += 1;"), None);
    }
}
