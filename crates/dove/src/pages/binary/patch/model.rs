//! The patch's words and rows, decided without a window: what the
//! assemble note says, the C diff's rows with their line numbers and
//! addresses, a new set's name and the copy's suggested file name.

use dove_binary::wire::{decompile::PseudoLine, patch::DiffLine};

/// "1 change", "2 changes".
pub fn count(n: usize, word: &str) -> String {
    if n == 1 { format!("1 {word}") } else { format!("{n} {word}s") }
}

/// What an instruction typed over another assembles to, and what fills the
/// rest: `sizes` are the listed instructions' sizes from the edited one on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Draft {
    /// The new code's size.
    pub length: u64,
    /// Instructions it replaces.
    pub replaced: usize,
    /// Their bytes.
    pub old: u64,
}

impl Draft {
    /// The fewest instructions that hold `length` bytes, as the engine
    /// replaces them; none when the listing ends first.
    pub fn new(length: u64, sizes: &[u64]) -> Option<Draft> {
        let mut old = 0;
        for (index, size) in sizes.iter().enumerate() {
            old += size;
            if old >= length {
                return Some(Draft { length, replaced: index + 1, old });
            }
        }
        None
    }

    /// The nop bytes after the new code.
    pub fn padding(&self) -> u64 {
        self.old - self.length
    }

    /// "Assembles to 5 bytes. The old instruction had 6, so a nop fills
    /// the gap."
    pub fn note(&self) -> String {
        let assembles = format!("Assembles to {}.", count(self.length as usize, "byte"));
        let fill = match self.padding() {
            0 => None,
            1 => Some("so a nop fills the gap"),
            _ => Some("so nops fill the gap"),
        };
        match (self.replaced, fill) {
            (1, None) => format!("{assembles} The old instruction had as many."),
            (1, Some(fill)) => format!("{assembles} The old instruction had {}, {fill}.", self.old),
            (n, None) => format!("{assembles} It replaces the next {n} instructions, {} bytes.", self.old),
            (n, Some(fill)) => format!("{assembles} It replaces the next {n} instructions, {} bytes, {fill}.", self.old),
        }
    }
}

/// A changed line of the C diff: its number on its side and the address
/// of the instruction it starts at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CLine {
    pub removed: bool,
    /// From 1, on its side (before for removed lines, after for added).
    pub line: Option<usize>,
    pub address: Option<u64>,
    pub text: String,
}

/// The changed lines of a pseudocode diff, numbered against `current`
/// (the C as shown now: the diff's before side). The `//` header before
/// the signature (the decompiler's assumptions) is left out: it counts
/// what the whole function assumes, not the code the patch changed.
pub fn c_rows(diff: &[DiffLine], current: &[PseudoLine]) -> Vec<CLine> {
    let before: Vec<&str> = diff.iter().filter(|line| !matches!(line, DiffLine::Added(_))).map(DiffLine::text).collect();
    let start = (0..current.len().max(1))
        .find(|start| before.iter().enumerate().all(|(offset, text)| current.get(start + offset).is_some_and(|line| line.text == *text)));
    let address = |index: usize| current.get(index).and_then(|line| line.source.as_ref()).map(|source| source.address);
    let mut out = Vec::new();
    let (mut old, mut new) = (start.unwrap_or(0), start.unwrap_or(0));
    let mut last_removed: Option<u64> = None;
    for line in diff {
        let header = line.text().trim_start().starts_with("//") && line.text() == line.text().trim_start();
        match line {
            DiffLine::Same(_) => {
                old += 1;
                new += 1;
                last_removed = None;
            }
            DiffLine::Removed(text) => {
                if !header {
                    last_removed = address(old).or(last_removed);
                    out.push(CLine { removed: true, line: start.map(|_| old + 1), address: address(old), text: text.clone() });
                }
                old += 1;
            }
            DiffLine::Added(text) => {
                if !header {
                    out.push(CLine {
                        removed: false,
                        line: start.map(|_| new + 1),
                        address: last_removed.or_else(|| address(old)),
                        text: text.clone(),
                    });
                }
                new += 1;
            }
        }
    }
    out
}

