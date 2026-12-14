//! The return-types layer (`PassSet::RETURN_TYPES`, docs/pseudocode-semantics.md
//! "Return types"): a function whose every caller in the image ignores what
//! it leaves in the return registers is declared `void`.
//!
//! The value an x86-64 function leaves in RAX at a return is often no result
//! at all: the last store's source, a callee's result the function never
//! meant to pass on. Whether it is a result is decided at the callers, not in
//! the body, so the layer reads the callers' own instructions.
//!
//! The evidence is image-wide and observed ([`CallerIndex`]):
//!
//! - every direct call (`call rel32`) to the function's entry, found by
//!   scanning every executable byte of the image; a byte sequence that only
//!   looks like a call adds a call site to check, never removes one;
//! - every direct jump (`jmp`/`jcc` with an 8- or 32-bit displacement) to
//!   the entry: control reaching the entry by a jump returns to whoever
//!   called the jumping code, so each jump must be one of the function's own
//!   instructions (a loop back to its entry or its own tail recursion);
//! - every place that may take the entry's address: a RIP-relative `lea`, a
//!   64-bit immediate (`movabs`), a 32-bit immediate when the image's code
//!   lies below 4 GiB at a fixed address, any 64-bit value of the image's
//!   data segments, a PE relative virtual address in its data (exports,
//!   unwind handlers, exception tables) other than the exception directory's
//!   own function rows, the Control Flow Guard function table, an ELF
//!   relative relocation's addend, and the image's entry point. A function
//!   whose address may be taken has callers the image does not show (a
//!   callback, a virtual method, an export), so it gets no answer.
//!
//! At each call site the instructions after the call are followed on every
//! path (both arms of a branch, direct jumps, at most [`MAX_STEPS`]
//! instructions in all) until each of the registers a result may be returned
//! in (RAX, RDX, XMM0, XMM1, ST0) is overwritten or a call clobbers them. A
//! read of one of them before that is a use of the result; so is anything
//! the walk cannot follow: a return (the caller hands the value on), an
//! indirect jump, an undecodable byte, the end of the code, or the bound.
//! Only a function with at least one call site, no use at any of them and
//! no other way in is answered: its result is unread.
//!
//! Every `void` the layer prints is inferred and listed in the reply's
//! `library_types` metadata with the call sites it rests on (source
//! `callers`). A function the image's own name tables give a documented
//! prototype keeps it.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Mutex;

use iced_x86::{
    Decoder, DecoderOptions, FlowControl, Instruction, InstructionInfoFactory, Mnemonic, OpAccess,
    OpKind, Register,
};
use serde::{Deserialize, Serialize};

use crate::image::Image;
use crate::image::input::CaptureReader;

use super::calls::{Callee, CalleeSource};
use super::hir::{Function, RetLoc, Terminator};
use super::pair_results::{SecondResult, SecondResultView};
use crate::ir::FunctionIr;

/// Executable bytes one index reads.
const MAX_CODE_BYTES: u64 = 256 << 20;
/// Data bytes one index reads.
const MAX_DATA_BYTES: u64 = 512 << 20;
/// ELF relative relocations one index reads; more leave no index.
const MAX_RELOCATIONS: usize = 1 << 24;
/// Rows of a PE Control Flow Guard function table one index reads.
const MAX_GUARD_ROWS: usize = 1 << 22;
/// Call sites one answer checks: a function called from more places gets
/// none.
pub const MAX_CALL_SITES: usize = 64;
/// Jumps to the entry one answer lists.
pub const MAX_JUMPS: usize = 16;
/// Instructions followed after one call site, on all paths together.
pub const MAX_STEPS: usize = 512;
/// Callers followed that hand a result on by returning it
/// (`unread_result_handed_on`).
pub const MAX_HANDED_ON_DEPTH: usize = 4;

/// Why a function's result is unread: the call sites the image holds, every
/// one of which overwrites the result registers before reading them, and the
/// jumps to its entry, which must be the function's own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnreadResult {
    /// The addresses of the `call` instructions, ascending.
    pub calls: Vec<u64>,
    /// The addresses of the jumps to the entry, ascending.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub jumps: Vec<u64>,
    /// Some caller returns while XMM0 or ST0 may still hold what the
    /// function left there (`Outcome::float_handed_on`): the function is
    /// answered only if it never writes those registers itself.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub float_handed_on: bool,
    /// A Cortex-M exception handler: the vector table slot that names the
    /// entry (the image's only reference to it, with no call or jump to
    /// it). An exception or reset enters it, and nothing reads what it
    /// leaves in R0: exception return restores R0 from the stacked frame.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vector: Option<u64>,
    /// The functions that return what the function left in RAX to their
    /// own callers, every one of which overwrites it before reading it
    /// (`CallerIndex::unread_result_handed_on`), ascending. Empty for the
    /// return-types layer's own answer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub handed_on: Vec<u64>,
}

impl UnreadResult {
    /// What the evidence adds when callers hand the result on
    /// (`handed_on`): empty for the return-types layer's own answer, so
    /// its text is unchanged.
    pub fn handed_on_clause(&self) -> String {
        if self.handed_on.is_empty() {
            return String::new();
        }
        let callers: Vec<String> = self
            .handed_on
            .iter()
            .map(|entry| format!("0x{entry:x}"))
            .collect();
        format!(
            ", or returns them from a function whose callers do ({})",
            callers.join(", ")
        )
    }
}

/// The direct calls, direct jumps and possible address references of one
/// x86-64 image, read once from its bytes (see the module documentation).
#[derive(Debug, Default)]
pub struct CallerIndex {
    /// The executable segments' bytes, read again where a walk needs them.
    code: Code,
    /// `(target, return address)` of every `call rel32`, sorted.
    calls: Sites,
    /// `(target, jump address)` of every direct jump, sorted.
    jumps: Sites,
    /// The rows of `jumps` that are `jmp rel32` (opcode 0xe9): the jumps
    /// the call order takes as tail calls.
    tail_jumps: Sites,
    /// Addresses some instruction or datum may take, sorted.
    taken: Vec<u64>,
    /// The Cortex-M exception handlers of a linked ARM32 ELF whose core
    /// runs Thumb only, when the image is one (`Arm32Handlers`).
    arm32: Option<Arm32Handlers>,
    /// The functions the image's unwind table describes, `(start, end)`,
    /// sorted and without the parts a function runs in another's frame:
    /// where a caller that hands a result on starts.
    functions: Vec<(u64, u64)>,
}

/// The executable bytes of a [`CallerIndex`]: held whole, or, for an image
/// read from a paged verified capture, read from the capture again where a
/// walk needs them. An image's code is about one byte in six of a sweep's
/// peak memory (shell32: 6.2 MiB), while the walks after call sites read a
/// few instructions around each.
#[derive(Debug)]
enum Code {
    /// The executable segments' bytes, by start address, ascending.
    Held(Vec<(u64, Vec<u8>)>),
    Paged(PagedCode),
}

impl Default for Code {
    fn default() -> Self {
        Self::Held(Vec::new())
    }
}

/// Bytes a walk decodes one instruction from.
const WINDOW: usize = 16;

/// Executable segments read from a paged verified capture.
#[derive(Debug)]
struct PagedCode {
    /// `(address, length, file offset)` of each executable segment, by
    /// address, ascending; each is read whole from consecutive file bytes.
    segments: Vec<(u64, u64, u64)>,
    reader: CaptureReader,
    /// The capture pages the walks read last.
    pages: Mutex<CodePages>,
}

/// Capture pages a [`PagedCode`] keeps: an eighth of the code's pages,
/// from 8 to 64 (32 to 256 KiB; two in unit tests, so that they replace
/// pages). The walks read around call sites all over the code, but a
/// small image's code is mostly resident in the capture already.
fn code_pages(code_bytes: u64) -> usize {
    if cfg!(test) {
        return 2;
    }
    usize::try_from(code_bytes / CODE_PAGE_BYTES / 8)
        .unwrap_or(usize::MAX)
        .clamp(8, 64)
}
/// Bytes per kept page, the capture's page size.
const CODE_PAGE_BYTES: u64 = 4096;

/// The pages a [`PagedCode`] keeps, by page index, replaced in clock order.
#[derive(Default)]
struct CodePages {
    pages: Vec<(u64, Box<[u8]>, bool)>,
    hand: usize,
    /// The most pages kept ([`code_pages`]).
    capacity: usize,
}

impl std::fmt::Debug for CodePages {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CodePages")
            .field("pages", &self.pages.len())
            .finish_non_exhaustive()
    }
}

impl CodePages {
    /// Copy what the page `page` holds from `within` on into `out`; the
    /// bytes copied, `None` when the page cannot be read.
    fn copy(
        &mut self,
        reader: &CaptureReader,
        page: u64,
        within: usize,
        out: &mut [u8],
    ) -> Option<usize> {
        let slot = match self.pages.iter().position(|(index, ..)| *index == page) {
            Some(slot) => slot,
            None => {
                let start = page.checked_mul(CODE_PAGE_BYTES)?;
                let size = reader.len().checked_sub(start)?.min(CODE_PAGE_BYTES) as usize;
                let mut bytes = vec![0u8; size].into_boxed_slice();
                reader.read_exact_at_unkept(start, &mut bytes).ok()?;
                if self.pages.len() < self.capacity.max(1) {
                    self.pages.push((page, bytes, true));
                    self.pages.len() - 1
                } else {
                    loop {
                        let hand = self.hand;
                        self.hand = (hand + 1) % self.pages.len();
                        let used = &mut self.pages[hand].2;
                        if *used {
                            *used = false;
                        } else {
                            self.pages[hand] = (page, bytes, true);
                            break hand;
                        }
                    }
                }
            }
        };
        let (_, bytes, used) = &mut self.pages[slot];
        *used = true;
        let take = bytes.len().checked_sub(within)?.min(out.len());
        out[..take].copy_from_slice(&bytes[within..within + take]);
        Some(take)
    }
}

impl Code {
    /// The segment whose start is the nearest at or below `address`: its
    /// start and length.
    fn segment(&self, address: u64) -> Option<(u64, u64)> {
        match self {
            Self::Held(code) => {
                let at = code.partition_point(|(start, _)| *start <= address);
                let (start, bytes) = code.get(at.checked_sub(1)?)?;
                Some((*start, bytes.len() as u64))
            }
            Self::Paged(paged) => {
                let at = paged
                    .segments
                    .partition_point(|(start, ..)| *start <= address);
                let &(start, length, _) = paged.segments.get(at.checked_sub(1)?)?;
                Some((start, length))
            }
        }
    }

    /// Whether `address` lies in that segment or at its end.
    fn contains(&self, address: u64) -> bool {
        self.segment(address)
            .is_some_and(|(start, length)| address - start <= length)
    }

