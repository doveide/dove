//! llvm-mca: a loop body's throughput on a CPU's scheduling model.
//!
//! The loop's instructions are fed back as assembly, their jump targets
//! turned into local labels (targets outside the loop into one exit label),
//! and the report's summary, bottleneck analysis, per-instruction table and
//! resource pressure are parsed.

use std::path::Path;

use crate::{
    Arch,
    isa::{self, Flow},
    objdump::Insn,
    process::{self, Cancel},
};

/// What llvm-mca reports for a block.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Report {
    pub iterations: u32,
    pub instructions: u32,
    pub total_cycles: u32,
    pub dispatch_width: u32,
    pub ipc: f32,
    pub block_rthroughput: f32,
    /// Share of cycles with backend pressure from each cause, percent.
    pub resource_pressure: f32,
    pub data_dependencies: f32,
    pub register_dependencies: f32,
    pub memory_dependencies: f32,
    /// One per input instruction, in order.
    pub insns: Vec<InsnInfo>,
}

impl Report {
    pub fn cycles_per_iteration(&self) -> f32 {
        if self.iterations == 0 {
            0.
        } else {
            self.total_cycles as f32 / self.iterations as f32
        }
    }
}

/// An instruction's timing on the modelled CPU.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct InsnInfo {
    pub uops: u32,
    pub latency: u32,
    pub rthroughput: f32,
    pub may_load: bool,
    pub may_store: bool,
    /// The resources it uses, as the model names them, shortened ("FP23",
    /// "Port00/01/05").
    pub ports: String,
}

/// The target triple llvm-mca needs for `arch`.
pub fn triple(arch: Arch) -> Option<&'static str> {
    match arch {
        Arch::X86_64 => Some("x86_64-unknown-unknown"),
        Arch::X86 => Some("i686-unknown-unknown"),
        Arch::Aarch64 => Some("aarch64-unknown-unknown"),
        Arch::Arm => Some("armv7-unknown-unknown"),
        Arch::RiscV => Some("riscv64-unknown-unknown"),
        Arch::Other => None,
    }
}

/// The CPU to model: the host's when it runs `arch`, else a common one.
pub fn cpu_for(arch: Arch) -> &'static str {
    let host = match std::env::consts::ARCH {
        "x86_64" => Arch::X86_64,
        "aarch64" => Arch::Aarch64,
        _ => Arch::Other,
    };
    if host == arch {
        return "native";
    }
    match arch {
        Arch::X86_64 | Arch::X86 => "x86-64-v3",
        Arch::Aarch64 => "neoverse-n1",
        Arch::Arm => "cortex-a72",
        Arch::RiscV => "sifive-u74",
        Arch::Other => "generic",
    }
}

/// The loop body `insns` as assembly llvm-mca accepts.
pub fn assembly(arch: Arch, insns: &[&Insn]) -> String {
    let mut out = String::new();
    if matches!(arch, Arch::X86_64 | Arch::X86) {
        out.push_str(".intel_syntax noprefix\n");
    }
    let inside = |addr: u64| insns.iter().any(|insn| insn.addr == addr);
    let mut exit_used = false;
    for insn in insns {
        if insns.iter().any(|other| other.target == Some(insn.addr)) {
            out.push_str(&format!(".Ldove_{:x}:\n", insn.addr));
        }
        let mut operands = insn.operands.clone();
        let flow = isa::flow(arch, &insn.mnemonic, &insn.operands);
        if matches!(flow, Flow::Jump | Flow::Branch | Flow::Call)
            && let Some(target) = insn.target
        {
            let label = if inside(target) {
                format!(".Ldove_{target:x}")
            } else {
                exit_used = true;
                ".Ldove_exit".to_owned()
            };
            operands = if operands.is_empty() { label } else { format!("{operands}, {label}") };
        }
        // `adrp x0, 0x100004000`: an address operand needs a symbol.
        if !matches!(arch, Arch::X86_64 | Arch::X86) && insn.mnemonic.starts_with("adr") {
            let parts = isa::split_operands(&operands);
            if parts.len() == 2 && parts[1].starts_with("0x") {
                exit_used = true;
                operands = format!("{}, .Ldove_exit", parts[0]);
            }
        }
        out.push_str(&insn.mnemonic);
        if !operands.is_empty() {
            out.push(' ');
            out.push_str(&operands);
        }
        out.push('\n');
    }
    if exit_used {
        out.push_str(".Ldove_exit:\n");
    }
    out
}

