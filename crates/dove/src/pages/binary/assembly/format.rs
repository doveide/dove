//! An instruction as the design writes it (frames A4, A5, C4), from the
//! engine's MASM-style text: `0x…` numbers instead of `28h` and
//! `0000000140001F98h`, `, ` between operands, no `ptr`, `short` or
//! `near ptr`, RIP-relative operands as `[rip+0x1fda]`, branch targets by
//! name (`je loc_140001080`), and the name a call through memory or a
//! data operand reaches after it (`  → CreateFileW`, `   ; g_flag`). The
//! result is cut into coloured runs. No window: the listing, the graph's
//! cards and the patch diffs draw the runs.

use dove_disasm::{Arch, isa};
use gpui_kit::Hsla;

use crate::theme::Tokens;

/// What a piece of a shown instruction is, for its colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Run {
    /// An ordinary mnemonic (`mov`).
    Mnemonic,
    /// A mnemonic that changes the flow (`call`, `je`, `jmp`, `ret`).
    Branch,
    Register,
    Number,
    /// A branch target's or a call's name, a `loc_` label.
    Name,
    /// Brackets, signs, commas, sizes.
    Plain,
    /// `   ; g_default_encoding`, an argument's name.
    Comment,
}

/// An instruction as the engine gave it.
#[derive(Clone, Copy, Debug, Default)]
pub struct Shown<'a> {
    /// The engine's text (`call qword ptr [140029DE8h]`).
    pub text: &'a str,
    pub address: u64,
    /// The encoding's size in bytes.
    pub size: u64,
    /// x86-64 code: a bare bracketed address is RIP-relative.
    pub x64: bool,
    /// The address a branch, call or PC-relative operand reaches.
    pub target: Option<u64>,
    /// The name there, when the engine knows one.
    pub target_name: Option<&'a str>,
}

/// Prefixes written before a mnemonic, as part of it.
const PREFIXES: [&str; 10] = ["lock", "rep", "repe", "repz", "repne", "repnz", "notrack", "bnd", "xacquire", "xrelease"];

/// The mnemonic (with its prefixes) and the operands of `text`.
pub fn split(text: &str) -> (&str, &str) {
    let text = text.trim();
    let mut end = 0;
    for word in text.split(' ') {
        end += word.len();
        if !PREFIXES.contains(&word.to_ascii_lowercase().as_str()) {
            break;
        }
        end += 1;
    }
    let end = end.min(text.len());
    (&text[..end], text[end..].trim_start())
}

/// Whether `mnemonic` changes the flow.
pub fn is_branch(mnemonic: &str) -> bool {
    let word = mnemonic.rsplit(' ').next().unwrap_or(mnemonic).to_ascii_lowercase();
    word.starts_with('j')
        || word.starts_with("call")
        || word.starts_with("ret")
        || word.starts_with("loop")
        || matches!(word.as_str(), "b" | "bl" | "blr" | "br" | "cbz" | "cbnz" | "tbz" | "tbnz" | "iret" | "iretq" | "syscall")
        || (word.starts_with("b.") && word.len() > 2)
}