    /// The first [`WINDOW`] bytes from `address` on, fewer at the end of
    /// its segment; `None` outside the code, or when the capture cannot be
    /// read (the capture is then marked as failed).
    fn window(&self, address: u64) -> Option<([u8; WINDOW], usize)> {
        let mut window = [0u8; WINDOW];
        match self {
            Self::Held(code) => {
                let at = code.partition_point(|(start, _)| *start <= address);
                let (start, bytes) = code.get(at.checked_sub(1)?)?;
                let bytes = bytes.get(usize::try_from(address - start).ok()?..)?;
                let length = bytes.len().min(WINDOW);
                window[..length].copy_from_slice(&bytes[..length]);
                Some((window, length))
            }
            Self::Paged(paged) => {
                let at = paged
                    .segments
                    .partition_point(|(start, ..)| *start <= address);
                let &(start, length, file_offset) = paged.segments.get(at.checked_sub(1)?)?;
                let offset = address - start;
                let wanted = length.checked_sub(offset)?.min(WINDOW as u64) as usize;
                let mut file = file_offset.checked_add(offset)?;
                let mut pages = paged
                    .pages
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                let mut filled = 0;
                while filled < wanted {
                    let copied = pages.copy(
                        &paged.reader,
                        file / CODE_PAGE_BYTES,
                        (file % CODE_PAGE_BYTES) as usize,
                        &mut window[filled..wanted],
                    )?;
                    if copied == 0 {
                        return None;
                    }
                    filled += copied;
                    file += copied as u64;
                }
                Some((window, wanted))
            }
        }
    }
}

/// The exception handlers of a Cortex-M ELF that only their vector names:
/// `(entry, slot)` of each vector table word (bit 0 set, an executable
/// address) whose entry no direct branch or call of the code reaches and
/// no other word of the image holds. The table is the one the core reads
/// at reset: the start of the first executable segment, as
/// `Image::arm32_elf_core_mode` reads it.
#[derive(Debug, Default)]
struct Arm32Handlers {
    handlers: Vec<(u64, u64)>,
}

/// Vectors one table holds at most: 16 system exceptions and 496
/// interrupts (ARMv7-M).
const MAX_VECTORS: usize = 512;

fn arm32_handlers(image: &Image) -> Option<Arm32Handlers> {
    let segment = image
        .info
        .segments
        .iter()
        .filter(|segment| segment.executable && segment.file_size >= 8)
        .min_by_key(|segment| segment.address)?;
    image.arm32_elf_core_mode(segment.address)?;
    let table = image.read_code(segment.address, 4 * MAX_VECTORS).ok()?;
    let words = |bytes: &[u8]| -> Vec<u32> {
        bytes
            .chunks_exact(4)
            .map(|word| u32::from_le_bytes(word.try_into().expect("four bytes")))
            .collect()
    };
    let mut vectors: Vec<(u64, u64)> = Vec::new();
    for (index, word) in words(&table).into_iter().enumerate().skip(1) {
        let entry = u64::from(word & !1);
        if word == 0 {
            continue;
        }
        if word & 1 == 0 || image.arm32_elf_core_mode(entry).is_none() {
            break;
        }
        vectors.push((entry, segment.address + 4 * index as u64));
    }
    if vectors.is_empty() {
        return None;
    }
    let table_end = vectors
        .last()
        .map_or(segment.address, |&(_, slot)| slot + 4);
    // Every direct branch and call target, and every word that may name a
    // handler outside the table.
    let mut reached: Vec<u64> = Vec::new();
    let mut code_bytes = 0u64;
    for (index, segment) in image.info.segments.iter().enumerate() {
        let backed = segment.file_size.min(segment.memory_size);
        if backed == 0 {
            continue;
        }
        code_bytes = code_bytes.checked_add(backed)?;
        if code_bytes > MAX_CODE_BYTES {
            return None;
        }
        let mut bytes = Vec::with_capacity(backed as usize);
        while (bytes.len() as u64) < backed {
            let want = (backed - bytes.len() as u64).min(64 * 1024) as usize;
            let chunk = if segment.executable {
                image
                    .read_code(segment.address + bytes.len() as u64, want)
                    .ok()?
            } else {
                image
                    .read_data_chunk(index, bytes.len() as u64, want)
                    .ok()?
            };
            if chunk.is_empty() {
                break;
            }
            bytes.extend_from_slice(&chunk);
        }
        for (offset, word) in bytes.chunks_exact(4).enumerate() {
            let at = segment.address + 4 * offset as u64;
            if (segment.address..table_end).contains(&at) && at >= segment.address + 4 {
                continue;
            }
            let word = u32::from_le_bytes(word.try_into().expect("four bytes"));
            if word & 1 == 1 {
                reached.push(u64::from(word & !1));
            }
        }
        if segment.executable {
            for offset in (0..bytes.len().saturating_sub(1)).step_by(2) {
                let address = segment.address + offset as u64;
                let rest = &bytes[offset..bytes.len().min(offset + 4)];
                let first = u16::from_le_bytes([rest[0], rest[1]]);
                if !matches!(first, 0xd000..=0xe7ff) && first & 0xf800 != 0xf000 {
                    continue;
                }
                let decoded = crate::arm32::decode_with_profile(
                    crate::arm32::ArmMode::Thumb,
                    rest,
                    address,
                    crate::arm32::DecodeProfile::Parallel,
                );
                if let Some(target) = decoded.direct_target(address) {
                    reached.push(target);
                }
            }
        }
    }
    reached.sort_unstable();
    reached.dedup();
    let mut handlers: Vec<(u64, u64)> = vectors
        .into_iter()
        .filter(|(entry, _)| reached.binary_search(entry).is_err())
        .collect();
    handlers.sort_unstable();
    // A handler two vectors name is still only a handler: keep its first.
    handlers.dedup_by_key(|(entry, _)| *entry);
    Some(Arm32Handlers { handlers })
}

/// The `(target, address)` rows of the calls or the jumps of a
/// [`CallerIndex`], sorted. Both addresses of a row lie in the image's code
/// (a call's return address may be the end of its segment), so where the
/// code spans less than 4 GiB a row is kept as two 32-bit offsets from its
/// lowest address: an image holds about one jump row for every 13 to 20
/// bytes of code, most of them bytes that only look like a short jump.
#[derive(Debug)]
enum Sites {
    Narrow { base: u64, rows: Vec<(u32, u32)> },
    Wide(Vec<(u64, u64)>),
}

impl Default for Sites {
    fn default() -> Self {
        Self::Wide(Vec::new())
    }
}

impl Sites {
    /// Empty rows for code from `lowest` up to `highest`.
    fn for_code(lowest: u64, highest: u64) -> Self {
        if highest
            .checked_sub(lowest)
            .is_some_and(|span| span <= u64::from(u32::MAX))
        {
            Self::Narrow {
                base: lowest,
                rows: Vec::new(),
            }
        } else {
            Self::Wide(Vec::new())
        }
    }

    fn push(&mut self, target: u64, address: u64) {
        if let Self::Narrow { base, rows } = self {
            let offset = |value: u64| u32::try_from(value.checked_sub(*base)?).ok();
            if let (Some(target), Some(address)) = (offset(target), offset(address)) {
                rows.push((target, address));
                return;
            }
            // A row outside the code it was made for (a wrapped address):
            // every row is kept whole from here on.
            let base = *base;
            *self = Self::Wide(
                rows.iter()
                    .map(|&(target, address)| (base + u64::from(target), base + u64::from(address)))
                    .collect(),
            );
        }
        if let Self::Wide(rows) = self {
            rows.push((target, address));
        }
    }

    /// Sort the rows, and give back what their growth left unused.
    fn finish(&mut self) {
        match self {
            Self::Narrow { rows, .. } => {
                rows.sort_unstable();
                rows.shrink_to_fit();
            }
            Self::Wide(rows) => {
                rows.sort_unstable();
                rows.shrink_to_fit();
            }
        }
    }

    fn all(&self) -> Rows<'_> {
        match self {
            Self::Narrow { base, rows } => Rows::Narrow(*base, rows),
            Self::Wide(rows) => Rows::Wide(rows),
        }
    }

    /// The rows whose target is `entry`.
    fn targeting(&self, entry: u64) -> Rows<'_> {
        match self {
            Self::Narrow { base, rows } => {
                let Some(entry) = entry
                    .checked_sub(*base)
                    .and_then(|offset| u32::try_from(offset).ok())
                else {
                    return Rows::Narrow(*base, &[]);
                };
                let from = rows.partition_point(|&(target, _)| target < entry);
                let to = rows.partition_point(|&(target, _)| target <= entry);
                Rows::Narrow(*base, &rows[from..to])
            }
            Self::Wide(rows) => Rows::Wide(targeted(rows, entry)),
        }
    }
}

/// Some rows of [`Sites`].
#[derive(Clone, Copy)]
enum Rows<'a> {
    Narrow(u64, &'a [(u32, u32)]),
    Wide(&'a [(u64, u64)]),
}

impl<'a> Rows<'a> {
    fn len(self) -> usize {
        match self {
            Self::Narrow(_, rows) => rows.len(),
            Self::Wide(rows) => rows.len(),
        }
    }

    fn is_empty(self) -> bool {
        self.len() == 0
    }

    /// `(target, address)` of each row, in order.
    fn iter(self) -> impl Iterator<Item = (u64, u64)> + 'a {
        let (narrow, wide) = match self {
            Self::Narrow(base, rows) => (Some((base, rows)), None),
            Self::Wide(rows) => (None, Some(rows)),
        };
        narrow
            .into_iter()
            .flat_map(|(base, rows)| {
                rows.iter().map(move |&(target, address)| {
                    (base + u64::from(target), base + u64::from(address))
                })
            })
            .chain(wide.into_iter().flatten().copied())
    }
}

/// What the direct calls and jumps of an image say of the order in which a
/// sweep analyzes its candidates: a rank under which a function comes after
/// the functions it calls or jumps to (but along a cycle), the candidates
/// that call or jump to each, and which candidates the sweep has started.
/// A call or jump belongs to the candidate with the nearest entry at or
/// below it. Only the order of analysis reads it, never a result.
#[derive(Debug, Default)]
pub struct CallOrder {
    /// By candidate index: the order in which a depth-first walk of the
    /// calls, from the candidates in index order, finishes them.
    ranks: Vec<u32>,
    /// The callers of each candidate, as a compressed list: those of the
    /// candidate at `index` are `callers[first_caller[index]..first_caller[index + 1]]`.
    callers: Callers,
    first_caller: Vec<u32>,
    /// By candidate index: whether the sweep has started it.
    started: Vec<std::sync::atomic::AtomicBool>,
}