/// Run llvm-mca over `asm`.
pub fn run(mca: &Path, arch: Arch, cpu: &str, asm: &str, iterations: u32, cancel: &Cancel) -> Result<Report, String> {
    let triple = triple(arch).ok_or("llvm-mca does not model this architecture")?;
    let mut command = process::hidden(mca);
    command.args([
        format!("-mtriple={triple}"),
        format!("-mcpu={cpu}"),
        format!("-iterations={iterations}"),
        "-bottleneck-analysis".to_owned(),
        "-resource-pressure".to_owned(),
        "-instruction-info".to_owned(),
        "-".to_owned(),
    ]);
    let output = process::run(&mut command, Some(asm.as_bytes().to_vec()), cancel).map_err(|err| err.to_string())?;
    if !output.success {
        return Err(crate::objdump::first_line(&output.stderr, "llvm-mca failed"));
    }
    Ok(parse(&output.stdout))
}

/// Parse an llvm-mca report.
pub fn parse(text: &str) -> Report {
    let mut report = Report::default();
    let lines: Vec<&str> = text.lines().collect();
    let number = |line: &str| -> Option<f32> {
        line.split(':').nth(1)?.trim().split_whitespace().next()?.parse().ok()
    };
    let percent = |line: &str| -> Option<f32> {
        let open = line.find('[')?;
        let close = line[open..].find(']')? + open;
        line[open + 1..close].trim().trim_end_matches('%').trim().parse().ok()
    };
    for line in &lines {
        let trimmed = line.trim();
        let key = trimmed.split(':').next().unwrap_or("").trim();
        match key {
            "Iterations" => report.iterations = number(trimmed).unwrap_or(0.) as u32,
            "Instructions" => report.instructions = number(trimmed).unwrap_or(0.) as u32,
            "Total Cycles" => report.total_cycles = number(trimmed).unwrap_or(0.) as u32,
            "Dispatch Width" => report.dispatch_width = number(trimmed).unwrap_or(0.) as u32,
            "IPC" => report.ipc = number(trimmed).unwrap_or(0.),
            "Block RThroughput" => report.block_rthroughput = number(trimmed).unwrap_or(0.),
            _ => {}
        }
        if trimmed.starts_with("Resource Pressure") {
            report.resource_pressure = percent(trimmed).unwrap_or(0.);
        } else if trimmed.starts_with("Data Dependencies") {
            report.data_dependencies = percent(trimmed).unwrap_or(0.);
        } else if trimmed.starts_with("- Register Dependencies") {
            report.register_dependencies = percent(trimmed).unwrap_or(0.);
        } else if trimmed.starts_with("- Memory Dependencies") {
            report.memory_dependencies = percent(trimmed).unwrap_or(0.);
        }
    }
    report.insns = instruction_info(&lines);
    let ports = resource_ports(&lines);
    for (info, ports) in report.insns.iter_mut().zip(ports) {
        info.ports = ports;
    }
    report
}

/// The "Instruction Info" table, read by its header's column positions
/// (newer versions add columns).
fn instruction_info(lines: &[&str]) -> Vec<InsnInfo> {
    let Some(header_ix) = lines
        .iter()
        .position(|line| line.trim_start().starts_with("[1]") && line.contains("Instructions:"))
    else {
        return Vec::new();
    };
    // Legend: "[4]: MayLoad".
    let legend = |name: &str| -> Option<usize> {
        lines.iter().find_map(|line| {
            let line = line.trim();
            let (column, label) = line.split_once(':')?;
            (label.trim() == name)
                .then(|| column.trim_matches(|c| c == '[' || c == ']').parse::<usize>().ok())
                .flatten()
        })
    };
    let header = lines[header_ix];
    let column_at = |column: usize| header.find(&format!("[{column}]"));
    let text_at = header.find("Instructions:").unwrap_or(header.len());
    let load_at = legend("MayLoad").and_then(column_at);
    let store_at = legend("MayStore").and_then(column_at);
    let mut out = Vec::new();
    for line in &lines[header_ix + 1..] {
        if line.trim().is_empty() {
            break;
        }
        let fields: Vec<&str> = line[..text_at.min(line.len())].split_whitespace().collect();
        if fields.len() < 3 {
            continue;
        }
        let flag = |at: Option<usize>| at.and_then(|at| line.get(at..at + 3)).is_some_and(|cell| cell.contains('*'));
        out.push(InsnInfo {
            uops: fields[0].parse().unwrap_or(0),
            latency: fields[1].parse().unwrap_or(0),
            rthroughput: fields[2].parse().unwrap_or(0.),
            may_load: flag(load_at),
            may_store: flag(store_at),
            ports: String::new(),
        });
    }
    out
}