/// The runs of `insn` as shown. `label` names an address inside the
/// function being read (else branches read `loc_…`, calls `sub_…`).
pub fn runs(insn: &Shown, label: &dyn Fn(u64) -> Option<String>) -> Vec<(Run, String)> {
    let (mnemonic, operands) = split(insn.text);
    let branch = is_branch(mnemonic);
    let mut out = vec![(if branch { Run::Branch } else { Run::Mnemonic }, mnemonic.to_ascii_lowercase())];
    if operands.is_empty() {
        return out;
    }
    out.push((Run::Plain, " ".to_owned()));
    let end = insn.address.wrapping_add(insn.size);
    let operands = tidy(operands, branch);
    let call = mnemonic.to_ascii_lowercase().contains("call");
    // A direct branch: its only operand is the target.
    if branch && let Some(value) = number(&operands).filter(|value| insn.target.is_none_or(|target| target == *value)) {
        let name = insn
            .target_name
            .map(str::to_owned)
            .or_else(|| label(value))
            .unwrap_or_else(|| format!("{}_{value:x}", if call { "sub" } else { "loc" }));
        out.push((Run::Name, name));
        return out;
    }
    let mut reached = None;
    for (index, operand) in operands.split(", ").enumerate() {
        if index > 0 {
            out.push((Run::Plain, ", ".to_owned()));
        }
        reached = reached.or(memory(operand, insn, end, branch, &mut out));
    }
    let name = insn.target_name.filter(|_| reached.is_some() || insn.target.is_some());
    if let Some(name) = name {
        if branch {
            out.push((Run::Name, format!("  \u{2192} {name}")));
        } else {
            out.push((Run::Comment, format!("   ; {name}")));
        }
    }
    out
}

/// The runs' text joined (`cmp rax, -1`), for copying and the inspector.
pub fn text(runs: &[(Run, String)]) -> String {
    runs.iter().map(|(_, text)| text.as_str()).collect()
}

/// The operands of `runs` (past the mnemonic and its space) as one text
/// with each run's colour, for a column of its own beside the mnemonic's:
/// the C view's line card (A3), a comparison's changed instructions (C1).
pub fn operands(runs: &[(Run, String)], t: &Tokens) -> (String, Vec<(std::ops::Range<usize>, gpui_kit::HighlightStyle)>) {
    let mut rest = runs.iter().skip(1).peekable();
    if rest.peek().is_some_and(|(_, text)| text == " ") {
        rest.next();
    }
    let mut text = String::new();
    let mut highlights = Vec::new();
    for (run, piece) in rest {
        let start = text.len();
        text.push_str(piece);
        highlights.push((start..text.len(), gpui_kit::HighlightStyle { color: Some(run_color(*run, t)), ..Default::default() }));
    }
    (text, highlights)
}

/// The design's colour of each run.
pub fn run_color(run: Run, t: &Tokens) -> Hsla {
    match run {
        Run::Mnemonic => t.syntax.keyword,
        Run::Branch => t.syntax.branch,
        Run::Register => t.syntax.register,
        Run::Number => t.syntax.immediate,
        Run::Name => t.syntax.function,
        Run::Plain => t.syntax.punctuation,
        Run::Comment => t.syntax.comment,
    }
}

/// The operands without MASM's words: `ptr`, `short`, `near`, and a size
/// on a branch's memory operand (`call [rip+0x1fda]`); `,` spaced.
fn tidy(operands: &str, branch: bool) -> String {
    let mut words = Vec::new();
    for word in operands.split(' ') {
        let lower = word.to_ascii_lowercase();
        if matches!(lower.as_str(), "ptr" | "short" | "near" | "far") {
            continue;
        }
        if branch && SIZES.contains(&lower.as_str()) {
            continue;
        }
        words.push(word);
    }
    let joined = words.join(" ");
    let mut out = String::with_capacity(joined.len() + 4);
    for piece in joined.split(',') {
        if !out.is_empty() {
            out.push_str(", ");
        }
        out.push_str(piece.trim());
    }
    out
}

const SIZES: [&str; 10] = ["byte", "word", "dword", "qword", "tbyte", "xmmword", "ymmword", "zmmword", "fword", "oword"];