/// The candidate indices in the reverse call graph. Bounds in
/// `CallOrder::first_caller` still count edges and may need 32 bits.
#[derive(Debug)]
enum Callers {
    Narrow(Vec<u16>),
    Wide(Vec<u32>),
}

impl Default for Callers {
    fn default() -> Self {
        Self::Narrow(Vec::new())
    }
}

impl Callers {
    fn new(candidates: usize, edges: usize) -> Self {
        if candidates.saturating_sub(1) <= usize::from(u16::MAX) {
            Self::Narrow(vec![0; edges])
        } else {
            Self::Wide(vec![0; edges])
        }
    }

    fn set(&mut self, position: usize, caller: u32) {
        match self {
            Self::Narrow(rows) => rows[position] = caller as u16,
            Self::Wide(rows) => rows[position] = caller,
        }
    }

    fn any(&self, range: Range<usize>, mut predicate: impl FnMut(usize) -> bool) -> bool {
        match self {
            Self::Narrow(rows) => rows[range].iter().any(|&row| predicate(usize::from(row))),
            Self::Wide(rows) => rows[range].iter().any(|&row| predicate(row as usize)),
        }
    }
}

/// `(target, call address)` of `call rel32` instructions given as `(target,
/// return address)`.
fn call_sites(calls: impl Iterator<Item = (u64, u64)>) -> impl Iterator<Item = (u64, u64)> {
    calls.filter_map(|(target, next)| Some((target, next.checked_sub(5)?)))
}

impl CallOrder {
    /// `calls` are `(target, return address)` of `call rel32` instructions,
    /// `jumps` `(target, jump address)` of direct jumps taken as tail calls.
    pub fn new(entries: &[u64], calls: &[(u64, u64)], jumps: &[(u64, u64)]) -> Self {
        Self::from_sites(
            entries,
            call_sites(calls.iter().copied()).chain(jumps.iter().copied()),
        )
    }

    /// [`CallOrder::new`], from `(target, instruction address)` of each call
    /// and jump, with 32-bit indexes and no copy of the sites: it is made
    /// while the image's caller index is held.
    fn from_sites(entries: &[u64], sites: impl Iterator<Item = (u64, u64)>) -> Self {
        Self::try_from_sites(entries, |add| {
            for (target, site) in sites {
                add(target, site);
            }
            Some(())
        })
        .expect("sites from an existing index are always available")
    }

    /// The call order of an AArch64 ELF or Mach-O sweep. Stream executable
    /// bytes directly into edges between candidates, discarding other targets.
    #[cold]
    pub(crate) fn for_aarch64_image(image: &Image, entries: &[u64]) -> Option<Self> {
        if image.info.architecture != "aarch64"
            || !matches!(image.info.format.as_str(), "elf" | "macho")
        {
            return None;
        }
        Self::from_aarch64_code(entries, &CallerIndex::whole_code(image), |at, buffer| {
            image.read_code_into(at, buffer).ok().map(<[u8]>::len)
        })
    }

    /// Scan word-aligned `bl` and `b` instructions. A failed or incomplete
    /// read leaves the sweep without an order.
    fn from_aarch64_code(
        entries: &[u64],
        whole: &[Range<u64>],
        mut read: impl FnMut(u64, &mut [u8]) -> Option<usize>,
    ) -> Option<Self> {
        if whole.is_empty() {
            return None;
        }
        let code_bytes = whole
            .iter()
            .try_fold(0_u64, |sum, range| sum.checked_add(range.end - range.start))?;
        if code_bytes > MAX_CODE_BYTES {
            return None;
        }
        Self::try_from_sites(entries, |add| {
            let mut buffer = vec![0u8; 64 * 1024];
            for range in whole {
                let mut at = range.start.checked_add(3)? & !3;
                while range.end.saturating_sub(at) >= 4 {
                    let want = ((range.end - at) & !3).min(buffer.len() as u64) as usize;
                    let got = read(at, &mut buffer[..want])?.min(want);
                    let words = buffer[..got].chunks_exact(4);
                    let count = words.len();
                    if count == 0 {
                        return None;
                    }
                    for (index, word) in words.enumerate() {
                        let word = u32::from_le_bytes([word[0], word[1], word[2], word[3]]);
                        if !matches!(word & 0xfc00_0000, 0x9400_0000 | 0x1400_0000) {
                            continue;
                        }
                        let address = at + 4 * index as u64;
                        // imm26 is sign-extended and expressed in words.
                        let offset = (i64::from((word << 6) as i32) >> 6) * 4;
                        let target = address.wrapping_add_signed(offset);
                        if whole.iter().any(|range| range.contains(&target)) {
                            add(target, address);
                        }
                    }
                    at += 4 * count as u64;
                }
            }
            Some(())
        })
    }

    fn try_from_sites(
        entries: &[u64],
        visit: impl FnOnce(&mut dyn FnMut(u64, u64)) -> Option<()>,
    ) -> Option<Self> {
        // A sweep has far fewer candidates; past this, the rest rank last.
        let count = entries.len().min(u32::MAX as usize - 1);
        let entries = &entries[..count];
        // An already sorted plan with unique entries can use positions as
        // candidate indices. Preserve the old tie ordering for duplicates.
        let by_entry = (!entries.is_sorted_by(|left, right| left < right)).then(|| {
            let mut rows: Vec<(u64, u32)> = entries.iter().copied().zip(0u32..).collect();
            rows.sort_unstable();
            rows
        });
        let exact = |address: u64| match &by_entry {
            Some(rows) => rows
                .binary_search_by_key(&address, |&(entry, _)| entry)
                .ok()
                .map(|position| rows[position].1),
            None => entries
                .binary_search(&address)
                .ok()
                .map(|position| position as u32),
        };
        let owner = |address: u64| match &by_entry {
            Some(rows) => rows
                .partition_point(|&(entry, _)| entry <= address)
                .checked_sub(1)
                .map(|position| rows[position].1),
            None => entries
                .partition_point(|&entry| entry <= address)
                .checked_sub(1)
                .map(|position| position as u32),
        };
        let mut edges: Vec<(u32, u32)> = Vec::new();
        visit(&mut |target, site| {
            if let Some(callee) = exact(target)
                && let Some(caller) = owner(site)
                && caller != callee
            {
                edges.push((caller, callee));
            }
        })?;
        drop(by_entry);
        edges.sort_unstable();
        edges.dedup();
        // An index reads at most `MAX_CODE_BYTES` of code: far fewer edges.
        edges.truncate(u32::MAX as usize);
        let mut offsets = vec![0u32; count + 1];
        Self::edge_offsets(&mut offsets, edges.iter().map(|&(caller, _)| caller));
        let ranks = Self::rank_edges(&offsets, &edges);

        // Reuse the forward offsets to build the reverse caller list.
        offsets.fill(0);
        Self::edge_offsets(&mut offsets, edges.iter().map(|&(_, callee)| callee));
        let mut callers = Callers::new(count, edges.len());
        for (caller, callee) in edges {
            let next = &mut offsets[callee as usize];
            callers.set(*next as usize, caller);
            *next += 1;
        }
        // Inserting advanced each start to its end. Shift the ends to
        // recover the starts, with the sentinel still at the edge count.
        offsets.copy_within(..count, 1);
        offsets[0] = 0;
        Some(Self {
            ranks,
            callers,
            first_caller: offsets,
            started: (0..count)
                .map(|_| std::sync::atomic::AtomicBool::new(false))
                .collect(),
        })
    }

    fn edge_offsets(offsets: &mut [u32], keys: impl Iterator<Item = u32>) {
        for key in keys {
            offsets[key as usize + 1] += 1;
        }
        let mut end = 0;
        for offset in offsets {
            end += *offset;
            *offset = end;
        }
    }

    fn rank_edges(first: &[u32], edges: &[(u32, u32)]) -> Vec<u32> {
        let index = |value: u32| value as usize;
        let count = first.len() - 1;
        let mut ranks = vec![u32::MAX; count];
        let mut visited = vec![false; count];
        let mut next_rank = 0u32;
        let mut stack: Vec<(u32, u32)> = Vec::new();
        for (root, start) in (0u32..).zip(&first[..count]) {
            if visited[index(root)] {
                continue;
            }
            visited[index(root)] = true;
            stack.push((root, *start));
            while let Some((node, edge)) = stack.last_mut() {
                let node = index(*node);
                if *edge < first[node + 1] {
                    let callee = edges[index(*edge)].1;
                    *edge += 1;
                    if !visited[index(callee)] {
                        visited[index(callee)] = true;
                        stack.push((callee, first[index(callee)]));
                    }
                } else {
                    ranks[node] = next_rank;
                    next_rank = next_rank.saturating_add(1);
                    stack.pop();
                }
            }
        }
        ranks
    }

    /// The rank of the candidate at `index`: lower ranks first.
    pub fn rank(&self, index: usize) -> u32 {
        self.ranks.get(index).copied().unwrap_or(u32::MAX)
    }

    /// Record that the sweep has started the candidate at `index`.
    pub fn start(&self, index: usize) {
        if let Some(started) = self.started.get(index) {
            started.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Whether the candidate at `index` has a caller and every one of them
    /// has been started: no caller the sweep analyzes later asks for it.
    pub fn callers_started(&self, index: usize) -> bool {
        let (Some(&from), Some(&to)) = (
            self.first_caller.get(index),
            self.first_caller.get(index + 1),
        ) else {
            return false;
        };
        from < to && !self.awaits_caller(index)
    }

    /// Whether a candidate that calls the candidate at `index` has not been
    /// started yet: one the sweep may analyze after it.
    pub fn awaits_caller(&self, index: usize) -> bool {
        let (Some(&from), Some(&to)) = (
            self.first_caller.get(index),
            self.first_caller.get(index + 1),
        ) else {
            return false;
        };
        self.callers.any(from as usize..to as usize, |caller| {
            self.started
                .get(caller)
                .is_none_or(|started| !started.load(std::sync::atomic::Ordering::Relaxed))
        })
    }
}

/// The facts of a PE32+ image the index needs: its base, and the exception
/// directory, whose rows name every function without taking its address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeLayout {
    pub image_base: u64,
    pub exception_directory: Option<Range<u64>>,
}

impl CallerIndex {
    /// The index of an x86-64 PE or ELF image; `None` for any other image,
    /// or when a bound is reached or a read fails (no answer is then
    /// better than one that missed a caller).
    pub fn build(image: &Image) -> Option<Self> {
        if image.info.architecture == "arm" && image.info.format == "elf" {
            return Some(Self {
                arm32: Some(arm32_handlers(image)?),
                ..Self::default()
            });
        }
        if image.info.architecture != "x86_64" {
            return None;
        }
        let pe = match image.info.format.as_str() {
            "pe" => Some(image.pe64_layout()?),
            "elf" => None,
            _ => return None,
        };
        if let Some(reader) = image.code_capture()
            && let Some(built) = Self::build_paged(image, pe.as_ref(), reader)
        {
            let (index, taken) = built?;
            return Self::finish_build(image, pe.as_ref(), index, taken);
        }
        let (index, taken) = Self::build_held(image, pe.as_ref())?;
        Self::finish_build(image, pe.as_ref(), index, taken)
    }

