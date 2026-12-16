//! The argument comments of A4 (`xor r9d, r9d   ; lpSecurityAttributes`):
//! which instructions before a call set its arguments, by the calling
//! convention, named after the callee's parameters. The engine names
//! callees and their prototypes but not the instructions that set each
//! argument, so this reads the convention: the last write of each
//! argument register or stack slot before the call, inside the run of
//! instructions that reaches it (no branch, branch target or other call
//! between).

use std::collections::HashMap;

use dove_disasm::{Arch, isa};

use super::format::{number, split};

/// Where a convention passes arguments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Convention {
    /// rcx, rdx, r8, r9, then the stack above the 0x20 bytes of home space.
    MicrosoftX64,
    /// rdi, rsi, rdx, rcx, r8, r9 (the rest are pushed).
    SysV,
}

impl Convention {
    fn registers(self) -> &'static [&'static str] {
        match self {
            Convention::MicrosoftX64 => &["rcx", "rdx", "r8", "r9"],
            Convention::SysV => &["rdi", "rsi", "rdx", "rcx", "r8", "r9"],
        }
    }

    /// The argument a write to `destination` sets.
    fn argument(self, destination: &str) -> Option<usize> {
        let destination = destination.trim();
        if let Some(family) = isa::register_family(Arch::X86_64, destination) {
            return self.registers().iter().position(|register| *register == family);
        }
        // `[rsp+20h]`, `dword ptr [rsp+28h]`.
        let inside = destination.split_once('[')?.1.strip_suffix(']')?;
        let offset = inside.strip_prefix("rsp+").and_then(number)?;
        match self {
            Convention::MicrosoftX64 if offset >= 0x20 && offset % 8 == 0 => Some(4 + ((offset - 0x20) / 8) as usize),
            _ => None,
        }
    }
}

/// A listed instruction, for the reading.
#[derive(Clone, Copy, Debug)]
pub struct Row<'a> {
    /// The engine's text.
    pub text: &'a str,
    /// A branch or return: the flow leaves it.
    pub ends_run: bool,
    /// A branch lands on it.
    pub starts_run: bool,
    pub call: bool,
}

/// Mnemonics that write their first operand.
const WRITES: [&str; 22] = [
    "mov", "movzx", "movsx", "movsxd", "lea", "xor", "and", "or", "sub", "add", "inc", "dec", "neg", "not", "shl", "shr", "sar", "imul",
    "movabs", "cmove", "cmovne", "pop",
];

/// The comment of each row that sets an argument of a call:
/// `parameters` maps a call's row to its callee's parameter names.
pub fn argument_names(rows: &[Row], parameters: &HashMap<usize, Vec<String>>, convention: Convention) -> HashMap<usize, (String, usize)> {
    let mut out = HashMap::new();
    for (&call, names) in parameters {
        let mut claimed = vec![false; names.len()];
        let mut at = call;
        while at > 0 {
            at -= 1;
            let row = &rows[at];
            if row.call || row.ends_run {
                break;
            }
            let (mnemonic, operands) = split(row.text);
            if WRITES.contains(&mnemonic.to_ascii_lowercase().as_str()) {
                let destination = operands.split(',').next().unwrap_or_default();
                if let Some(argument) = convention.argument(destination).filter(|argument| *argument < names.len())
                    && !claimed[argument]
                {
                    claimed[argument] = true;
                    out.insert(at, (names[argument].clone(), call));
                }
            }
            if row.starts_run {
                break;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(text: &str) -> Row<'_> {
        Row { text, ends_run: false, starts_run: false, call: text.starts_with("call") }
    }

    #[test]
    fn the_writes_before_a_call_name_its_arguments() {
        // The setup of a CreateFileW call, as compilers lay it out.
        let rows = [
            row("mov esi,[140004000h]"),
            row("xor r9d,r9d"),
            row("mov [rsp+30h],r9"),
            row("mov dword ptr [rsp+28h],80h"),
            row("mov edx,80000000h"),
            row("mov dword ptr [rsp+20h],3"),
            row("lea r8d,[r9+1]"),
            row("call qword ptr [140003000h]"),
            row("cmp rax,0FFFFFFFFFFFFFFFFh"),
        ];
        let names: Vec<String> = [
            "lpFileName",
            "dwDesiredAccess",
            "dwShareMode",
            "lpSecurityAttributes",
            "dwCreationDisposition",
            "dwFlagsAndAttributes",
            "hTemplateFile",
        ]
        .map(str::to_owned)
        .into();
        let comments = argument_names(&rows, &HashMap::from([(7, names)]), Convention::MicrosoftX64);
        let get = |row: usize| {
            comments.get(&row).map(|(name, call)| {
                assert_eq!(*call, 7);
                name.as_str()
            })
        };
        assert_eq!(get(0), None, "esi is no argument register");
        assert_eq!(get(1), Some("lpSecurityAttributes"));
        assert_eq!(get(2), Some("hTemplateFile"));
        assert_eq!(get(3), Some("dwFlagsAndAttributes"));
        assert_eq!(get(4), Some("dwDesiredAccess"));
        assert_eq!(get(5), Some("dwCreationDisposition"));
        assert_eq!(get(6), Some("dwShareMode"));
        assert_eq!(get(8), None, "after the call");
    }

    #[test]
    fn only_the_last_write_before_the_call_counts_and_runs_stop_at_branches() {
        let mut rows =
            vec![row("mov ecx,1"), row("jne short 0000000140001010h"), row("mov ecx,2"), row("mov ecx,3"), row("call 0000000140002000h")];
        rows[1].ends_run = true;
        let comments = argument_names(&rows, &HashMap::from([(4, vec!["a".to_owned()])]), Convention::MicrosoftX64);
        assert_eq!(comments.get(&3), Some(&("a".to_owned(), 4)));
        assert_eq!(comments.len(), 1);
        let sysv = argument_names(
            &[row("mov edi,1"), row("call 0000000140002000h")],
            &HashMap::from([(1, vec!["fd".to_owned()])]),
            Convention::SysV,
        );
        assert_eq!(sysv.get(&0), Some(&("fd".to_owned(), 1)));
    }
}