/// A name for a new set of yours: `patch-1`, or the next one free.
pub fn next_name(taken: &[&str]) -> String {
    (1..).map(|n| format!("patch-{n}")).find(|name| !taken.contains(&name.as_str())).unwrap_or_default()
}

/// The copy's suggested file name: `tool-no-file.exe`.
pub fn copy_name(file: &str, set: &str) -> String {
    match file.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => format!("{stem}-{set}.{extension}"),
        _ => format!("{file}-{set}"),
    }
}

#[cfg(test)]
mod tests {
    use dove_binary::wire::decompile::SourceSpan;

    use super::*;

    #[test]
    fn the_note_says_what_fills_the_gap() {
        // mov ebx, [rip+…] (6 bytes) typed over as mov ebx, 3 (5 bytes).
        let draft = Draft::new(5, &[6, 5, 8]).unwrap();
        assert_eq!(draft.note(), "Assembles to 5 bytes. The old instruction had 6, so a nop fills the gap.");
        assert_eq!(Draft::new(6, &[6]).unwrap().note(), "Assembles to 6 bytes. The old instruction had as many.");
        let long = Draft::new(7, &[3, 3, 4]).unwrap();
        assert_eq!((long.replaced, long.padding()), (3, 3));
        assert_eq!(long.note(), "Assembles to 7 bytes. It replaces the next 3 instructions, 10 bytes, so nops fill the gap.");
        assert_eq!(Draft::new(9, &[3, 3]), None, "the listing ends first");
        assert_eq!(Draft::new(1, &[1]).unwrap().note(), "Assembles to 1 byte. The old instruction had as many.");
    }

    fn line(text: &str, address: Option<u64>) -> PseudoLine {
        PseudoLine {
            text: text.to_owned(),
            source: address.map(|address| SourceSpan { address, size: 1, ..SourceSpan::default() }),
            ..PseudoLine::default()
        }
    }

    #[test]
    fn c_rows_number_the_changed_lines_on_their_sides() {
        let current = vec![
            line("// assumes: microsoft_x64 at 6 calls", None),
            line("int32_t sub_140001000(LPCWSTR rcx) {", None),
            line("    uint32_t local_424;", None),
            line("    uint32_t v1 = g_140004000;", Some(0x140001024)),
            line("    HANDLE v2 = CreateFileW(rcx, 0x80000000, 1, 0, 3, 0x80, 0);", Some(0x14000102f)),
            line("}", None),
        ];
        let diff = vec![
            DiffLine::Removed("// assumes: microsoft_x64 at 6 calls".into()),
            DiffLine::Added("// assumes: microsoft_x64 at 5 calls".into()),
            DiffLine::Same("int32_t sub_140001000(LPCWSTR rcx) {".into()),
            DiffLine::Same("    uint32_t local_424;".into()),
            DiffLine::Removed("    uint32_t v1 = g_140004000;".into()),
            DiffLine::Added("    uint32_t v1 = 3;".into()),
            DiffLine::Same("    HANDLE v2 = CreateFileW(rcx, 0x80000000, 1, 0, 3, 0x80, 0);".into()),
        ];
        let rows = c_rows(&diff, &current);
        assert_eq!(
            rows,
            [
                CLine { removed: true, line: Some(4), address: Some(0x140001024), text: "    uint32_t v1 = g_140004000;".into() },
                CLine { removed: false, line: Some(4), address: Some(0x140001024), text: "    uint32_t v1 = 3;".into() },
            ]
        );
        // A diff that doesn't match the C shown keeps its rows, unnumbered.
        let other = c_rows(&diff[4..6], &current[..2]);
        assert_eq!(other.iter().map(|row| row.line).collect::<Vec<_>>(), [None, None]);
    }

    #[test]
    fn names_for_a_new_set_and_the_copy() {
        assert_eq!(next_name(&[]), "patch-1");
        assert_eq!(next_name(&["patch-1", "no-file"]), "patch-2");
        assert_eq!(copy_name("tool.exe", "no-file"), "tool-no-file.exe");
        assert_eq!(copy_name("tool", "p"), "tool-p");
        assert_eq!(count(1, "change"), "1 change");
        assert_eq!(count(3, "change"), "3 changes");
    }
}