    /// The lowest mapped address of `image`.
    fn lowest_address(image: &Image) -> u64 {
        image
            .info
            .segments
            .iter()
            .filter(|segment| segment.memory_size != 0)
            .map(|segment| segment.address)
            .min()
            .unwrap_or(0)
    }

    /// The executable segments' extents, as far as their bytes are backed.
    fn whole_code(image: &Image) -> Vec<Range<u64>> {
        image
            .info
            .segments
            .iter()
            .filter(|segment| segment.executable)
            .filter_map(|segment| {
                let backed = segment.file_size.min(segment.memory_size);
                (backed != 0).then(|| segment.address..segment.address.saturating_add(backed))
            })
            .collect()
    }

    /// [`build`](Self::build) of an image read from a paged verified
    /// capture: each executable segment is scanned in the pieces it is read
    /// in and only its place in the capture is kept (see [`Code`]). `None`
    /// when the code cannot be read that way: a segment reads short, or not
    /// from consecutive bytes of the capture; the index is then built with
    /// the code held whole. `Some(None)` where `build` gives no index.
    fn build_paged(
        image: &Image,
        pe: Option<&PeLayout>,
        reader: CaptureReader,
    ) -> Option<Option<(Self, Vec<u64>)>> {
        let whole = Self::whole_code(image);
        if whole.is_empty() {
            return None;
        }
        let in_whole = |address: u64| whole.iter().any(|range| range.contains(&address));
        let mut scan = CodeScan::new(whole.clone(), Self::lowest_address(image));
        let mut segments = Vec::new();
        let mut taken = Vec::new();
        let (mut code_bytes, mut data_bytes) = (0u64, 0u64);
        let mut pending: Vec<u8> = Vec::new();
        for (index, segment) in image.info.segments.iter().enumerate() {
            let backed = segment.file_size.min(segment.memory_size);
            if backed == 0 {
                continue;
            }
            if segment.executable {
                let Some(total) = code_bytes.checked_add(backed) else {
                    return Some(None);
                };
                code_bytes = total;
                if code_bytes > MAX_CODE_BYTES {
                    return Some(None);
                }
                pending.clear();
                let mut first_offset = None;
                let mut read = 0u64;
                // The address of `pending[0]`.
                let mut at = segment.address;
                while read < backed {
                    let Some(address) = segment.address.checked_add(read) else {
                        return Some(None);
                    };
                    let want = (backed - read).min(64 * 1024) as usize;
                    let Ok(chunk) = image.read_code_evidence(address, want) else {
                        return Some(None);
                    };
                    if chunk.bytes.is_empty() || chunk.source_index != 0 {
                        return None;
                    }
                    let first = *first_offset.get_or_insert(chunk.file_offset);
                    if first.checked_add(read) != Some(chunk.file_offset) {
                        return None;
                    }
                    read += chunk.bytes.len() as u64;
                    scan.stream(&mut pending, &mut at, &chunk.bytes, read >= backed);
                }
                if read != backed {
                    return None;
                }
                segments.push((segment.address, backed, first_offset?));
            } else if segment.readable {
                let Some(total) = data_bytes.checked_add(backed) else {
                    return Some(None);
                };
                data_bytes = total;
                if data_bytes > MAX_DATA_BYTES {
                    return Some(None);
                }
                if scan_data_segment(image, index, pe, &in_whole, &mut taken).is_none() {
                    return Some(None);
                }
            }
        }
        drop(pending);
        segments.sort_by_key(|&(start, ..)| start);
        let code = Code::Paged(PagedCode {
            segments,
            reader,
            pages: Mutex::new(CodePages {
                capacity: code_pages(code_bytes),
                ..CodePages::default()
            }),
        });
        Some(Some((scan.into_index(code), taken)))
    }

    /// [`build`](Self::build) with the executable bytes held whole: the
    /// index and the addresses the data segments may take.
    fn build_held(image: &Image, pe: Option<&PeLayout>) -> Option<(Self, Vec<u64>)> {
        // The data segments are scanned as they are read, against the
        // executable segments' extents, and not kept: an image's data is
        // often larger than its code. The extents are those of the segments
        // read whole; should one be read short, the data is scanned again
        // against what was read.
        let whole = Self::whole_code(image);
        let in_whole = |address: u64| whole.iter().any(|range| range.contains(&address));
        let mut code: Vec<(u64, Vec<u8>)> = Vec::new();
        let mut read_whole = true;
        let mut taken = Vec::new();
        let (mut code_bytes, mut data_bytes) = (0u64, 0u64);
        for (index, segment) in image.info.segments.iter().enumerate() {
            let backed = segment.file_size.min(segment.memory_size);
            if backed == 0 {
                continue;
            }
            if segment.executable {
                code_bytes = code_bytes.checked_add(backed)?;
                if code_bytes > MAX_CODE_BYTES {
                    return None;
                }
                let mut bytes = Vec::with_capacity(backed as usize);
                while (bytes.len() as u64) < backed {
                    let at = segment.address.checked_add(bytes.len() as u64)?;
                    let want = (backed - bytes.len() as u64).min(64 * 1024) as usize;
                    let chunk = image.read_code(at, want).ok()?;
                    if chunk.is_empty() {
                        break;
                    }
                    bytes.extend_from_slice(&chunk);
                }
                read_whole &= bytes.len() as u64 == backed;
                code.push((segment.address, bytes));
            } else if segment.readable {
                data_bytes = data_bytes.checked_add(backed)?;
                if data_bytes > MAX_DATA_BYTES {
                    return None;
                }
                scan_data_segment(image, index, pe, &in_whole, &mut taken)?;
            }
        }
        if code.is_empty() {
            return None;
        }
        code.sort_by_key(|(start, _)| *start);
        if !read_whole {
            let ranges = code_ranges(&code);
            let executable = |address: u64| ranges.iter().any(|range| range.contains(&address));
            taken.clear();
            for (index, segment) in image.info.segments.iter().enumerate() {
                if !segment.executable
                    && segment.readable
                    && segment.file_size.min(segment.memory_size) != 0
                {
                    scan_data_segment(image, index, pe, &executable, &mut taken)?;
                }
            }
        }
        Some((Self::scan_code(code, Self::lowest_address(image)), taken))
    }

    /// The rest of [`build`](Self::build), once the code and data are
    /// scanned: the image's other address evidence and its functions.
    fn finish_build(
        image: &Image,
        pe: Option<&PeLayout>,
        mut index: Self,
        mut taken: Vec<u64>,
    ) -> Option<Self> {
        index.taken.append(&mut taken);
        drop(taken);
        if let Some(entry) = image.info.entry {
            index.taken.push(entry);
        }
        if pe.is_some() {
            let (rows, more) = image.pe_guard_cf_functions(MAX_GUARD_ROWS).ok()?;
            if more {
                return None;
            }
            index
                .taken
                .extend(rows.into_iter().map(|(address, _)| address));
        } else {
            let (relocations, more) = image.elf_relative_relocations(MAX_RELOCATIONS).ok()?;
            if more {
                return None;
            }
            index
                .taken
                .extend(relocations.into_iter().map(|(_, addend)| addend));
        }
        index.taken.sort_unstable();
        index.taken.dedup();
        index.taken.shrink_to_fit();
        if pe.is_none() {
            let facts = image.unwind_facts();
            index.set_functions(
                facts
                    .ranges
                    .iter()
                    .filter(|(start, _)| !facts.fragments.contains_key(start))
                    .map(|(&start, &end)| (start, end))
                    .collect(),
            );
        }
        Some(index)
    }

    /// The functions of the image, `(start, end)`, as its unwind table
    /// describes them; overlapping rows leave none.
    pub fn set_functions(&mut self, mut functions: Vec<(u64, u64)>) {
        functions.sort_unstable();
        let overlapping = functions
            .windows(2)
            .any(|pair| pair[1].0 < pair[0].1 || pair[0].1 <= pair[0].0);
        self.functions = if overlapping { Vec::new() } else { functions };
    }

    /// The start of the function whose range holds `address`.
    fn function_of(&self, address: u64) -> Option<u64> {
        let at = self
            .functions
            .partition_point(|(start, _)| *start <= address);
        let (start, end) = *self.functions.get(at.checked_sub(1)?)?;
        (address < end).then_some(start)
    }

    /// The index of the given executable and data bytes (see
    /// [`build`](Self::build)); `lowest` is the lowest mapped address.
    pub fn scan(
        code: Vec<(u64, Vec<u8>)>,
        data: &[(u64, Vec<u8>)],
        pe: Option<&PeLayout>,
        lowest: u64,
    ) -> Self {
        let ranges = code_ranges(&code);
        let executable = |address: u64| ranges.iter().any(|range| range.contains(&address));
        let mut index = Self::scan_code(code, lowest);
        for (start, bytes) in data {
            let mut words = DataWords::new(*start, pe);
            words.feed(bytes, &executable, &mut index.taken);
            words.finish(&executable, &mut index.taken);
        }
        index.taken.sort_unstable();
        index.taken.dedup();
        index
    }

    /// The calls, jumps and addresses taken of the executable bytes `code`
    /// (see [`scan`](Self::scan)); the addresses are not sorted yet.
    fn scan_code(code: Vec<(u64, Vec<u8>)>, lowest: u64) -> Self {
        let mut scan = CodeScan::new(code_ranges(&code), lowest);
        for (start, bytes) in &code {
            scan.piece(bytes, *start, bytes.len());
        }
        scan.into_index(Code::Held(code))
    }

    /// The order of the functions at `entries` (a sweep's candidates, by
    /// index) that this index's direct calls and `jmp rel32` tail jumps give
    /// (see [`CallOrder`]). Conditional and short jumps are left out: the
    /// ones that reach another candidate mostly enter a function's cold
    /// part, whose callers' texts read no signature of it.
    pub fn call_order(&self, entries: &[u64]) -> CallOrder {
        CallOrder::from_sites(
            entries,
            call_sites(self.calls.all().iter()).chain(self.tail_jumps.all().iter()),
        )
    }

    /// Whether some direct call or jump of the image's bytes may reach
    /// `entry`.
    pub fn is_direct_target(&self, entry: u64) -> bool {
        !self.calls.targeting(entry).is_empty() || !self.jumps.targeting(entry).is_empty()
    }