/// For each instruction, the resources the "Resource pressure by
/// instruction" table shows it using.
fn resource_ports(lines: &[&str]) -> Vec<String> {
    // "[0]   - ADLPPort00"
    let mut names: Vec<(usize, String)> = Vec::new();
    if let Some(start) = lines.iter().position(|line| line.trim() == "Resources:") {
        for line in &lines[start + 1..] {
            let line = line.trim();
            let Some((column, name)) = line.split_once('-') else {
                break;
            };
            let column = column.trim().trim_matches(|c| c == '[' || c == ']');
            let Ok(column) = column.split('.').next().unwrap_or(column).parse::<usize>() else {
                break;
            };
            // Sub-units ("[5.0]") keep their parent's number; use the name.
            names.push((column, name.trim().to_owned()));
        }
    }
    names.dedup_by(|a, b| a.0 == b.0);
    let Some(table) = lines.iter().position(|line| line.trim() == "Resource pressure by instruction:") else {
        return Vec::new();
    };
    let Some(header) = lines.get(table + 1) else {
        return Vec::new();
    };
    let text_at = header.find("Instructions:").unwrap_or(header.len());
    // Each column's position, in header order.
    let mut columns = Vec::new();
    let mut search = 0;
    while let Some(open) = header[search..text_at].find('[') {
        let open = search + open;
        let Some(close) = header[open..].find(']') else {
            break;
        };
        let label = &header[open + 1..open + close];
        let index: usize = label.split('.').next().unwrap_or(label).parse().unwrap_or(usize::MAX);
        columns.push((open, open + close + 1, index));
        search = open + close + 1;
    }
    let prefix = common_prefix(&names.iter().map(|(_, name)| name.as_str()).collect::<Vec<_>>());
    let mut out = Vec::new();
    for line in &lines[table + 2..] {
        if line.trim().is_empty() {
            break;
        }
        let mut used = Vec::new();
        for (ix, &(start, _, index)) in columns.iter().enumerate() {
            let end = columns.get(ix + 1).map_or(text_at, |next| next.0);
            let cell = line.get(start..end.min(line.len())).unwrap_or("").trim();
            if !cell.is_empty()
                && cell != "-"
                && let Some((_, name)) = names.iter().find(|(column, _)| *column == index)
            {
                let short = name.strip_prefix(prefix.as_str()).unwrap_or(name).to_owned();
                if !used.contains(&short) {
                    used.push(short);
                }
            }
        }
        out.push(join_ports(&used));
    }
    out
}

/// The longest prefix every name shares, cut back to before its last
/// capital-and-lower word so "ADLPPort00", "ADLPPort01" keep "Port".
fn common_prefix(names: &[&str]) -> String {
    let Some(first) = names.first() else {
        return String::new();
    };
    let mut len = first.len();
    for name in &names[1..] {
        len = len.min(first.bytes().zip(name.bytes()).take_while(|(a, b)| a == b).count());
    }
    let mut prefix = &first[..len];
    // Back off to the end of the model's tag: the last upper-to-upper or
    // digit-to-upper boundary before a word ("ADLP|Port", "Zn4|FP").
    let bytes = prefix.as_bytes();
    let mut cut = 0;
    for ix in 1..bytes.len() {
        let boundary = bytes[ix].is_ascii_uppercase()
            && (bytes[ix - 1].is_ascii_digit() || bytes[ix - 1].is_ascii_uppercase())
            && bytes.get(ix + 1).is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_uppercase());
        if boundary {
            cut = ix;
        }
    }
    if cut > 0 && bytes.get(cut + 1).is_some_and(u8::is_ascii_lowercase) {
        prefix = &prefix[..cut];
    } else if let Some(word_start) = (1..bytes.len()).rev().find(|&ix| bytes[ix].is_ascii_uppercase() && bytes[ix - 1].is_ascii_digit()) {
        prefix = &prefix[..word_start];
    }
    prefix.to_owned()
}