/// One operand into runs. A bare bracketed address in x86-64 code is
/// RIP-relative: written `[rip+0x…]` from the instruction's end. Returns
/// the address the operand reaches through memory, when it has one.
fn memory(operand: &str, insn: &Shown, end: u64, branch: bool, out: &mut Vec<(Run, String)>) -> Option<u64> {
    let (Some(open), Some(close)) = (operand.find('['), operand.rfind(']')) else {
        pieces(operand, out);
        return None;
    };
    let inside = &operand[open + 1..close];
    let Some(absolute) = number(inside) else {
        pieces(operand, out);
        return None;
    };
    if !insn.x64
        || open > 0 && !branch && !operand[..open].trim().split(' ').all(|word| SIZES.contains(&word.to_ascii_lowercase().as_str()))
    {
        pieces(operand, out);
        return Some(absolute);
    }
    pieces(&operand[..open], out);
    let displacement = absolute.wrapping_sub(end) as i64;
    let (sign, magnitude) = if displacement < 0 { ('-', displacement.unsigned_abs()) } else { ('+', displacement as u64) };
    out.push((Run::Plain, "[".to_owned()));
    out.push((Run::Register, "rip".to_owned()));
    out.push((Run::Plain, sign.to_string()));
    out.push((Run::Number, show_number(magnitude)));
    out.push((Run::Plain, "]".to_owned()));
    pieces(&operand[close + 1..], out);
    Some(absolute)
}

/// Text into registers, numbers and the rest; MASM numbers rewritten.
fn pieces(text: &str, out: &mut Vec<(Run, String)>) {
    let bytes = text.as_bytes();
    let mut plain = String::new();
    let mut at = 0;
    while at < bytes.len() {
        let starts_word = at == 0 || !(bytes[at - 1].is_ascii_alphanumeric() || bytes[at - 1] == b'_');
        if starts_word && (bytes[at].is_ascii_alphanumeric() || bytes[at] == b'_') {
            let mut end = at;
            while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
                end += 1;
            }
            let word = &text[at..end];
            let run = if bytes[at].is_ascii_digit() {
                number(word).map(|value| {
                    // A sign before it belongs to the number when it is
                    // the start of an operand (`-1`); in `[rsp-0x430]` it
                    // stays punctuation.
                    (Run::Number, show_signed(value))
                })
            } else if isa::register_family(Arch::X86_64, word).is_some() || isa::register_family(Arch::Aarch64, word).is_some() {
                Some((Run::Register, word.to_ascii_lowercase()))
            } else {
                None
            };
            match run {
                Some(run) => {
                    if !plain.is_empty() {
                        out.push((Run::Plain, std::mem::take(&mut plain)));
                    }
                    out.push(run);
                }
                None => plain.push_str(word),
            }
            at = end;
            continue;
        }
        plain.push(bytes[at] as char);
        at += 1;
    }
    if !plain.is_empty() {
        out.push((Run::Plain, plain));
    }
}

/// A whole-word number: MASM hex (`0FFFFh`, `28h`), C hex (`0x28`) or
/// decimal.
pub fn number(word: &str) -> Option<u64> {
    let word = word.trim();
    if let Some(hex) = word.strip_prefix("0x").or_else(|| word.strip_prefix("0X")) {
        return u64::from_str_radix(hex, 16).ok();
    }
    if let Some(hex) = word.strip_suffix('h').or_else(|| word.strip_suffix('H')) {
        return hex.starts_with(|c: char| c.is_ascii_digit()).then(|| u64::from_str_radix(hex, 16).ok()).flatten();
    }
    word.parse().ok()
}

/// Below ten in decimal, else `0x…` lowercase.
pub fn show_number(value: u64) -> String {
    if value < 10 { value.to_string() } else { format!("0x{value:x}") }
}