    /// Whether the entry's result is unread (see the module documentation):
    /// the call sites and the jumps to the entry when it is, `None` when it
    /// may be read or the evidence does not say.
    pub fn unread_result(&self, entry: u64) -> Option<UnreadResult> {
        if let Some(arm32) = &self.arm32 {
            let at = arm32
                .handlers
                .binary_search_by_key(&entry, |&(handler, _)| handler)
                .ok()?;
            return Some(UnreadResult {
                calls: Vec::new(),
                jumps: Vec::new(),
                float_handed_on: false,
                vector: Some(arm32.handlers[at].1),
                handed_on: Vec::new(),
            });
        }
        if self.taken.binary_search(&entry).is_ok() {
            return None;
        }
        let sites = self.calls.targeting(entry);
        if sites.is_empty() || sites.len() > MAX_CALL_SITES {
            return None;
        }
        let jumps = self.jumps.targeting(entry);
        if jumps.len() > MAX_JUMPS {
            return None;
        }
        let mut calls = Vec::with_capacity(sites.len());
        let mut float_handed_on = false;
        for (_, next) in sites.iter() {
            float_handed_on |= self.after_call(next)?.float_handed_on;
            calls.push(next - 5);
        }
        calls.sort_unstable();
        calls.dedup();
        let mut jumps: Vec<u64> = jumps.iter().map(|(_, jump)| jump).collect();
        jumps.sort_unstable();
        jumps.dedup();
        Some(UnreadResult {
            calls,
            jumps,
            float_handed_on,
            vector: None,
            handed_on: Vec::new(),
        })
    }

    /// As `unread_result`, where a caller that returns while RAX still
    /// holds the result hands it on to its own callers: the result is
    /// unread when that caller's is, by the same rule, at most
    /// `MAX_HANDED_ON_DEPTH` callers up and never through a caller already
    /// asked about. The caller is the function the unwind table says the
    /// call site and each such return lie in; without the table, or with a
    /// return outside that function, the result counts as read.
    pub fn unread_result_handed_on(&self, entry: u64) -> Option<UnreadResult> {
        let mut asking = Vec::new();
        self.unread_handed_on(entry, &mut asking)
    }

    fn unread_handed_on(&self, entry: u64, asking: &mut Vec<u64>) -> Option<UnreadResult> {
        if asking.len() > MAX_HANDED_ON_DEPTH || asking.contains(&entry) {
            return None;
        }
        if self.taken.binary_search(&entry).is_ok() {
            return None;
        }
        let sites = self.calls.targeting(entry);
        if sites.is_empty() || sites.len() > MAX_CALL_SITES {
            return None;
        }
        let jumps = self.jumps.targeting(entry);
        if jumps.len() > MAX_JUMPS {
            return None;
        }
        let mut calls = Vec::with_capacity(sites.len());
        let mut handed_on = Vec::new();
        let mut float_handed_on = false;
        for (_, next) in sites.iter() {
            let call = next - 5;
            let mut factory = InstructionInfoFactory::new();
            let mut callees = HashMap::new();
            let mut returns = Vec::new();
            let outcome = self.walk_handing_on(next, &mut factory, &mut callees, &mut returns)?;
            float_handed_on |= outcome.float_handed_on;
            if !returns.is_empty() {
                let caller = self.function_of(call)?;
                if returns
                    .iter()
                    .any(|&at| self.function_of(at) != Some(caller))
                {
                    return None;
                }
                asking.push(entry);
                let above = self.unread_handed_on(caller, asking);
                asking.pop();
                let above = above?;
                float_handed_on |= above.float_handed_on;
                handed_on.push(caller);
            }
            calls.push(call);
        }
        calls.sort_unstable();
        calls.dedup();
        handed_on.sort_unstable();
        handed_on.dedup();
        let mut jumps: Vec<u64> = jumps.iter().map(|(_, jump)| jump).collect();
        jumps.sort_unstable();
        jumps.dedup();
        Some(UnreadResult {
            calls,
            jumps,
            float_handed_on,
            handed_on,
            vector: None,
        })
    }

    /// What the callers do with RDX, the second integer return register,
    /// after a call of the entry (the pair-results layer, see
    /// `pair_results`): [`SecondResult::Read`] when the code after some
    /// call site reads it before writing it on some path;
    /// [`SecondResult::Unread`] when every call site overwrites it on every
    /// path, and nothing else may reach the entry (the address and jump
    /// evidence of [`unread_result`](Self::unread_result)); or
    /// [`SecondResult::Forwarded`] for known callers that can return it
    /// untouched (visible only under the call-boundaries layer).
    pub fn second_result(&self, entry: u64) -> Option<SecondResult> {
        let sites = self.calls.targeting(entry);
        if sites.is_empty() || sites.len() > MAX_CALL_SITES {
            return None;
        }
        let mut factory = InstructionInfoFactory::new();
        let mut callees = HashMap::new();
        let mut overwritten = true;
        let mut forwarded = Vec::new();
        for (_, next) in sites.iter() {
            match self.rdx_after_call(next, &mut factory, &mut callees, &mut forwarded) {
                RdxUse::Read => return Some(SecondResult::Read { call: next - 5 }),
                RdxUse::Overwritten => {}
                RdxUse::Unknown => overwritten = false,
            }
        }
        if !forwarded.is_empty() {
            forwarded.sort_unstable();
            forwarded.dedup();
            return Some(SecondResult::Forwarded { callers: forwarded });
        }
        if !overwritten || self.taken.binary_search(&entry).is_ok() {
            return None;
        }
        let jumps = self.jumps.targeting(entry);
        if jumps.len() > MAX_JUMPS {
            return None;
        }
        let mut calls: Vec<u64> = sites.iter().map(|(_, next)| next - 5).collect();
        calls.sort_unstable();
        calls.dedup();
        let mut jumps: Vec<u64> = jumps.iter().map(|(_, jump)| jump).collect();
        jumps.sort_unstable();
        jumps.dedup();
        Some(SecondResult::Unread { calls, jumps })
    }

    /// What the code after a call that returns to `next` does with RDX,
    /// on all paths (at most [`MAX_SECOND_STEPS`] instructions). A read in
    /// the straight code after the call, before any transfer of control,
    /// is a read; one further on makes the answer unknown. A call ends a path when the callee overwrites
    /// RDX (an import, an indirect call, or code of the image that writes
    /// it on every path); past a callee of the image that may leave it as
    /// it found it, the path goes on. A path that cannot be followed or a
    /// return (the caller hands RDX on) make the answer unknown unless some
    /// path reads.
    fn rdx_after_call(
        &self,
        next: u64,
        factory: &mut InstructionInfoFactory,
        callees: &mut HashMap<u64, bool>,
        forwarded: &mut Vec<u64>,
    ) -> RdxUse {
        let mut unknown = false;
        let mut seen: HashSet<u64> = HashSet::new();
        let mut work = vec![next];
        let mut steps = 0usize;
        // Until the first transfer of control after the call, every path
        // from the call runs the same instructions.
        let mut straight = true;
        while let Some(mut address) = work.pop() {
            loop {
                if !seen.insert(address) {
                    break;
                }
                steps += 1;
                if steps > MAX_SECOND_STEPS {
                    return RdxUse::Unknown;
                }
                let Some(instruction) = self.decode_at(address) else {
                    unknown = true;
                    break;
                };
                match rdx_access(factory, &instruction) {
                    // A read on the one path straight from the call uses the
                    // value. A read further on may be of a join whose value
                    // on this path nothing uses (an undefined input), and a
                    // push may only align the stack: neither is a use, nor
                    // proof of none.
                    RdxAccess::Read if straight && instruction.mnemonic() != Mnemonic::Push => {
                        return RdxUse::Read;
                    }
                    RdxAccess::Read | RdxAccess::Unknown => {
                        unknown = true;
                        break;
                    }
                    RdxAccess::Write => break,
                    RdxAccess::None => {}
                }
                if instruction.flow_control() != FlowControl::Next {
                    straight = false;
                }
                match instruction.flow_control() {
                    FlowControl::Next => address = instruction.next_ip(),
                    FlowControl::ConditionalBranch => {
                        match near_target(&instruction) {
                            Some(target) => work.push(target),
                            None => unknown = true,
                        }
                        address = instruction.next_ip();
                    }
                    FlowControl::UnconditionalBranch => match near_target(&instruction) {
                        Some(target) => address = target,
                        None => {
                            unknown = true;
                            break;
                        }
                    },
                    FlowControl::Exception => break,
                    FlowControl::Interrupt if instruction.mnemonic() == Mnemonic::Int3 => break,
                    FlowControl::Call | FlowControl::IndirectCall => {
                        // The convention lets every callee overwrite RDX. A
                        // callee of the image's own code that may leave it
                        // as it found it keeps the value live past the call.
                        let keeps = near_target(&instruction)
                            .filter(|target| self.code.contains(*target))
                            .is_some_and(|target| {
                                self.callee_keeps_rdx(target, 0, factory, callees)
                            });
                        if !keeps {
                            break;
                        }
                        address = instruction.next_ip();
                    }
                    FlowControl::Return => {
                        // A caller may replace RAX but return RDX. Use the
                        // same ownership evidence as the RAX walk, once
                        // per site even when several returns are reached.
                        if let Some(caller) = self.function_of(address)
                            && self.function_of(next - 5) == Some(caller)
                            && forwarded.last() != Some(&caller)
                        {
                            forwarded.push(caller);
                        }
                        unknown = true;
                        break;
                    }
                    FlowControl::IndirectBranch
                    | FlowControl::Interrupt
                    | FlowControl::XbeginXabortXend => {
                        unknown = true;
                        break;
                    }
                }
            }
        }
        if unknown {
            RdxUse::Unknown
        } else {
            RdxUse::Overwritten
        }
    }

    /// Whether some path of the code at `start`, called, returns with RDX
    /// as it found it (or the walk cannot tell). A jump through an import
    /// slot is a call of the import, which the convention lets overwrite
    /// RDX; a direct call of the image's own code is followed to
    /// [`MAX_CALL_DEPTH`] levels.
    fn callee_keeps_rdx(
        &self,
        start: u64,
        depth: usize,
        factory: &mut InstructionInfoFactory,
        callees: &mut HashMap<u64, bool>,
    ) -> bool {
        if let Some(&known) = callees.get(&start) {
            return known;
        }
        let keeps = self.callee_keeps_rdx_walk(start, depth, factory, callees);
        callees.insert(start, keeps);
        keeps
    }