/// "FP2", "FP3" as "FP23"; "Port00", "Port05" as "Port00/05".
fn join_ports(ports: &[String]) -> String {
    if ports.is_empty() {
        return String::new();
    }
    let stem = |name: &str| name.trim_end_matches(|c: char| c.is_ascii_digit()).to_owned();
    let first_stem = stem(&ports[0]);
    if ports.iter().all(|port| stem(port) == first_stem && port.len() > first_stem.len()) {
        let suffixes: Vec<&str> = ports.iter().map(|port| &port[first_stem.len()..]).collect();
        let joiner = if suffixes.iter().all(|suffix| suffix.len() == 1) { "" } else { "/" };
        return format!("{first_stem}{}", suffixes.join(joiner));
    }
    ports.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPORT: &str = "Iterations:        100
Instructions:      600
Total Cycles:      409
Total uOps:        700

Dispatch Width:    6
uOps Per Cycle:    1.71
IPC:               1.47
Block RThroughput: 1.2


Cycles with backend pressure increase [ 20.29% ]
Throughput Bottlenecks: 
  Resource Pressure       [ 0.00% ]
  Data Dependencies:      [ 20.29% ]
  - Register Dependencies [ 20.29% ]
  - Memory Dependencies   [ 0.00% ]

Instruction Info:
[1]: #uOps
[2]: Latency
[3]: RThroughput
[4]: MayLoad
[5]: MayStore
[6]: HasSideEffects (U)

[1]    [2]    [3]    [4]    [5]    [6]    Instructions:
 2      6     0.33    *                   cmp\tbyte ptr [rdi + rax + 4], 0
 1      1     0.50                        je\t.Ltmp0
 2      10    0.50    *                   vaddss\txmm0, xmm0, dword ptr [rdi + rax]
 0      1     0.00                        add\trax, 8
 1      1     0.20                        cmp\trsi, rax
 1      1     0.50                        jne\t.Ltmp1


Resources:
[0]   - ADLPPort00
[1]   - ADLPPort01
[2]   - ADLPPort02
[3]   - ADLPPort03
[4]   - ADLPPort04
[5]   - ADLPPort05


Resource pressure per iteration:
[0]    [1]    [2]    [3]    [4]    [5]    
0.50   0.50   0.67   0.67    -     1.00   

Resource pressure by instruction:
[0]    [1]    [2]    [3]    [4]    [5]    Instructions:
 -      -     0.33   0.33    -     0.33   cmp\tbyte ptr [rdi + rax + 4], 0
0.50    -      -      -      -      -     je\t.Ltmp0
 -     0.50   0.33   0.33    -      -     vaddss\txmm0, xmm0, dword ptr [rdi + rax]
 -      -      -      -      -      -     add\trax, 8
 -      -      -      -      -     0.67   cmp\trsi, rax
0.50    -      -      -      -      -     jne\t.Ltmp1
";

    #[test]
    fn parses_the_report() {
        let report = parse(REPORT);
        assert_eq!(report.iterations, 100);
        assert_eq!(report.total_cycles, 409);
        assert_eq!(report.dispatch_width, 6);
        assert!((report.ipc - 1.47).abs() < 1e-6);
        assert!((report.cycles_per_iteration() - 4.09).abs() < 1e-4);
        assert!((report.data_dependencies - 20.29).abs() < 1e-4);
        assert_eq!(report.resource_pressure, 0.);
        assert_eq!(report.insns.len(), 6);
        let vaddss = &report.insns[2];
        assert_eq!((vaddss.uops, vaddss.latency, vaddss.rthroughput), (2, 10, 0.5));
        assert!(vaddss.may_load && !vaddss.may_store);
        assert!(!report.insns[1].may_load);
        assert_eq!(vaddss.ports, "Port01/02/03");
        assert_eq!(report.insns[3].ports, "");
        assert_eq!(report.insns[1].ports, "Port00");
    }

    #[test]
    fn port_names() {
        assert_eq!(join_ports(&["FP2".into(), "FP3".into()]), "FP23");
        assert_eq!(join_ports(&["Port00".into(), "Port05".into()]), "Port00/05");
        assert_eq!(common_prefix(&["Zn4FP0", "Zn4FP1", "Zn4ALU0"]), "Zn4");
        assert_eq!(common_prefix(&["ADLPPort00", "ADLPPort01"]), "ADLP");
    }

    #[test]
    fn loop_assembly_uses_labels() {
        let insn = |addr: u64, mnemonic: &str, operands: &str, target: Option<u64>| Insn {
            addr,
            mnemonic: mnemonic.into(),
            operands: operands.into(),
            target,
            comment: None,
            source: None,
        };
        let body = [
            insn(0x0f, "cmp", "byte ptr [rdi + rax + 4], 0", None),
            insn(0x14, "je", "", Some(0x1c)),
            insn(0x16, "vaddss", "xmm0, xmm0, dword ptr [rdi + rax]", None),
            insn(0x1c, "add", "rax, 8", None),
            insn(0x23, "jne", "", Some(0x0f)),
            insn(0x25, "call", "", Some(0x900)),
        ];
        let refs: Vec<&Insn> = body.iter().collect();
        let asm = assembly(Arch::X86_64, &refs);
        assert_eq!(
            asm,
            ".intel_syntax noprefix\n.Ldove_f:\ncmp byte ptr [rdi + rax + 4], 0\nje .Ldove_1c\n\
             vaddss xmm0, xmm0, dword ptr [rdi + rax]\n.Ldove_1c:\nadd rax, 8\njne .Ldove_f\n\
             call .Ldove_exit\n.Ldove_exit:\n"
        );
    }
}