/// A value with its top bit set is a negative immediate (`-1`, not
/// `0xffffffffffffffff`).
fn show_signed(value: u64) -> String {
    if value > i64::MAX as u64 { format!("-{}", show_number(value.wrapping_neg())) } else { show_number(value) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(text: &str, address: u64, size: u64) -> Shown<'_> {
        Shown { text, address, size, x64: true, ..Shown::default() }
    }

    fn line(insn: &Shown) -> String {
        text(&runs(insn, &|_| None))
    }

    #[test]
    fn masm_numbers_read_as_the_design_writes_them() {
        assert_eq!(line(&shown("mov [rsp+450h],rax", 0x140001010, 8)), "mov [rsp+0x450], rax");
        assert_eq!(line(&shown("mov dword ptr [rsp+28h],80h", 0, 8)), "mov dword [rsp+0x28], 0x80");
        assert_eq!(line(&shown("mov dword ptr [rsp+20h],3", 0, 8)), "mov dword [rsp+0x20], 3");
        assert_eq!(line(&shown("cmp rax,0FFFFFFFFFFFFFFFFh", 0, 4)), "cmp rax, -1");
        assert_eq!(line(&shown("mov edx,80000000h", 0, 5)), "mov edx, 0x80000000");
        assert_eq!(line(&shown("lea rbp,[rsp-430h]", 0, 8)), "lea rbp, [rsp-0x430]");
        assert_eq!(line(&shown("lea r8d,[r9+1]", 0, 4)), "lea r8d, [r9+1]");
        assert_eq!(line(&shown("int 3", 0, 1)), "int 3");
        assert_eq!(line(&shown("ret", 0, 1)), "ret");
        assert_eq!(line(&shown("rep stosb", 0, 2)), "rep stosb");
    }

    #[test]
    fn rip_relative_operands_are_written_from_the_instruction_end() {
        let call =
            Shown { target: Some(0x140003000), target_name: Some("CreateFileW"), ..shown("call qword ptr [140003000h]", 0x140001020, 6) };
        assert_eq!(line(&call), "call [rip+0x1fda]  \u{2192} CreateFileW");
        let load = Shown { target: Some(0x140004000), target_name: Some("g_flag"), ..shown("mov esi,[140004000h]", 0x140001030, 6) };
        assert_eq!(line(&load), "mov esi, [rip+0x2fca]   ; g_flag");
        assert_eq!(line(&shown("cmp [140000000h],ax", 0x140001000, 7)), "cmp [rip-0x1007], ax");
        // 32-bit code addresses memory absolutely.
        let x86 = Shown { x64: false, ..shown("mov eax,[401000h]", 0x400000, 5) };
        assert_eq!(line(&x86), "mov eax, [0x401000]");
    }

    #[test]
    fn branches_name_their_targets() {
        let je = Shown { target: Some(0x140001080), ..shown("je near ptr 0000000140001080h", 0x140001040, 6) };
        assert_eq!(line(&je), "je loc_140001080");
        assert_eq!(text(&runs(&je, &|address| (address == 0x140001080).then(|| "done".to_owned()))), "je done");
        let short = shown("jmp short 0000000140001076h", 0, 2);
        assert_eq!(line(&short), "jmp loc_140001076");
        let call = Shown { target: Some(0x14000662e), target_name: Some("memset"), ..shown("call 000000014000662Eh", 0, 5) };
        assert_eq!(line(&call), "call memset");
        assert_eq!(line(&shown("call 000000014000662Eh", 0, 5)), "call sub_14000662e");
    }

    #[test]
    fn runs_carry_the_colours_kinds() {
        let call =
            Shown { target: Some(0x140003000), target_name: Some("CreateFileW"), ..shown("call qword ptr [140003000h]", 0x140001020, 6) };
        let kinds: Vec<Run> = runs(&call, &|_| None).into_iter().map(|(run, _)| run).collect();
        assert_eq!(kinds, [Run::Branch, Run::Plain, Run::Plain, Run::Register, Run::Plain, Run::Number, Run::Plain, Run::Name]);
        let mov = runs(&shown("mov [rsp+450h],rax", 0, 8), &|_| None);
        assert_eq!(mov[0], (Run::Mnemonic, "mov".to_owned()));
        assert!(mov.contains(&(Run::Register, "rsp".to_owned())));
        assert!(mov.contains(&(Run::Number, "0x450".to_owned())));
        assert!(mov.contains(&(Run::Register, "rax".to_owned())));
        assert_eq!(split("lock cmpxchg [rcx],edx"), ("lock cmpxchg", "[rcx],edx"));
    }
}