    fn callee_keeps_rdx_walk(
        &self,
        start: u64,
        depth: usize,
        factory: &mut InstructionInfoFactory,
        callees: &mut HashMap<u64, bool>,
    ) -> bool {
        let mut seen: HashSet<u64> = HashSet::new();
        let mut work = vec![start];
        let mut steps = 0usize;
        while let Some(mut address) = work.pop() {
            loop {
                if !seen.insert(address) {
                    break;
                }
                steps += 1;
                if steps > MAX_STEPS {
                    return true;
                }
                let Some(instruction) = self.decode_at(address) else {
                    return true;
                };
                if rdx_access(factory, &instruction) == RdxAccess::Write {
                    break;
                }
                match instruction.flow_control() {
                    FlowControl::Next => address = instruction.next_ip(),
                    FlowControl::ConditionalBranch => {
                        let Some(target) = near_target(&instruction) else {
                            return true;
                        };
                        work.push(target);
                        address = instruction.next_ip();
                    }
                    FlowControl::UnconditionalBranch => match near_target(&instruction) {
                        Some(target) => address = target,
                        None => return true,
                    },
                    FlowControl::Exception => break,
                    FlowControl::Interrupt if instruction.mnemonic() == Mnemonic::Int3 => break,
                    FlowControl::Call | FlowControl::IndirectCall => {
                        // A nested callee that may keep RDX keeps this
                        // path's value; one that overwrites it ends the path.
                        match near_target(&instruction).filter(|target| self.code.contains(*target))
                        {
                            Some(target) if depth + 1 < MAX_CALL_DEPTH => {
                                if !self.callee_keeps_rdx(target, depth + 1, factory, callees) {
                                    break;
                                }
                                address = instruction.next_ip();
                            }
                            Some(_) => return true,
                            None => break,
                        }
                    }
                    FlowControl::IndirectBranch
                        if instruction.op0_kind() == OpKind::Memory
                            && instruction.memory_base() == Register::RIP =>
                    {
                        break;
                    }
                    FlowControl::Return
                    | FlowControl::IndirectBranch
                    | FlowControl::Interrupt
                    | FlowControl::XbeginXabortXend => return true,
                }
            }
        }
        false
    }

    /// The instruction at `address`, when its bytes decode.
    fn decode_at(&self, address: u64) -> Option<Instruction> {
        let (bytes, length) = self.code.window(address)?;
        let mut decoder = Decoder::with_ip(64, &bytes[..length], address, DecoderOptions::NONE);
        let instruction = decoder.decode();
        (instruction.code() != iced_x86::Code::INVALID).then_some(instruction)
    }

    /// What the code after a call that returns to `next` does with the
    /// result registers (see the module documentation): `None` when it may
    /// read one, the walk's outcome otherwise. Whatever the walk cannot
    /// follow is a read.
    pub fn after_call(&self, next: u64) -> Option<Outcome> {
        let mut factory = InstructionInfoFactory::new();
        let mut callees = HashMap::new();
        self.walk(
            next,
            LIVE_ALL,
            Mode::Caller,
            0,
            &mut factory,
            &mut callees,
            None,
        )
    }

    /// As `after_call`, where a return with RAX live is no read: its
    /// address is added to `returns` (the caller hands the result on).
    fn walk_handing_on(
        &self,
        next: u64,
        factory: &mut InstructionInfoFactory,
        callees: &mut HashMap<u64, Option<bool>>,
        returns: &mut Vec<u64>,
    ) -> Option<Outcome> {
        self.walk(
            next,
            LIVE_ALL,
            Mode::Caller,
            0,
            factory,
            callees,
            Some(returns),
        )
    }

    /// Follow every path from `start` with `live` result registers.
    ///
    /// In `Mode::Caller` a return with RAX live hands the result on: a
    /// read. In `Mode::Callee` (the body of a function the walk calls, with
    /// RAX alone live) a return with RAX live means the callee may leave
    /// RAX as it found it (`keeps`): compilers do call helpers that keep
    /// every register (`__security_check_cookie`) between a call and the
    /// return that hands its result on.
    #[allow(clippy::too_many_arguments)]
    fn walk(
        &self,
        start: u64,
        live: u8,
        mode: Mode,
        depth: usize,
        factory: &mut InstructionInfoFactory,
        callees: &mut HashMap<u64, Option<bool>>,
        mut handing_on: Option<&mut Vec<u64>>,
    ) -> Option<Outcome> {
        let mut outcome = Outcome::default();
        let mut seen: HashSet<(u64, u8)> = HashSet::new();
        let mut work: Vec<(u64, u8)> = vec![(start, live)];
        let mut steps = 0usize;
        while let Some((mut address, mut live)) = work.pop() {
            loop {
                if live == 0 || !seen.insert((address, live)) {
                    break;
                }
                steps += 1;
                if steps > MAX_STEPS {
                    // A callee too long to follow may keep RAX.
                    return match mode {
                        Mode::Caller => None,
                        Mode::Callee => {
                            outcome.keeps = true;
                            Some(outcome)
                        }
                    };
                }
                let (bytes, length) = self.code.window(address)?;
                let mut decoder =
                    Decoder::with_ip(64, &bytes[..length], address, DecoderOptions::NONE);
                let instruction = decoder.decode();
                if instruction.code() == iced_x86::Code::INVALID {
                    return None;
                }
                live = step(factory, &instruction, live)?;
                match instruction.flow_control() {
                    FlowControl::Next => address = instruction.next_ip(),
                    FlowControl::ConditionalBranch => {
                        work.push((near_target(&instruction)?, live));
                        address = instruction.next_ip();
                    }
                    FlowControl::UnconditionalBranch => address = near_target(&instruction)?,
                    // A trap ends the path; ud2 and int3 have no
                    // continuation.
                    FlowControl::Exception => break,
                    FlowControl::Interrupt if instruction.mnemonic() == Mnemonic::Int3 => break,
                    FlowControl::Call | FlowControl::IndirectCall => {
                        // The convention lets every callee overwrite the
                        // result registers. A direct call of the image's
                        // own code is followed: it may keep RAX.
                        let keeps = live & RAX != 0
                            && match near_target(&instruction)
                                .filter(|target| self.code.contains(*target))
                            {
                                Some(target) if depth < MAX_CALL_DEPTH => {
                                    let known = callees.get(&target).copied();
                                    let found = match known {
                                        Some(found) => found,
                                        None => {
                                            let found = self
                                                .walk(
                                                    target,
                                                    RAX,
                                                    Mode::Callee,
                                                    depth + 1,
                                                    factory,
                                                    callees,
                                                    None,
                                                )
                                                .map(|inner| inner.keeps);
                                            callees.insert(target, found);
                                            found
                                        }
                                    };
                                    found?
                                }
                                // Too deep to follow: it may keep RAX.
                                Some(_) => true,
                                None => false,
                            };
                        live = if keeps { RAX } else { 0 };
                        address = instruction.next_ip();
                    }
                    FlowControl::Return => {
                        match mode {
                            Mode::Caller => {
                                if live & RAX != 0 {
                                    match handing_on.as_deref_mut() {
                                        Some(returns) => returns.push(address),
                                        None => return None,
                                    }
                                }
                                if live & (XMM0 | ST0) != 0 {
                                    outcome.float_handed_on = true;
                                }
                            }
                            Mode::Callee => outcome.keeps |= live & RAX != 0,
                        }
                        break;
                    }
                    // A callee's jump through an import slot is a call of
                    // the import, under the convention; any other indirect
                    // jump (a switch) may keep RAX.
                    FlowControl::IndirectBranch if mode == Mode::Callee => {
                        if !(instruction.op0_kind() == OpKind::Memory
                            && instruction.memory_base() == Register::RIP)
                        {
                            outcome.keeps = true;
                        }
                        break;
                    }
                    FlowControl::IndirectBranch
                    | FlowControl::Interrupt
                    | FlowControl::XbeginXabortXend => return None,
                }
            }
        }
        Some(outcome)
    }
}

/// How deep the walk follows direct calls of the image's own code.
const MAX_CALL_DEPTH: usize = 2;
/// Instructions followed after one call site for RDX alone, on all paths
/// together (`CallerIndex::second_result`): such a walk goes on past a
/// callee that may keep RDX, so it is given more than [`MAX_STEPS`].
pub const MAX_SECOND_STEPS: usize = 2048;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// The code after a call of the function.
    Caller,
    /// The body of a function that code calls.
    Callee,
}

/// What a walk found, when it found no read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Outcome {
    /// A path of a callee's body returns with RAX as it found it.
    pub keeps: bool,
    /// A path of a caller returns, with RAX overwritten, while XMM0 or ST0
    /// may still hold what the function left there: a caller returning a
    /// floating-point value would hand the function's on.
    pub float_handed_on: bool,
}

/// Bytes one instruction the code scan reads spans at most (`movabs`).
const SCAN_SPAN: usize = 10;

/// The scan of a [`CallerIndex`]'s executable bytes (see the module
/// documentation), fed a piece of a segment at a time.
struct CodeScan {
    /// The extent of each executable segment.
    ranges: Vec<Range<u64>>,
    /// Code at a fixed address below 4 GiB may name an address in a 32-bit
    /// immediate (`mov edi, offset f`, `push offset f`).
    absolute32: bool,
    calls: Sites,
    jumps: Sites,
    tail_jumps: Sites,
    taken: Vec<u64>,
}

impl CodeScan {
    /// A scan of the code at `ranges`; `lowest` is the lowest mapped
    /// address of the image.
    fn new(ranges: Vec<Range<u64>>, lowest: u64) -> Self {
        let highest = ranges.iter().map(|range| range.end).max().unwrap_or(0);
        let base = ranges.iter().map(|range| range.start).min().unwrap_or(0);
        Self {
            absolute32: lowest >= 0x10000 && highest <= u64::from(u32::MAX),
            calls: Sites::for_code(base, highest),
            jumps: Sites::for_code(base, highest),
            tail_jumps: Sites::for_code(base, highest),
            taken: Vec::new(),
            ranges,
        }
    }

    /// Scan the instructions that start in `bytes[..limit]`, where
    /// `bytes[0]` is at `start`: `bytes` holds what follows them up to
    /// [`SCAN_SPAN`] bytes on, or up to the end of their segment.
    fn piece(&mut self, bytes: &[u8], start: u64, limit: usize) {
        let Self {
            ranges,
            absolute32,
            calls,
            jumps,
            tail_jumps,
            taken,
        } = self;
        let absolute32 = *absolute32;
        let executable = |address: u64| ranges.iter().any(|range| range.contains(&address));
        let at = |offset: usize| start.wrapping_add(offset as u64);
        let rel32 = |offset: usize| -> Option<i64> {
            Some(i64::from(i32::from_le_bytes(
                bytes.get(offset..offset + 4)?.try_into().ok()?,
            )))
        };
        for offset in 0..limit.min(bytes.len()) {
            let byte = bytes[offset];
            match byte {
                0xe8 | 0xe9 => {
                    if let Some(displacement) = rel32(offset + 1) {
                        let next = at(offset + 5);
                        let target = next.wrapping_add_signed(displacement);
                        if executable(target) {
                            if byte == 0xe8 {
                                calls.push(target, next);
                            } else {
                                jumps.push(target, at(offset));
                                tail_jumps.push(target, at(offset));
                            }
                        }
                    }
                }
                0xeb | 0x70..=0x7f => {
                    if let Some(&displacement) = bytes.get(offset + 1) {
                        let target =
                            at(offset + 2).wrapping_add_signed(i64::from(displacement as i8));
                        if executable(target) {
                            jumps.push(target, at(offset));
                        }
                    }
                }
                0x0f => {
                    if let Some(0x80..=0x8f) = bytes.get(offset + 1)
                        && let Some(displacement) = rel32(offset + 2)
                    {
                        let target = at(offset + 6).wrapping_add_signed(displacement);
                        if executable(target) {
                            jumps.push(target, at(offset));
                        }
                    }
                }
                // `lea r, [rip + disp32]`: the only way x86-64 code
                // computes a code address relative to itself.
                0x8d => {
                    if let Some(modrm) = bytes.get(offset + 1)
                        && modrm & 0xc7 == 0x05
                        && let Some(displacement) = rel32(offset + 2)
                    {
                        let target = at(offset + 6).wrapping_add_signed(displacement);
                        if executable(target) {
                            taken.push(target);
                        }
                    }
                }
                // `movabs r64, imm64`.
                0x48..=0x4f => {
                    if let Some(0xb8..=0xbf) = bytes.get(offset + 1)
                        && let Some(value) = bytes.get(offset + 2..offset + SCAN_SPAN)
                    {
                        let value = u64::from_le_bytes(value.try_into().expect("eight bytes"));
                        if executable(value) {
                            taken.push(value);
                        }
                    }
                }
                _ => {}
            }
            if absolute32 && let Some(value) = bytes.get(offset..offset + 4) {
                let value = u64::from(u32::from_le_bytes(value.try_into().expect("four bytes")));
                if executable(value) {
                    taken.push(value);
                }
            }
        }
    }

    /// Scan the next `chunk` of a segment, read in pieces: `pending` holds
    /// the bytes read but not scanned yet, the first of them at `*at`, and
    /// starts empty at the segment's start. An instruction the scan reads
    /// spans at most [`SCAN_SPAN`] bytes, so until the `last` piece the last
    /// `SCAN_SPAN - 1` bytes wait for the next one: the result is that of
    /// [`CodeScan::piece`] over the whole segment.
    fn stream(&mut self, pending: &mut Vec<u8>, at: &mut u64, chunk: &[u8], last: bool) {
        pending.extend_from_slice(chunk);
        let limit = if last {
            pending.len()
        } else {
            pending.len().saturating_sub(SCAN_SPAN - 1)
        };
        self.piece(pending, *at, limit);
        pending.drain(..limit);
        *at = at.wrapping_add(limit as u64);
    }

    /// The index of what was scanned, reading its bytes from `code`.
    fn into_index(self, code: Code) -> CallerIndex {
        let Self {
            mut calls,
            mut jumps,
            mut tail_jumps,
            taken,
            ..
        } = self;
        calls.finish();
        jumps.finish();
        tail_jumps.finish();
        CallerIndex {
            code,
            calls,
            jumps,
            tail_jumps,
            taken,
            arm32: None,
            functions: Vec::new(),
        }
    }
}

/// The rows of a sorted `(target, site)` list whose target is `entry`.
/// The extent of each executable segment of `code`.
fn code_ranges(code: &[(u64, Vec<u8>)]) -> Vec<Range<u64>> {
    code.iter()
        .map(|(start, bytes)| *start..start.saturating_add(bytes.len() as u64))
        .collect()
}

/// Scan the data segment at `index` of `image` for the addresses it may
/// take (see [`CallerIndex::scan`]), reading it in pieces; `None` when a
/// read fails.
fn scan_data_segment(
    image: &Image,
    index: usize,
    pe: Option<&PeLayout>,
    executable: &dyn Fn(u64) -> bool,
    taken: &mut Vec<u64>,
) -> Option<()> {
    let segment = image.info.segments.get(index)?;
    let backed = segment.file_size.min(segment.memory_size);
    let mut words = DataWords::new(segment.address, pe);
    let mut read = 0u64;
    while read < backed {
        let want = (backed - read).min(64 * 1024) as usize;
        let chunk = image.read_data_chunk(index, read, want).ok()?;
        if chunk.is_empty() {
            break;
        }
        read += chunk.len() as u64;
        words.feed(&chunk, executable, taken);
    }
    words.finish(executable, taken);
    Some(())
}

/// The words of one data segment, scanned as its bytes arrive: at every
/// offset that is a multiple of four, the 64-bit value there (when eight
/// bytes remain) and, in a PE image outside its exception directory, the
/// relative address there, each kept when it falls in the code.
struct DataWords<'a> {
    start: u64,
    pe: Option<&'a PeLayout>,
    /// The offset in the segment of the first word not scanned yet.
    offset: u64,
    /// The bytes from `offset` on that have arrived: fewer than eight once
    /// a piece is scanned.
    pending: Vec<u8>,
}

impl<'a> DataWords<'a> {
    fn new(start: u64, pe: Option<&'a PeLayout>) -> Self {
        Self {
            start,
            pe,
            offset: 0,
            pending: Vec::new(),
        }
    }

    /// Scan the words of the next `bytes` of the segment whose eight bytes
    /// have all arrived.
    fn feed(&mut self, bytes: &[u8], executable: &dyn Fn(u64) -> bool, taken: &mut Vec<u64>) {
        if self.pending.is_empty() {
            let done = self.words(bytes, false, executable, taken);
            self.pending.extend_from_slice(&bytes[done..]);
        } else {
            let mut pending = std::mem::take(&mut self.pending);
            pending.extend_from_slice(bytes);
            let done = self.words(&pending, false, executable, taken);
            pending.drain(..done);
            self.pending = pending;
        }
    }

    /// Scan the words left at the end of the segment.
    fn finish(mut self, executable: &dyn Fn(u64) -> bool, taken: &mut Vec<u64>) {
        let pending = std::mem::take(&mut self.pending);
        self.words(&pending, true, executable, taken);
    }

    /// Scan the words of `bytes`, which start at `offset`: those with eight
    /// bytes in it, or at the `end` of the segment every word with four.
    /// Returns the bytes scanned past.
    fn words(
        &mut self,
        bytes: &[u8],
        end: bool,
        executable: &dyn Fn(u64) -> bool,
        taken: &mut Vec<u64>,
    ) -> usize {
        let mut at = 0usize;
        while at + 4 <= bytes.len() && (end || at + 8 <= bytes.len()) {
            let address = self.start.wrapping_add(self.offset + at as u64);
            if let Some(value) = bytes.get(at..at + 8) {
                let value = u64::from_le_bytes(value.try_into().expect("eight bytes"));
                if executable(value) {
                    taken.push(value);
                }
            }
            if let Some(pe) = self.pe
                && !pe
                    .exception_directory
                    .as_ref()
                    .is_some_and(|directory| directory.contains(&address))
            {
                let rva = u32::from_le_bytes(bytes[at..at + 4].try_into().expect("four bytes"));
                let value = pe.image_base.wrapping_add(u64::from(rva));
                if executable(value) {
                    taken.push(value);
                }
            }
            at += 4;
        }
        self.offset += at as u64;
        at
    }
}

fn targeted(rows: &[(u64, u64)], entry: u64) -> &[(u64, u64)] {
    let from = rows.partition_point(|&(target, _)| target < entry);
    let to = rows.partition_point(|&(target, _)| target <= entry);
    &rows[from..to]
}

fn near_target(instruction: &Instruction) -> Option<u64> {
    matches!(
        instruction.op0_kind(),
        OpKind::NearBranch16 | OpKind::NearBranch32 | OpKind::NearBranch64
    )
    .then(|| instruction.near_branch_target())
}

/// The registers a result may be returned in, as bits of the walk's live
/// set: RAX, RDX (the high half of a 128-bit result), XMM0 and XMM1 (a
/// floating-point or vector result), and ST0 (a `long double`).
const RAX: u8 = 1;
const RDX: u8 = 2;
const XMM0: u8 = 4;
const XMM1: u8 = 8;
const ST0: u8 = 16;
const LIVE_ALL: u8 = RAX | RDX | XMM0 | XMM1 | ST0;

/// The bit of a register the walk follows.
fn result_bit(register: Register) -> u8 {
    if register.is_st() {
        return ST0;
    }
    match register.full_register() {
        Register::RAX => RAX,
        Register::RDX => RDX,
        Register::ZMM0 => XMM0,
        Register::ZMM1 => XMM1,
        _ => 0,
    }
}

/// The bit a write of `register` clears: a write of the whole register, or
/// of its low 32 bits (which zero the rest), or of a whole vector register.
fn overwritten_bit(register: Register) -> u8 {
    match register {
        Register::RAX | Register::EAX => RAX,
        Register::RDX | Register::EDX => RDX,
        Register::XMM0 | Register::YMM0 | Register::ZMM0 => XMM0,
        Register::XMM1 | Register::YMM1 | Register::ZMM1 => XMM1,
        _ => 0,
    }
}

/// What the code after a call does with RDX ([`CallerIndex::second_result`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RdxUse {
    Read,
    Overwritten,
    Unknown,
}

/// What one instruction does with RDX.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RdxAccess {
    /// It reads the register's value.
    Read,
    /// It writes RDX or EDX (which zeroes the rest) without reading it.
    Write,
    /// It may read it (a conditional read, a system call).
    Unknown,
    /// It does neither, or writes only part of it.
    None,
}

/// [`RdxAccess`] of one instruction. A zeroing idiom (`xor edx, edx`,
/// `sub edx, edx`), `sbb edx, edx`, `or rdx, -1` and `and edx, 0` give a
/// value that does not depend on RDX: a write. A write of part of RDX
/// (`setg dl`, `mov dx, ax`) is unknown: a later read of the whole register
/// may use only the part written, as `setg dl; or eax, edx; mov [m], al`
/// does.
fn rdx_access(factory: &mut InstructionInfoFactory, instruction: &Instruction) -> RdxAccess {
    let mnemonic = instruction.mnemonic();
    if matches!(mnemonic, Mnemonic::Nop) {
        return RdxAccess::None;
    }
    if matches!(
        mnemonic,
        Mnemonic::Syscall | Mnemonic::Sysenter | Mnemonic::Int | Mnemonic::Into
    ) {
        return RdxAccess::Unknown;
    }
    if matches!(mnemonic, Mnemonic::Xor | Mnemonic::Sub | Mnemonic::Sbb)
        && instruction.op_count() == 2
        && instruction.op0_kind() == OpKind::Register
        && instruction.op1_kind() == OpKind::Register
        && instruction.op0_register() == instruction.op1_register()
        && instruction.op0_register().full_register() == Register::RDX
    {
        return match instruction.op0_register() {
            Register::RDX | Register::EDX => RdxAccess::Write,
            _ => RdxAccess::None,
        };
    }
    if matches!(mnemonic, Mnemonic::Or | Mnemonic::And)
        && instruction.op_count() == 2
        && instruction.op0_kind() == OpKind::Register
        && instruction.op0_register().full_register() == Register::RDX
        && matches!(
            instruction.op1_kind(),
            OpKind::Immediate8
                | OpKind::Immediate16
                | OpKind::Immediate32
                | OpKind::Immediate64
                | OpKind::Immediate8to16
                | OpKind::Immediate8to32
                | OpKind::Immediate8to64
                | OpKind::Immediate32to64
        )
    {
        let register = instruction.op0_register();
        let ones = match register {
            Register::RDX => u64::MAX,
            Register::EDX => u64::from(u32::MAX),
            _ => 0,
        };
        let immediate = instruction.immediate(1) & if ones == 0 { 0 } else { ones };
        let constant = match mnemonic {
            Mnemonic::Or => ones != 0 && immediate == ones,
            _ => ones != 0 && immediate == 0,
        };
        if constant {
            return RdxAccess::Write;
        }
    }
    let info = factory.info(instruction);
    let (mut read, mut maybe, mut written, mut part) = (false, false, false, false);
    for used in info.used_registers() {
        if used.register().full_register() != Register::RDX {
            continue;
        }
        match used.access() {
            OpAccess::Read | OpAccess::ReadWrite | OpAccess::ReadCondWrite => read = true,
            OpAccess::CondRead => maybe = true,
            OpAccess::Write => {
                let whole = matches!(used.register(), Register::RDX | Register::EDX);
                written |= whole;
                part |= !whole;
            }
            OpAccess::CondWrite => part = true,
            _ => {}
        }
    }
    if part && !read {
        return RdxAccess::Unknown;
    }
    if read {
        RdxAccess::Read
    } else if maybe {
        RdxAccess::Unknown
    } else if written {
        RdxAccess::Write
    } else {
        RdxAccess::None
    }
}

/// The result registers still live after one instruction; `None` when it
/// reads one of them, or may.
fn step(factory: &mut InstructionInfoFactory, instruction: &Instruction, live: u8) -> Option<u8> {
    let mnemonic = instruction.mnemonic();
    // A `nop` with a memory operand accesses nothing.
    if matches!(mnemonic, Mnemonic::Nop) {
        return Some(live);
    }
    // The system call number is in RAX; whatever `syscall` reads, it is a
    // use.
    if matches!(
        mnemonic,
        Mnemonic::Syscall | Mnemonic::Sysenter | Mnemonic::Int | Mnemonic::Into
    ) {
        return None;
    }
    let info = factory.info(instruction);
    let mut after = live;
    for used in info.used_registers() {
        if result_bit(used.register()) & live == 0 {
            continue;
        }
        match used.access() {
            OpAccess::Read | OpAccess::CondRead | OpAccess::ReadWrite | OpAccess::ReadCondWrite => {
                return None;
            }
            OpAccess::Write => after &= !overwritten_bit(used.register()),
            _ => {}
        }
    }
    Some(after)
}

/// The layer's change to a built function, before it is summarised:
/// when every caller in the image ignores the function's result
/// (`CalleeSource::unread_result`), its returns show no value. Returns the
/// evidence when it applied; nothing changes otherwise.
///
/// A function some return of which shows no value already, and whose tail
/// calls (if any) are its only other exits, is left to the layers before.
/// So is a function whose own prototype the image documents.
pub(crate) fn forget_unread_result(
    ir: &FunctionIr,
    function: &mut Function,
    callees: &dyn CalleeSource,
    handed_on: bool,
    call_boundaries: bool,
) -> Option<UnreadResult> {
    let mut shows = false;
    let mut shows_pair = false;
    for block in &function.blocks {
        match &block.term {
            Terminator::Return { values, .. } => {
                shows |= super::emit::returned(function, values).is_some();
                shows_pair |= values
                    .iter()
                    .any(|(loc, _)| matches!(loc, RetLoc::Second(_)));
            }
            Terminator::TailCall { .. } => shows = true,
            // An exit the function does not recover may return anything.
            Terminator::Unrecovered { .. } => return None,
            Terminator::IndirectJump { targets, .. } if targets.is_empty() => return None,
            _ => {}
        }
    }
    if !shows
        || callees
            .prototype(&Callee::Address(function.entry))
            .is_some()
    {
        return None;
    }
    // Under the source-structure layer a caller that returns the result to
    // callers that all ignore it does not read it either.
    // The handed-on answer holds whenever the plain one does; a source that
    // gives only the plain one keeps it.
    let unread = if handed_on {
        callees
            .unread_result_handed_on(function.entry)
            .or_else(|| callees.unread_result(function.entry))?
    } else {
        callees.unread_result(function.entry)?
    };
    // The call-boundaries layer: a function the image exports, or one a
    // caller that exports itself hands the result on to, has callers the
    // image does not show.
    if call_boundaries
        && (called_outside(callees, function.entry, &unread.handed_on)
            || (shows_pair && rdx_forwarded_outside(callees, function.entry)))
    {
        return None;
    }
    // A Cortex-M exception handler's evidence is read from IR schema 61
    // (row 85, sweep v134) only, as AAPCS32 is.
    if unread.vector.is_some() && ir.schema_version < crate::ir::ARM32_INDIRECT_IR_SCHEMA_VERSION {
        return None;
    }
    // A caller that returns while XMM0 or ST0 still hold what the function
    // left there would hand on a floating-point result the function made.
    if unread.float_handed_on && writes_float_result(ir) {
        return None;
    }
    // A jump to the entry must be the function's own.
    let own: HashSet<u64> = function.insns.iter().map(|insn| insn.address).collect();
    if !unread.jumps.iter().all(|jump| own.contains(jump)) {
        return None;
    }
    for block in &mut function.blocks {
        if let Terminator::Return { values, .. } = &mut block.term {
            values.retain(|(loc, _)| !matches!(loc, RetLoc::Integer(_) | RetLoc::Vector(_)));
        }
    }
    function.recount();
    Some(UnreadResult::clone(&unread))
}

/// The call-boundaries layer (`stack_arguments`): whether a table the
/// loader reads exports the function at `entry`, or one of the functions
/// that hand its result on to their own callers (`handed_on`), to other
/// modules. Their callers outside the image may read the result, so the
/// call sites the image shows are not evidence that it is unread.
pub(crate) fn called_outside(callees: &dyn CalleeSource, entry: u64, handed_on: &[u64]) -> bool {
    let mut remaining = MAX_EXPORT_CHECKS;
    callees.exported_entry(entry)
        || exported_above(callees, handed_on, RAX, MAX_HANDED_ON_DEPTH, &mut remaining)
}

const RDX_FORWARDING: SecondResultView = SecondResultView {
    call_boundaries: true,
    past_branches: false,
    extensions: false,
    call_reads: false,
};

/// The ordinary unread-result walk follows RAX. A caller can replace
/// just that half and still hand RDX on to an export or another reader.
pub(crate) fn rdx_forwarded_outside(callees: &dyn CalleeSource, entry: u64) -> bool {
    let mut remaining = MAX_EXPORT_CHECKS;
    matches!(
        callees.second_result(entry, RDX_FORWARDING).as_deref(),
        Some(SecondResult::Forwarded { callers })
            if exported_above(callees, callers, RDX, MAX_HANDED_ON_DEPTH, &mut remaining)
    )
}

/// Bound the total fan-out as well as the length of a forwarding chain.
const MAX_EXPORT_CHECKS: usize = MAX_CALL_SITES * MAX_HANDED_ON_DEPTH;

/// Follow the cached answers under bit 52 only. Keeping each answer's
/// direct callers intact preserves earlier profiles' evidence and text.
/// At a limit, keep the possible result.
fn exported_above(
    callees: &dyn CalleeSource,
    callers: &[u64],
    register: u8,
    depth: usize,
    remaining: &mut usize,
) -> bool {
    callers.iter().any(|&caller| {
        if depth == 0 || *remaining == 0 || callees.exported_entry(caller) {
            return true;
        }
        *remaining -= 1;
        let mut above =
            |next: &[u64]| exported_above(callees, next, register, depth - 1, remaining);
        if register == RDX {
            match callees.second_result(caller, RDX_FORWARDING).as_deref() {
                // A local read takes priority over any other callers
                // forwarding RDX and itself rules out ignoring the value.
                Some(SecondResult::Read { .. }) => true,
                Some(SecondResult::Forwarded { callers }) => above(callers),
                _ => false,
            }
        } else {
            callees
                .unread_result_handed_on(caller)
                .is_none_or(|answer| above(&answer.handed_on))
        }
    })
}

/// Whether an instruction of the function writes XMM0 (or YMM0, ZMM0) or
/// an x87 register: where a floating-point result is returned. An
/// instruction whose bytes do not decode counts.
pub(crate) fn writes_float_result(ir: &FunctionIr) -> bool {
    ir.blocks
        .iter()
        .flat_map(|block| &block.instructions)
        .any(|insn| match crate::ir::decode_hex(insn.bytes.as_str()) {
            Some(bytes) => bytes_write_float(insn.address, &bytes),
            None => true,
        })
}

/// Whether the instruction `bytes` at `address` decode to writes XMM0 (or
/// YMM0, ZMM0) or an x87 register, or push or pop the x87 stack; bytes
/// that do not decode count.
pub(crate) fn bytes_write_float(address: u64, bytes: &[u8]) -> bool {
    let mut decoder = Decoder::with_ip(64, bytes, address, DecoderOptions::NONE);
    let instruction = decoder.decode();
    if instruction.code() == iced_x86::Code::INVALID {
        return true;
    }
    // A push or pop of the x87 stack changes ST0 without naming it.
    if instruction.fpu_stack_increment_info().increment() != 0 {
        return true;
    }
    let mut factory = InstructionInfoFactory::new();
    factory
        .info(&instruction)
        .used_registers()
        .iter()
        .any(|used| {
            let register = used.register();
            (register.is_st() || register.full_register() == Register::ZMM0)
                && matches!(
                    used.access(),
                    OpAccess::Write
                        | OpAccess::CondWrite
                        | OpAccess::ReadWrite
                        | OpAccess::ReadCondWrite
                )
        })
}

#[cfg(test)]
#[path = "return_uses_tests.rs"]
mod tests;
