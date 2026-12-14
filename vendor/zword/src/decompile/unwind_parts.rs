//! What the unwind tables say about a function that its text does not show
//! (the unwind-parts layer, profile bit 49).
//!
//! Two kinds of code reach a function without a path of its ordinary
//! control flow, and a text that shows neither would claim more than it
//! shows:
//!
//! - Landing pads. An x86-64 ELF function's frame description entry (FDE)
//!   may name a language-specific data area (LSDA, the Itanium C++ ABI's
//!   exception table): its call-site rows name, for each range of calls,
//!   the landing pad the unwinder enters when a call there raises. The
//!   graph does not follow those entries, so a `catch` clause, a cleanup
//!   that runs a destructor and resumes unwinding, and every path that
//!   starts there are not in the text. A function with such a pad is
//!   partial, and the text says how many pads it does not show, of which
//!   kind, and where the table is.
//! - Parts of another function. A compiler moves the unlikely blocks of a
//!   function into a part of their own (GCC's and LLVM's `.cold` parts,
//!   MSVC's chained unwind parts) and the unwind tables describe the part
//!   by a row of its own: an ELF FDE whose first rule already describes a
//!   frame entered elsewhere (`crate::unwind_fragments`), an x64 PE
//!   `RUNTIME_FUNCTION` whose `UNWIND_INFO` has `UNW_FLAG_CHAININFO` and
//!   names the primary record of the function. Decompiled from its own
//!   start, such a part reads the registers and stack slots of the
//!   function it belongs to; its text is not a function's. It stays
//!   available, under a header that names the row and the function it
//!   belongs to, and it is partial, with the lowest confidence.
//!
//! The layer also says when an x86-64 ELF function returns a `long
//! double`: the System V ABI returns it in st(0), the lifter does not
//! model the x87 register stack, and the text would show no result and no
//! reason ([`x87_result`]).
//!
//! What is observed and what is inferred is said line by line. Observed:
//! the FDE or `RUNTIME_FUNCTION` and where it is, its first rule or its
//! chain, the exception table's address and call-site rows, the jump by
//! which an ELF part leaves its row and the row it reaches. Inferred: that
//! the part runs in that function's frame, and for an ELF part, that the
//! function whose row its jump reaches is the one it was split from.
//!
//! The image's answers come through the callee source
//! (`CalleeSource::unwind_entry`, `CalleeSource::unwind_owner`) and are
//! recorded in the callee log, so a stored artifact replays them. Every
//! read is bounded; a table this reader does not understand is reported as
//! not read, never guessed.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::analysis::FunctionGraph;
use crate::image::Image;
use crate::unwind_fragments::{self, LsdaActions};

use super::Decompilation;
use super::calls::CalleeSource;
use super::confidence::Confidence;
use super::profile::SemanticProfile;

/// The first line of the header of a part of another function.
pub const PART_NOTE: &str = "// unwind part: ";
/// The line that counts the landing pads the text does not show.
pub const PADS_NOTE: &str = "// landing pads not shown: ";
/// The line of an exception table that was not read.
pub const TABLE_NOTE: &str = "// exception table not read: ";

/// Landing pads and call-site ranges one line lists before it counts.
const MAX_LISTED: usize = 8;
/// Call-site ranges kept for one landing pad.
const MAX_SITES: usize = 4;
/// Distinct jump targets out of an ELF part asked about.
const MAX_EXITS: usize = 16;
/// Chained unwind records followed from one PE row.
const MAX_CHAIN: usize = 32;
/// The largest PE exception directory read.
const MAX_DIRECTORY_BYTES: u64 = 16 << 20;
/// The largest read of mapped bytes the image allows at once.
const READ_CHUNK: usize = crate::image::MAX_MAPPED_BYTE_READ;

/// What the unwind tables say about the code at a function start, where
/// they say something its text must account for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnwindEntry {
    /// The range the row covers.
    pub start: u64,
    pub end: u64,
    /// Where the row is described: the FDE (ELF), or the exception
    /// directory entry (PE, `None` when the directory is not sorted in the
    /// file, so that the entry's place is not the row's order).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record_file_offset: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part: Option<PartEvidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exceptions: Option<ExceptionTable>,
}

/// Why the row is a part of another function.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PartEvidence {
    /// An ELF FDE whose first rule, before any location advance, describes
    /// a frame entered elsewhere; with the exception table of another row
    /// that names a landing pad inside the part, when exactly one does.
    ElfMidFrame {
        rule: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pad_owner: Option<PadOwner>,
        /// An incomplete scan or conflicting owners prevent attribution.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pad_owner_unread: Option<String>,
    },
    /// An x64 PE `UNWIND_INFO` with `UNW_FLAG_CHAININFO`, whose chain of
    /// `RUNTIME_FUNCTION` records ends at the function's primary record.
    PeChained {
        unwind_info: u64,
        /// The first chained `RUNTIME_FUNCTION`, stored after the unwind
        /// codes (or named by the row itself).
        chained_record: u64,
        primary_start: u64,
        primary_end: u64,
        /// Chained records followed to the primary.
        links: u32,
    },
    /// The row names a chain but its primary could not be established.
    PeChainUnresolved {
        /// The row's original UnwindData, including the indirect bit.
        unwind_data: u32,
    },
}

/// An ELF function's exception table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExceptionTable {
    /// The table's address, when the FDE's pointer decodes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lsda: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lsda_file_offset: Option<u64>,
    /// Why the table was not read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unread: Option<String>,
    /// The landing pads, in address order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pads: Vec<LandingPad>,
    /// Call-site rows with a landing pad.
    #[serde(default)]
    pub rows: u32,
    /// Where the reader stopped: a row there lies outside the FDE's range
    /// or starts before the row above it ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped_at: Option<u64>,
    /// The stop is the LSDA of another part sharing this action table.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub split_header: bool,
}

/// One landing pad and what leads there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LandingPad {
    pub address: u64,
    /// The first call-site ranges whose calls land here.
    pub sites: Vec<(u64, u64)>,
    #[serde(default)]
    pub more_sites: u32,
    #[serde(default)]
    pub cleanup: bool,
    #[serde(default)]
    pub catches: u32,
    #[serde(default)]
    pub catch_all: bool,
    #[serde(default)]
    pub filters: u32,
}

impl LandingPad {
    /// What runs at the pad, as the action chains name it.
    fn kind(&self) -> &'static str {
        let catches = self.catches > 0 || self.catch_all;
        match (catches, self.cleanup, self.filters > 0) {
            (true, true, _) => "catch and cleanup",
            (true, false, _) => "catch",
            (false, true, false) => "cleanup",
            (false, true, true) => "cleanup and exception specification",
            (false, false, true) => "exception specification",
            (false, false, false) => "handler",
        }
    }
}

/// An unwind row that is no part of another function.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerRow {
    pub start: u64,
    pub end: u64,
    /// The FDE that describes the row.
    pub record: u64,
}

/// A row whose exception table names a landing pad outside the row: LLVM
/// moves the landing pads of a split function into its cold part and names
/// them from the function's own table, through the LPStart it gives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PadOwner {
    pub start: u64,
    pub end: u64,
    /// The row's FDE and the exception table it names.
    pub record: u64,
    pub lsda: u64,
    /// The landing pad, outside the row.
    pub pad: u64,
}

/// Landing pads outside their rows one image may record.
const MAX_PAD_OWNERS: usize = 1 << 16;
/// Bounds across one image. Ubuntu's x86-64 libLLVM-20 has 126,595
/// unwind rows and no LSDAs. Allow over twice that many rows with explicit
/// LPStart, up to 512 bytes on average at that ceiling. The initial probe
/// is separately bounded by the image's limit on total unwind rows.
const MAX_OWNER_FDES: usize = 1 << 18;
const MAX_OWNER_LSDA_BYTES: usize = 128 << 20;
const MAX_OWNER_STEPS: usize = 2 << 20;
/// The two explicit tables in the clang-split fixture need 32 and 36
/// bytes. Distro libicui18n's local tables have median 16, p95 74 bytes.
const OWNER_FIRST_READ: usize = 64;
const OWNER_READ_LIMIT: &str = "landing pad owner scan exceeded its read limit";
const OWNER_PAD_LIMIT: &str = "landing pad owner limit reached";
const OWNER_FDE_UNREAD: &str = "landing pad owner scan could not read an unwind row";
const OWNER_AMBIGUOUS: &str = "multiple unwind rows name landing pads in this part";
const OWNER_TABLE_STOP: &str = "landing pad owner scan stopped inside an exception table";
const OWNER_CANCELLED: &str = "landing pad owner scan cancelled";

#[derive(Debug, Default, PartialEq, Eq)]
struct PadOwners {
    owners: Vec<PadOwner>,
    /// With unsigned site offsets a skipped table can refer only above
    /// LPStart (zero means no pad). Otherwise it could refer anywhere.
    missing_from: Option<(u64, &'static str)>,
}

impl PadOwners {
    fn skipped(&mut self, base: Option<u64>, reason: &'static str) {
        let first = base.map_or(0, |address| address.saturating_add(1));
        if self.missing_from.is_none_or(|(old, _)| first < old) {
            self.missing_from = Some((first, reason));
        }
    }
}

type OwnerScan = Result<std::sync::Arc<PadOwners>, &'static str>;

/// The image's unwind rows, read once per image.
#[derive(Debug)]
pub(crate) enum UnwindIndex {
    /// ELF x86-64: the unwind index rows.
    Elf(ElfRows),
    /// PE32+ x64: the exception directory.
    Pe(PeRows),
}

#[derive(Debug)]
pub(crate) struct ElfRows {
    /// (function start, FDE), sorted.
    rows: Vec<(u64, u64)>,
    /// For each row, what its FDE says, read once when the rows are read:
    /// the length of the range it covers and [`ROW_READ`], [`ROW_PART`],
    /// [`ROW_LSDA`]. A question about a row neither flag marks reads
    /// nothing.
    facts: Vec<(u32, u8)>,
    /// LSDA addresses in row order for readable, non-part rows with
    /// tables. Reuse the FDE read above when probing for explicit LPStart.
    owner_tables: Vec<u64>,
    /// (LSDA address, row) for parts. LLVM can leave the pads in the
    /// hot function, so LPStart alone does not identify the next header.
    part_headers: Vec<(u64, usize)>,
    /// The landing pads that lie outside the row whose exception table
    /// names them, by pad: read on the first question about a part.
    pad_owners: [std::sync::Mutex<Option<OwnerScan>>; 2],
}

/// The row's FDE and CIE were read, and the FDE starts at the row.
const ROW_READ: u8 = 1;
/// The FDE describes a part entered in another function's frame.
const ROW_PART: u8 = 2;
/// The FDE names a language-specific data area.
const ROW_LSDA: u8 = 4;
/// The FDE has an LSDA pointer this reader could not decode.
const ROW_BAD_POINTER: u8 = 8;

impl ElfRows {
    /// The rows of the unwind index, each FDE read once (the CIEs once
    /// each): what [`Self::entry`] and [`UnwindIndex::owner`] answer from
    /// without reading again.
    fn read(image: &Image, rows: Vec<(u64, u64)>) -> Option<Self> {
        let mut cies = unwind_fragments::CieCache::default();
        let mut facts = Vec::with_capacity(rows.len());
        let mut owner_tables = Vec::new();
        let mut part_headers = Vec::new();
        for &(start, fde) in &rows {
            if facts.len().is_multiple_of(256) && super::cancel::requested() {
                return None;
            }
            let Some(description) =
                unwind_fragments::describe_with(&mut cies, start, fde, |at, limit| {
                    read(image, at, limit)
                })
            else {
                facts.push((0, 0));
                continue;
            };
            let Ok(length) = u32::try_from(description.end - description.begin) else {
                facts.push((0, 0));
                continue;
            };
            let mut flags = ROW_READ;
            if description.mid_frame.is_some() {
                flags |= ROW_PART;
            }
            if let Some(lsda) = description.lsda {
                flags |= ROW_LSDA;
                match lsda {
                    Ok(address) if flags & ROW_PART != 0 => {
                        part_headers.push((address, facts.len()))
                    }
                    Ok(address) => owner_tables.push(address),
                    Err(_) => flags |= ROW_BAD_POINTER,
                }
            }
            facts.push((length, flags));
        }
        part_headers.sort_unstable();
        Some(Self {
            rows,
            facts,
            owner_tables,
            part_headers,
            pad_owners: Default::default(),
        })
    }

    /// The row with the greatest start at or below `address`: its index,
    /// start and FDE.
    fn row_at(&self, address: u64) -> Option<(usize, u64, u64)> {
        let index = self
            .rows
            .partition_point(|row| row.0 <= address)
            .checked_sub(1)?;
        let (start, fde) = self.rows[index];
        Some((index, start, fde))
    }
    /// Keep each profile's complete, partial or failed answer once per
    /// image. Cancellation and verified-capture failures are per request.
    fn pad_owners(&self, image: &Image, x64_evidence: bool) -> OwnerScan {
        let mut held = self.pad_owners[usize::from(x64_evidence)]
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(known) = &*held {
            return known.clone();
        }
        let found =
            self.scan_pad_owners(image, MAX_OWNER_LSDA_BYTES, MAX_OWNER_STEPS, x64_evidence);
        if super::cancel::requested() || matches!(found, Err(OWNER_CANCELLED)) {
            return Err(OWNER_CANCELLED);
        }
        if image.capture_failure().is_some() {
            return Err("landing pad owner scan could not read the capture");
        }
        *held = Some(found.clone());
        found
    }

    fn scan_pad_owners(
        &self,
        image: &Image,
        mut read_bytes: usize,
        mut steps: usize,
        x64_evidence: bool,
    ) -> OwnerScan {
        let mut tables = BTreeMap::new();
        let mut candidates = MAX_OWNER_FDES;
        let mut found = PadOwners::default();
        let mut addresses = self.owner_tables.iter();
        for (&(start, fde), &(length, flags)) in self.rows.iter().zip(&self.facts) {
            if super::cancel::requested() {
                return Err(OWNER_CANCELLED);
            }
            if flags & ROW_READ == 0 {
                if !x64_evidence {
                    return Err(OWNER_FDE_UNREAD);
                }
                found.skipped(None, OWNER_FDE_UNREAD);
                continue;
            }
            if flags & (ROW_LSDA | ROW_PART) != ROW_LSDA {
                continue;
            }
            if !x64_evidence {
                candidates = candidates.checked_sub(1).ok_or(OWNER_READ_LIMIT)?;
            }
            if flags & ROW_BAD_POINTER != 0 {
                if !x64_evidence {
                    return Err(unwind_fragments::UNSUPPORTED_LSDA_POINTER);
                }
                found.skipped(None, unwind_fragments::UNSUPPORTED_LSDA_POINTER);
                continue;
            }
            let lsda = *addresses.next().ok_or(OWNER_FDE_UNREAD)?;
            let end = start.saturating_add(u64::from(length));
            // An explicit LPStart makes pads independent of the FDE
            // start. Its length still decides where the rows stop.
            let (pads, _) = match tables.entry((lsda, length)) {
                std::collections::btree_map::Entry::Occupied(known) => known.into_mut(),
                std::collections::btree_map::Entry::Vacant(slot) => {
                    // The FDE has already been read. Probe one byte per
                    // row at most, even when LPStart is omitted.
                    if x64_evidence {
                        read_bytes = read_bytes.checked_sub(1).ok_or(OWNER_READ_LIMIT)?;
                    }
                    let Some(encoding) =
                        read(image, lsda, 1).and_then(|bytes| bytes.first().copied())
                    else {
                        let reason = "landing pad owner scan could not read LPStart";
                        if !x64_evidence {
                            return Err(reason);
                        }
                        found.skipped(None, reason);
                        continue;
                    };
                    if encoding == 0xff {
                        continue;
                    }
                    if x64_evidence {
                        candidates = candidates.checked_sub(1).ok_or(OWNER_READ_LIMIT)?;
                    }
                    let (table, bytes, split) = if x64_evidence {
                        let mut bytes = vec![encoding];
                        match read_owner_lsda(
                            self,
                            image,
                            lsda,
                            start..end,
                            &mut bytes,
                            &mut read_bytes,
                            &mut steps,
                        ) {
                            Ok((table, split)) => (table, bytes, split),
                            Err(reason) if owner_limit(reason) => return Err(reason),
                            Err(reason) => {
                                found.skipped(
                                    unwind_fragments::unsigned_pad_base(&bytes, lsda),
                                    reason,
                                );
                                slot.insert((Vec::new(), None));
                                continue;
                            }
                        }
                    } else {
                        let (table, bytes) =
                            read_lsda(image, lsda, start..end, &mut read_bytes, &mut steps)?;
                        if table.stopped_at.is_some() {
                            candidates = candidates.checked_sub(1).ok_or(OWNER_READ_LIMIT)?;
                        }
                        let split =
                            split_header(self, image, &table, &bytes, lsda, &mut steps, false)?;
                        (table, bytes, split)
                    };
                    let stopped = (table.stopped_at.is_some() && !split)
                        .then(|| unwind_fragments::unsigned_pad_base(&bytes, lsda));
                    let mut pads: Vec<_> = table
                        .rows
                        .into_iter()
                        .filter_map(|row| row.landing_pad)
                        .collect();
                    pads.sort_unstable();
                    pads.dedup();
                    slot.insert((pads, stopped))
                }
            };
            steps = steps
                .checked_sub(pads.len())
                .ok_or(unwind_fragments::LSDA_WORK_LIMIT)?;
            for &pad in pads.iter() {
                if (start..end).contains(&pad) {
                    continue;
                }
                if found.owners.len() >= MAX_PAD_OWNERS {
                    return Err(OWNER_PAD_LIMIT);
                }
                found.owners.push(PadOwner {
                    start,
                    end,
                    record: fde,
                    lsda,
                    pad,
                });
            }
        }
        // A shorter FDE can clip a shared table. Check the greatest
        // length per LSDA before trusting any candidate from that table.
        let mut previous = None;
        for (&(lsda, _), &(_, stopped)) in tables.iter().rev() {
            if super::cancel::requested() {
                return Err(OWNER_CANCELLED);
            }
            if previous != Some(lsda)
                && let Some(base) = stopped
            {
                if !x64_evidence {
                    return Err(OWNER_TABLE_STOP);
                }
                found.skipped(base, OWNER_TABLE_STOP);
            }
            previous = Some(lsda);
        }
        found
            .owners
            .sort_unstable_by_key(|owner| (owner.pad, owner.start));
        Ok(std::sync::Arc::new(found))
    }

    /// An unread table invalidates a unique owner only when the part
    /// could contain a pad named by a row that was skipped.
    fn pad_owner(
        &self,
        image: &Image,
        range: std::ops::Range<u64>,
        x64_evidence: bool,
    ) -> Result<Option<PadOwner>, &'static str> {
        let index = self.pad_owners(image, x64_evidence)?;
        if let Some((first, reason)) = index.missing_from
            && first < range.end
        {
            return Err(reason);
        }
        let first = index
            .owners
            .partition_point(|owner| owner.pad < range.start);
        let mut inside = index.owners[first..]
            .iter()
            .take_while(|owner| owner.pad < range.end);
        let Some(&owner) = inside.next() else {
            return Ok(None);
        };
        if inside.any(|other| other.start != owner.start) {
            // Do not let the jump heuristic override conflicting LSDAs.
            return if x64_evidence {
                Err(OWNER_AMBIGUOUS)
            } else {
                Ok(None)
            };
        }
        Ok(Some(owner))
    }
}

#[derive(Debug)]
pub(crate) struct PeRows {
    image_base: u64,
    directory: u64,
    /// `RUNTIME_FUNCTION` rows (begin, end, unwind data), by begin.
    rows: Vec<[u32; 3]>,
    /// The rows were sorted in the file, so that a row's place gives its
    /// entry's address.
    in_file_order: bool,
}

fn read(image: &Image, address: u64, limit: usize) -> Option<Vec<u8>> {
    image
        .read_mapped_prefix(address, limit.clamp(1, READ_CHUNK))
        .ok()
        .map(|mapped| mapped.bytes)
}

/// Up to `limit` mapped bytes at `address`, read in the image's chunks;
/// fewer where the mapping ends.
fn read_up_to(image: &Image, address: u64, limit: usize) -> Vec<u8> {
    let mut bytes = Vec::new();
    while bytes.len() < limit {
        let Some(at) = address.checked_add(bytes.len() as u64) else {
            break;
        };
        let want = (limit - bytes.len()).min(READ_CHUNK);
        let Some(chunk) = read(image, at, want) else {
            break;
        };
        let short = chunk.len() < want;
        bytes.extend_from_slice(&chunk);
        if short || chunk.is_empty() {
            break;
        }
    }
    bytes
}

fn file_offset(image: &Image, address: u64) -> Option<u64> {
    image
        .read_mapped_prefix(address, 1)
        .ok()
        .map(|mapped| mapped.file_offset)
}

impl UnwindIndex {
    /// The rows of an x86-64 ELF or PE32+ image; `None` for any other
    /// image and for one without rows.
    pub(crate) fn build(image: &Image) -> Option<Self> {
        if image.info.architecture != "x86_64" {
            return None;
        }
        match image.info.format.as_str() {
            "elf" => {
                let mut rows = image.unwind_index_rows().ok()?;
                if rows.is_empty() {
                    return None;
                }
                // Keep folded aliases for cover checks, but choose the
                // first FDE per start for the strictly ordered part index.
                rows.dedup_by_key(|row| row.0);
                ElfRows::read(image, rows).map(Self::Elf)
            }
            "pe" => PeRows::read(image).map(Self::Pe),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn entry(&self, image: &Image, entry: u64) -> Option<UnwindEntry> {
        self.entry_for(image, entry, true)
    }

    /// See `CalleeSource::unwind_entry_for`.
    pub(crate) fn entry_for(
        &self,
        image: &Image,
        entry: u64,
        x64_evidence: bool,
    ) -> Option<UnwindEntry> {
        match self {
            Self::Elf(rows) => elf_entry(rows, image, entry, x64_evidence),
            Self::Pe(rows) => rows.entry(image, entry),
        }
    }

    /// See `CalleeSource::saved_vector_registers`: the XMM registers the
    /// unwind codes of the PE32+ exception directory entry that starts at
    /// `entry` save, `None` for an ELF image, a function no entry starts
    /// at, an entry whose unwind data is another entry's, or codes that do
    /// not decode.
    pub(crate) fn saved_vector_registers(&self, image: &Image, entry: u64) -> Option<u16> {
        match self {
            Self::Elf(_) => None,
            Self::Pe(rows) => rows.saved_vector_registers(image, entry),
        }
    }

    /// See `CalleeSource::unwind_owner`.
    pub(crate) fn owner(&self, _image: &Image, address: u64) -> Option<OwnerRow> {
        let Self::Elf(elf) = self else {
            return None;
        };
        let (index, start, fde) = elf.row_at(address)?;
        let (length, flags) = elf.facts[index];
        let end = start.saturating_add(u64::from(length));
        (flags & (ROW_READ | ROW_PART) == ROW_READ && address < end).then_some(OwnerRow {
            start,
            end,
            record: fde,
        })
    }
}

fn elf_entry(elf: &ElfRows, image: &Image, entry: u64, x64_evidence: bool) -> Option<UnwindEntry> {
    let (index, start, fde) = elf.row_at(entry)?;
    // Only a part or a row with an exception table has anything to say.
    if start != entry || elf.facts[index].1 & (ROW_PART | ROW_LSDA) == 0 {
        return None;
    }
    let description = unwind_fragments::describe(start, fde, |at, limit| read(image, at, limit))?;
    let part = description.mid_frame.map(|rule| {
        let owner = elf.pad_owner(image, start..description.end, x64_evidence);
        PartEvidence::ElfMidFrame {
            rule,
            pad_owner: owner.ok().flatten(),
            pad_owner_unread: owner.err().map(str::to_owned),
        }
    });
    let exceptions = description
        .lsda
        .map(|lsda| exception_table(elf, image, lsda, start..description.end, x64_evidence))
        .filter(|table| {
            table.unread.is_some()
                || !table.pads.is_empty()
                || (table.stopped_at.is_some() && !table.split_header)
        });
    if part.is_none() && exceptions.is_none() {
        return None;
    }
    Some(UnwindEntry {
        start,
        end: description.end,
        record: Some(fde),
        record_file_offset: file_offset(image, fde),
        part,
        exceptions,
    })
}

fn owner_limit(reason: &str) -> bool {
    matches!(
        reason,
        OWNER_CANCELLED | OWNER_READ_LIMIT | unwind_fragments::LSDA_WORK_LIMIT
    )
}

/// The LPStart probe is already in `bytes`. Grow by reading only the
/// missing suffix, charging mapped bytes and each parse attempt. Keep
/// the prefix on an error so LPStart can still constrain the affected parts.
fn read_owner_lsda(
    elf: &ElfRows,
    image: &Image,
    address: u64,
    region: std::ops::Range<u64>,
    bytes: &mut Vec<u8>,
    read_bytes: &mut usize,
    steps: &mut usize,
) -> Result<(unwind_fragments::Lsda, bool), &'static str> {
    let mut target = OWNER_FIRST_READ;
    loop {
        if super::cancel::requested() {
            return Err(OWNER_CANCELLED);
        }
        let want = (target - bytes.len()).min(*read_bytes);
        if want == 0 {
            return Err(OWNER_READ_LIMIT);
        }
        let start = address
            .checked_add(bytes.len() as u64)
            .ok_or(OWNER_TABLE_STOP)?;
        let next = read_up_to(image, start, want);
        *read_bytes -= next.len();
        bytes.extend_from_slice(&next);
        // An action used only by the cold part can lie beyond a prefix
        // sufficient for every hot row. Retry both headers together.
        let parsed =
            unwind_fragments::parse_lsda(bytes, address, region.clone(), steps).and_then(|table| {
                let split = split_header(elf, image, &table, bytes, address, steps, true)?;
                Ok((table, split))
            });
        match parsed {
            Ok(result) => return Ok(result),
            Err(reason)
                if owner_limit(reason)
                    || matches!(
                        reason,
                        unwind_fragments::LSDA_BYTE_LIMIT
                            | unwind_fragments::LSDA_ROW_LIMIT
                            | unwind_fragments::LSDA_CHAIN_LIMIT
                    )
                    || next.len() < want
                    || target == unwind_fragments::MAX_LSDA_BYTES
                    || reason.starts_with("unsupported ") =>
            {
                return Err(reason);
            }
            Err(_) if *steps == 0 => return Err(unwind_fragments::LSDA_WORK_LIMIT),
            Err(_) => target = (target * 2).min(unwind_fragments::MAX_LSDA_BYTES),
        }
    }
}

/// Read one chunk first, then up to the per-table bound. Charge both
/// attempts against the scan even if neither decodes.
fn read_lsda(
    image: &Image,
    address: u64,
    region: std::ops::Range<u64>,
    read_bytes: &mut usize,
    steps: &mut usize,
) -> Result<(unwind_fragments::Lsda, Vec<u8>), &'static str> {
    let mut budgeted_read = |limit| -> Result<Vec<u8>, &'static str> {
        *read_bytes = read_bytes.checked_sub(limit).ok_or(OWNER_READ_LIMIT)?;
        Ok(read_up_to(image, address, limit))
    };
    let mut bytes = budgeted_read(READ_CHUNK)?;
    if bytes.is_empty() {
        return Err("the exception table is not in mapped bytes");
    }
    let mut parsed = unwind_fragments::parse_lsda(&bytes, address, region.clone(), steps);
    if parsed.is_err() && bytes.len() == READ_CHUNK {
        if *steps == 0 {
            return Err(unwind_fragments::LSDA_WORK_LIMIT);
        }
        bytes = budgeted_read(unwind_fragments::MAX_LSDA_BYTES)?;
        parsed = unwind_fragments::parse_lsda(&bytes, address, region, steps);
    }
    Ok((parsed?, bytes))
}

/// LLVM can include a cold part's header in the declared call-site span.
/// Require the cold FDE to point to that very header and both tables to
/// agree on LPStart and the start of the shared action table.
fn split_header(
    elf: &ElfRows,
    image: &Image,
    table: &unwind_fragments::Lsda,
    bytes: &[u8],
    address: u64,
    steps: &mut usize,
    x64_evidence: bool,
) -> Result<bool, &'static str> {
    let Some(offset) = table.stopped_at else {
        return Ok(false);
    };
    let header = address.checked_add(offset as u64).ok_or(OWNER_TABLE_STOP)?;
    let region = if x64_evidence {
        // LLVM can keep pads in the hot row. Locate the cold FDE by its
        // actual LSDA pointer instead of treating LPStart as its address.
        let first = elf.part_headers.partition_point(|&(at, _)| at < header);
        let Some(&(at, index)) = elf.part_headers.get(first) else {
            return Ok(false);
        };
        if at != header
            || elf
                .part_headers
                .get(first + 1)
                .is_some_and(|&(next, _)| next == header)
        {
            return Ok(false);
        }
        let begin = elf.rows[index].0;
        begin..begin.saturating_add(u64::from(elf.facts[index].0))
    } else {
        let Some((index, begin, fde)) = elf.row_at(table.landing_pad_base) else {
            return Ok(false);
        };
        if begin != table.landing_pad_base || elf.facts[index].1 & ROW_PART == 0 {
            return Ok(false);
        }
        let cold = unwind_fragments::describe(begin, fde, |at, limit| read(image, at, limit))
            .ok_or(OWNER_FDE_UNREAD)?;
        if cold.lsda != Some(Ok(header)) {
            return Ok(false);
        }
        begin..cold.end
    };
    let other = unwind_fragments::parse_lsda(
        bytes.get(offset..).ok_or(OWNER_TABLE_STOP)?,
        header,
        region,
        steps,
    )?;
    Ok(other.landing_pad_base == table.landing_pad_base
        && offset.checked_add(other.actions_start) == Some(table.actions_start))
}

/// The exception table the FDE names, read as `unwind_fragments::parse_lsda`
/// reads it: first the bytes of one read, then up to its bound when the
/// table runs past them.
fn exception_table(
    elf: &ElfRows,
    image: &Image,
    lsda: Result<u64, &'static str>,
    region: std::ops::Range<u64>,
    x64_evidence: bool,
) -> ExceptionTable {
    let unread = |lsda: Option<u64>, reason: &str| ExceptionTable {
        lsda,
        lsda_file_offset: lsda.and_then(|address| file_offset(image, address)),
        unread: Some(reason.to_owned()),
        pads: Vec::new(),
        rows: 0,
        stopped_at: None,
        split_header: false,
    };
    let address = match lsda {
        Ok(address) => address,
        Err(reason) => return unread(None, reason),
    };
    let mut read_bytes = MAX_OWNER_LSDA_BYTES;
    let mut steps = MAX_OWNER_STEPS;
    let (table, bytes) = match read_lsda(image, address, region, &mut read_bytes, &mut steps) {
        Ok(table) => table,
        Err(reason) => return unread(Some(address), reason),
    };
    let mut pads: BTreeMap<u64, LandingPad> = BTreeMap::new();
    let mut rows = 0_u32;
    for row in &table.rows {
        let Some(pad) = row.landing_pad else {
            continue;
        };
        rows = rows.saturating_add(1);
        let entry = pads.entry(pad).or_insert_with(|| LandingPad {
            address: pad,
            sites: Vec::new(),
            more_sites: 0,
            cleanup: false,
            catches: 0,
            catch_all: false,
            filters: 0,
        });
        if entry.sites.len() < MAX_SITES {
            entry.sites.push((row.protected_start, row.protected_end));
        } else {
            entry.more_sites = entry.more_sites.saturating_add(1);
        }
        let LsdaActions {
            cleanup,
            catches,
            catch_all,
            filters,
        } = row.actions;
        entry.cleanup |= cleanup;
        entry.catch_all |= catch_all;
        entry.catches = entry.catches.max(catches);
        entry.filters = entry.filters.max(filters);
    }
    let stopped_at = match table.stopped_at {
        Some(offset) => match address.checked_add(offset as u64) {
            Some(at) => Some(at),
            None => return unread(Some(address), "the exception table's address overflows"),
        },
        None => None,
    };
    ExceptionTable {
        lsda: Some(address),
        lsda_file_offset: file_offset(image, address),
        unread: None,
        pads: pads.into_values().collect(),
        rows,
        stopped_at,
        split_header: split_header(
            elf,
            image,
            &table,
            &bytes,
            address,
            &mut steps,
            x64_evidence,
        )
        .unwrap_or(false),
    }
}

impl PeRows {
    fn read(image: &Image) -> Option<Self> {
        let layout = image.pe64_layout()?;
        let directory = layout.exception_directory?;
        let size = directory.end.checked_sub(directory.start)?;
        if size < 12 || size > MAX_DIRECTORY_BYTES {
            return None;
        }
        let wanted = (size - size % 12) as usize;
        let bytes = read_up_to(image, directory.start, wanted);
        if bytes.len() != wanted {
            return None;
        }
        let mut rows: Vec<[u32; 3]> = bytes
            .chunks_exact(12)
            .map(|row| {
                let word = |at: usize| u32::from_le_bytes(row[at..at + 4].try_into().unwrap());
                [word(0), word(4), word(8)]
            })
            .collect();
        let in_file_order = rows.windows(2).all(|pair| pair[0][0] < pair[1][0]);
        if !in_file_order {
            // The loader sorts the directory by begin address; so does
            // the lookup here, and the entries' places no longer count.
            rows.sort_unstable_by_key(|row| row[0]);
        }
        Some(Self {
            image_base: layout.image_base,
            directory: directory.start,
            rows,
            in_file_order,
        })
    }

    /// The XMM registers the `UWOP_SAVE_XMM128` and `UWOP_SAVE_XMM128_FAR`
    /// codes of the entry starting at `entry` save (see
    /// [`UnwindIndex::saved_vector_registers`]).
    fn saved_vector_registers(&self, image: &Image, entry: u64) -> Option<u16> {
        let rva = u32::try_from(entry.checked_sub(self.image_base)?).ok()?;
        let index = self.rows.binary_search_by_key(&rva, |row| row[0]).ok()?;
        let [_, _, unwind] = self.rows[index];
        if unwind & 1 != 0 {
            return None;
        }
        let address = self.image_base.checked_add(u64::from(unwind))?;
        let header = read(image, address, 4)?;
        let &[version, _, count, _] = header.get(..4)? else {
            return None;
        };
        // Version 2 adds epilog codes whose slots this reading does not
        // count.
        if version & 7 != 1 {
            return None;
        }
        let bytes = usize::from(count) * 2;
        let codes = if bytes == 0 {
            Vec::new()
        } else {
            read(image, address.checked_add(4)?, bytes)?
        };
        if codes.len() < bytes {
            return None;
        }
        saved_xmm_codes(&codes)
    }

    fn entry(&self, image: &Image, entry: u64) -> Option<UnwindEntry> {
        let rva = u32::try_from(entry.checked_sub(self.image_base)?).ok()?;
        let index = self.rows.binary_search_by_key(&rva, |row| row[0]).ok()?;
        let [begin, end, unwind] = self.rows[index];
        if end <= begin {
            return None;
        }
        let address = |rva: u32| self.image_base.checked_add(u64::from(rva));
        // A low-bit link or the first CHAININFO flag is evidence even
        // when the rest of the header or the next record does not read.
        enum Link {
            Primary,
            Chained(Option<u32>),
        }
        let link = |data: u32| {
            if data & 1 != 0 {
                return Some(Link::Chained(Some(data & !1)));
            }
            let header = read(image, address(data)?, 4)?;
            if (header.first()? >> 3) & 4 == 0 {
                return (header.len() == 4).then_some(Link::Primary);
            }
            Some(Link::Chained(header.get(..4).and_then(|header| {
                let codes = (u32::from(header[2]) + 1) & !1;
                data.checked_add(4 + codes * 2)
            })))
        };
        let Link::Chained(first) = link(unwind)? else {
            return None;
        };
        let follow = || {
            let first = first?;
            let mut next = first;
            for links in 1..MAX_CHAIN {
                let record = read(image, address(next)?, 12)?;
                let record = record.get(..12)?;
                let word = |at: usize| u32::from_le_bytes(record[at..at + 4].try_into().unwrap());
                if word(0) == begin || word(4) <= word(0) {
                    return None;
                }
                match link(word(8))? {
                    Link::Primary => {
                        return Some(PartEvidence::PeChained {
                            unwind_info: address(unwind & !1)?,
                            chained_record: address(first)?,
                            primary_start: address(word(0))?,
                            primary_end: address(word(4))?,
                            links: links as u32,
                        });
                    }
                    Link::Chained(record) => next = record?,
                }
            }
            None
        };
        let part = follow().unwrap_or(PartEvidence::PeChainUnresolved {
            unwind_data: unwind,
        });
        let record = self
            .in_file_order
            .then(|| self.directory.checked_add(12 * index as u64))
            .flatten();
        Some(UnwindEntry {
            start: entry,
            end: address(end)?,
            record,
            record_file_offset: record.and_then(|record| file_offset(image, record)),
            part: Some(part),
            exceptions: None,
        })
    }
}

/// The XMM registers an x64 `UNWIND_INFO`'s codes save, bit `i` for XMM
/// `i`: those of `UWOP_SAVE_XMM128` (two slots) and `UWOP_SAVE_XMM128_FAR`
/// (three), stepping over every other code by the slots it takes. `None`
/// when a code is unknown or runs past the array.
pub(crate) fn saved_xmm_codes(codes: &[u8]) -> Option<u16> {
    let slots = codes.len() / 2;
    let mut saved = 0u16;
    let mut at = 0usize;
    while at < slots {
        let operation = codes[at * 2 + 1];
        let (op, info) = (operation & 0xf, operation >> 4);
        let taken = match op {
            // UWOP_PUSH_NONVOL, UWOP_ALLOC_SMALL, UWOP_SET_FPREG,
            // UWOP_PUSH_MACHFRAME
            0 | 2 | 3 | 10 => 1,
            // UWOP_ALLOC_LARGE: a 16-bit or a 32-bit size
            1 if info == 0 => 2,
            1 if info == 1 => 3,
            // UWOP_SAVE_NONVOL, UWOP_SAVE_NONVOL_FAR
            4 => 2,
            5 => 3,
            // The old UWOP_SAVE_XMM: two slots; the old
            // UWOP_SAVE_XMM_FAR: three
            6 => 2,
            7 => 3,
            8 => {
                saved |= 1 << info;
                2
            }
            9 => {
                saved |= 1 << info;
                3
            }
            _ => return None,
        };
        at += taken;
    }
    (at == slots).then_some(saved)
}

/// What the layer adds to one function's output: header lines in front of
/// the text and the reasons the function is partial.
#[derive(Debug, Default)]
pub(super) struct Report {
    lines: Vec<String>,
    unknowns: Vec<(Option<u64>, String)>,
    /// The function is a part of another: its confidence is the lowest.
    part: bool,
    /// The landing pads of the function's exception table.
    pub(super) pads: Option<Pads>,
}

/// The report for `graph` under `profile`, from the image's answers;
/// `None` when the profile has no unwind-parts layer, the graph is not an
/// x86-64 ELF or PE function, or the tables say nothing the text must
/// account for.
pub(super) fn report(
    graph: &FunctionGraph,
    profile: &SemanticProfile,
    callees: &dyn CalleeSource,
) -> Option<Report> {
    if !profile.has_unwind_parts()
        || graph.architecture != "x86_64"
        || !matches!(graph.format.as_str(), "elf" | "pe")
    {
        return None;
    }
    let mut report = Report::default();
    if let Some(entry) = callees
        .unwind_entry_for(graph.entry, profile.has_x64_call_evidence())
        .filter(|entry| entry.start == graph.entry)
    {
        from_unwind_entry(&mut report, &entry, graph, callees);
    }
    if let Some((at, depth)) = x87_result(graph) {
        report.lines.push(format!(
            "{RESULT_NOTE}the return at 0x{at:x} leaves {depth} value{} on the x87 register stack: a long double result in st(0) under the System V x86-64 ABI, which this text does not show",
            if depth == 1 { "" } else { "s" }
        ));
        report.unknowns.push((
            Some(at),
            format!("the long double result the return at 0x{at:x} leaves in st(0) is not shown"),
        ));
    }
    (!report.lines.is_empty() || report.pads.is_some()).then_some(report)
}

/// What the unwind tables say of the function's start, into `report`.
fn from_unwind_entry(
    report: &mut Report,
    entry: &UnwindEntry,
    graph: &FunctionGraph,
    callees: &dyn CalleeSource,
) {
    match &entry.part {
        Some(PartEvidence::ElfMidFrame {
            rule,
            pad_owner,
            pad_owner_unread,
        }) => {
            elf_part(
                report,
                entry,
                rule,
                *pad_owner,
                pad_owner_unread.as_deref(),
                graph,
                callees,
            );
        }
        Some(PartEvidence::PeChainUnresolved { unwind_data }) => {
            report.lines.push(format!(
                "{PART_NOTE}chain not followed to a primary record, decompiled alone from 0x{:x}: partial",
                entry.start
            ));
            let evidence = if unwind_data & 1 != 0 {
                "the indirect record bit is set"
            } else {
                "its UNWIND_INFO has UNW_FLAG_CHAININFO"
            };
            report.lines.push(format!(
                "// observed: RUNTIME_FUNCTION 0x{:x}..0x{:x} has UnwindData 0x{unwind_data:x}, {evidence}",
                entry.start, entry.end
            ));
            report.unknowns.push((
                Some(entry.start),
                "unwind chain not followed to a primary record, entry frame unknown".to_owned(),
            ));
            report.part = true;
        }
        Some(PartEvidence::PeChained {
            unwind_info,
            chained_record,
            primary_start,
            primary_end,
            links,
        }) => {
            let owner = owner_name(*primary_start, callees);
            report.lines.push(format!(
                "{PART_NOTE}code split from the function at 0x{primary_start:x}{owner}, decompiled alone from 0x{:x}: partial, it runs in that function's frame",
                entry.start
            ));
            let place = match (entry.record, entry.record_file_offset) {
                (Some(record), Some(offset)) => {
                    format!(
                        " (exception directory entry at 0x{record:x}, file offset 0x{offset:x})"
                    )
                }
                (Some(record), None) => format!(" (exception directory entry at 0x{record:x})"),
                _ => String::new(),
            };
            // A low-bit link names the chained record directly. For
            // CHAININFO the record follows at least the four-byte header.
            let link = if unwind_info == chained_record {
                "has its indirect record bit set".to_owned()
            } else {
                format!("names UNWIND_INFO at 0x{unwind_info:x} with UNW_FLAG_CHAININFO")
            };
            report.lines.push(format!(
                "// observed: RUNTIME_FUNCTION 0x{:x}..0x{:x}{place} {link}; the chained RUNTIME_FUNCTION at 0x{chained_record:x} leads, in {links} link{}, to the primary RUNTIME_FUNCTION 0x{primary_start:x}..0x{primary_end:x}",
                entry.start,
                entry.end,
                if *links == 1 { "" } else { "s" },
            ));
            report.lines.push(
                "// inferred: it runs in that function's frame: what it reads before writing is that function's state, not arguments, and a parameter or result shown is such a value".to_owned(),
            );
            report.unknowns.push((
                Some(entry.start),
                format!(
                    "unwind part of the function at 0x{primary_start:x}: decompiled alone, its entry state is that function's frame, which this text does not show"
                ),
            ));
            report.part = true;
        }
        None => {}
    }
    if let Some(table) = &entry.exceptions {
        landing_pads(report, entry, table, graph);
    }
}

/// ` (name)` for a function the callee source names, else nothing.
fn owner_name(address: u64, callees: &dyn CalleeSource) -> String {
    callees
        .defined_name(address)
        .or_else(|| callees.name(address))
        .map_or_else(String::new, |name| format!(" ({name})"))
}

fn elf_part(
    report: &mut Report,
    entry: &UnwindEntry,
    rule: &str,
    pad_owner: Option<PadOwner>,
    pad_owner_unread: Option<&str>,
    graph: &FunctionGraph,
    callees: &dyn CalleeSource,
) {
    let own = entry.start..entry.end;
    // The jumps by which the part leaves its row: the graph follows them
    // into the code of the function the part belongs to.
    let mut exits: BTreeMap<u64, u64> = BTreeMap::new();
    let mut exit_limit = false;
    'records: for record in graph.blocks.iter().flat_map(|block| &block.instructions) {
        if !own.contains(&record.address) || record.flow == "call" {
            continue;
        }
        for &target in &record.successors {
            let full = exits.len() == MAX_EXITS;
            if !own.contains(&target)
                && let std::collections::btree_map::Entry::Vacant(exit) = exits.entry(target)
            {
                if full {
                    exit_limit = true;
                    break 'records;
                }
                exit.insert(record.address);
            }
        }
    }
    let mut owners: BTreeMap<u64, (OwnerRow, u64, u64)> = BTreeMap::new();
    for (&target, &from) in &exits {
        if let Some(row) = callees.unwind_owner(target) {
            owners.entry(row.start).or_insert((row, from, target));
        }
    }
    let fde = entry.record.unwrap_or_default();
    let place = entry
        .record_file_offset
        .map_or_else(String::new, |offset| format!(" (file offset 0x{offset:x})"));
    let observed_row = format!(
        "// observed: the FDE at 0x{fde:x}{place} covers 0x{:x}..0x{:x} and specifies {rule} at entry",
        entry.start, entry.end
    );
    // The function the part belongs to: the one row its jumps reach, or
    // the one row whose exception table names a landing pad inside it;
    // both when both say the same.
    let by_jump = match owners.values().collect::<Vec<_>>().as_slice() {
        [only] => Some(**only),
        _ => None,
    };
    let owner = match (by_jump, pad_owner) {
        _ if exit_limit || pad_owner_unread.is_some() => None,
        (Some((row, _, _)), Some(pad)) if pad.start != row.start => None,
        (Some((row, _, _)), _) => Some(row.start),
        (None, Some(pad)) if owners.is_empty() => Some(pad.start),
        _ => None,
    };
    let Some(owner) = owner else {
        report.lines.push(format!(
            "{PART_NOTE}code split from a function this text does not identify, decompiled alone from 0x{:x}: partial, it runs in that function's frame",
            entry.start
        ));
        report.lines.push(observed_row);
        let mut why = Vec::new();
        if exit_limit {
            why.push(format!(
                "the exit limit of {MAX_EXITS} distinct jump targets was exceeded"
            ));
        } else if owners.is_empty() {
            why.push(
                "no jump out of the part reaches an unwind row of another function".to_owned(),
            );
        } else {
            why.push(format!(
                "jumps out of the part reach the unwind rows of {}",
                listed(owners.keys(), |start| format!("0x{start:x}"))
            ));
        }
        match (pad_owner_unread, pad_owner) {
            (Some(reason), _) => {
                why.push(reason.to_owned());
                report.unknowns.push((Some(entry.start), reason.to_owned()));
            }
            (None, Some(pad)) => why.push(format!(
                "the exception table of the row 0x{:x} names a landing pad in it",
                pad.start
            )),
            (None, None) => {
                why.push("no other row's exception table names a landing pad in it".to_owned())
            }
        }
        report
            .lines
            .push(format!("// not identified: {}", why.join("; ")));
        report.lines.push(
            "// inferred: it runs in another function's frame: what it reads before writing is that function's state, not arguments".to_owned(),
        );
        report.unknowns.push((
            Some(entry.start),
            "unwind part of a function not identified: decompiled alone, its entry state is that function's frame, which this text does not show".to_owned(),
        ));
        report.part = true;
        return;
    };
    let name = owner_name(owner, callees);
    report.lines.push(format!(
        "{PART_NOTE}code split from the function at 0x{owner:x}{name}, decompiled alone from 0x{:x}: partial, it runs in that function's frame",
        entry.start
    ));
    report.lines.push(observed_row);
    if let Some((row, from, target)) = by_jump {
        report.lines.push(format!(
            "// observed: the jump at 0x{from:x} to 0x{target:x} leaves it for the unwind row 0x{:x}..0x{:x} (FDE at 0x{:x})",
            row.start, row.end, row.record
        ));
    }
    if let Some(pad) = pad_owner {
        report.lines.push(format!(
            "// observed: the exception table at 0x{:x} of the unwind row 0x{:x}..0x{:x} (FDE at 0x{:x}) names 0x{:x}, inside this part, as a landing pad",
            pad.lsda, pad.start, pad.end, pad.record, pad.pad
        ));
    }
    report.lines.push(format!(
        "// inferred: it belongs to the function at 0x{owner:x} and runs in its frame: what it reads before writing is that function's state, not arguments{}",
        if by_jump.is_some() {
            "; code past the jump is that function's"
        } else {
            ""
        }
    ));
    report.unknowns.push((
        Some(entry.start),
        format!(
            "unwind part of the function at 0x{owner:x}: decompiled alone, its entry state is that function's frame, which this text does not show"
        ),
    ));
    report.part = true;
}

/// The landing pads of one function's exception table, for the text: the
/// lines and the reason that need to know which pads the pipeline showed
/// after the body are made by [`apply`].
#[derive(Debug)]
pub(super) struct Pads {
    /// The function's own row.
    own: std::ops::Range<u64>,
    pads: Vec<LandingPad>,
    /// The pads whose address is an instruction of the function's graph.
    in_graph: Vec<u64>,
    /// ` at 0x... (file offset 0x...)` of the table.
    at: String,
    /// The observed line of the table.
    observed: String,
}

impl Pads {
    /// The pads to show after the body, at most [`MAX_PAD_ROUTINES`], in
    /// address order.
    pub(super) fn to_show(&self) -> impl Iterator<Item = u64> + '_ {
        self.pads
            .iter()
            .take(MAX_PAD_ROUTINES)
            .map(|pad| pad.address)
    }

    /// The pad's kind, and where its code is.
    fn item(&self, pad: &LandingPad) -> String {
        let mut item = format!("0x{:x} {}", pad.address, pad.kind());
        if self.in_graph.contains(&pad.address) {
            item.push_str(", its code shown in the body as ordinary flow");
        } else if !self.own.contains(&pad.address) {
            item.push_str(", outside this row");
        }
        item
    }

    /// The comment lines in front of a pad's routine.
    fn notes(&self, pad: &LandingPad) -> Vec<String> {
        let sites = listed(pad.sites.iter(), |&(start, end)| {
            format!("0x{start:x}..0x{end:x}")
        });
        let more = if pad.more_sites > 0 {
            format!(" and {} more ranges", pad.more_sites)
        } else {
            String::new()
        };
        vec![
            format!(
                "{ROUTINE_NOTE}0x{:x}: code of this function that only the unwinder enters, shown as a routine of its own",
                pad.address
            ),
            format!(
                "// observed: the exception table{} names it for the calls in {sites}{more} ({})",
                self.at,
                pad.kind()
            ),
            "// inferred: the unwinder enters it in this function's frame as the raising call left it, rax = the exception object (struct _Unwind_Exception *), edx = the selector of the clause that matched (0 for a cleanup), as the C++ personality routine sets them; its rsp is this frame's at that call, not the entry rsp of the body".to_owned(),
        ]
    }
}

/// Landing pads shown after the body as routines of their own, at most.
const MAX_PAD_ROUTINES: usize = 16;
/// The first line in front of a landing pad's routine.
pub const ROUTINE_NOTE: &str = "// landing pad ";
/// The line that counts the landing pads shown after the body.
pub const SHOWN_NOTE: &str = "// landing pads shown after the body: ";

/// The bounds of the graph analysis of one landing pad's code.
pub(crate) const PAD_LIMITS: crate::analysis::Limits = crate::analysis::Limits {
    max_instructions: 4096,
    max_blocks: 512,
};

fn landing_pads(
    report: &mut Report,
    entry: &UnwindEntry,
    table: &ExceptionTable,
    graph: &FunctionGraph,
) {
    let named_by = entry.record.map_or_else(String::new, |fde| {
        format!(", named by the FDE at 0x{fde:x}")
    });
    let at = match (table.lsda, table.lsda_file_offset) {
        (Some(lsda), Some(offset)) => format!(" at 0x{lsda:x} (file offset 0x{offset:x})"),
        (Some(lsda), None) => format!(" at 0x{lsda:x}"),
        _ => String::new(),
    };
    if let Some(reason) = &table.unread {
        report.lines.push(format!(
            "{TABLE_NOTE}the exception table{at}{named_by}: {reason}; landing pads it may name are not shown"
        ));
        report.unknowns.push((
            table.lsda,
            format!(
                "the exception table{at} was not read: {reason}; landing pads it may name are not shown"
            ),
        ));
        return;
    }
    if let Some(row) = table.stopped_at
        && !table.split_header
    {
        let reason = format!(
            "reading the exception table{at} stopped at 0x{row:x}, where a call-site range is outside the FDE or overlaps an earlier range. Further landing pads may be missing"
        );
        if table.pads.is_empty() {
            report.lines.push(format!("{TABLE_NOTE}{reason}"));
        }
        report.unknowns.push((Some(row), reason));
    }
    if table.pads.is_empty() {
        return;
    }
    let in_graph = table
        .pads
        .iter()
        .map(|pad| pad.address)
        .filter(|&pad| {
            graph
                .blocks
                .iter()
                .flat_map(|block| &block.instructions)
                .any(|record| record.address == pad)
        })
        .collect();
    let sites = listed_with_more(
        table.pads.iter().flat_map(|pad| {
            pad.sites
                .iter()
                .map(move |&(start, end)| (start, end, pad.address))
        }),
        table.pads.iter().map(|pad| u64::from(pad.more_sites)).sum(),
        |(start, end, pad)| format!("0x{start:x}..0x{end:x} to 0x{pad:x}"),
    );
    let stopped = table.stopped_at.map_or_else(String::new, |row| {
        format!(
            "; its rows end at 0x{row:x}, where a row lies outside the FDE's range or before the row above it"
        )
    });
    let observed = format!(
        "// observed: the exception table{at}{named_by}, has {} call-site row{} with a landing pad: {sites}{stopped}",
        table.rows,
        if table.rows == 1 { "" } else { "s" },
    );
    report.pads = Some(Pads {
        own: entry.start..entry.end,
        pads: table.pads.clone(),
        in_graph,
        at,
        observed,
    });
}

/// The first [`MAX_LISTED`] items, then how many more there are.
fn listed<T>(items: impl Iterator<Item = T>, show: impl Fn(T) -> String) -> String {
    listed_with_more(items, 0, show)
}

/// Include any items the reader already counted but did not keep.
fn listed_with_more<T>(
    items: impl Iterator<Item = T>,
    mut more: u64,
    show: impl Fn(T) -> String,
) -> String {
    let mut shown = Vec::new();
    for item in items {
        if shown.len() < MAX_LISTED {
            shown.push(show(item));
        } else {
            more += 1;
        }
    }
    let mut text = shown.join("; ");
    if more > 0 {
        text.push_str(&format!("; and {more} more"));
    }
    text
}

/// What became of one landing pad the pipeline was asked to show: the
/// decompilation of its routine, or why there is none.
pub(super) type PadRoutine = Result<Decompilation, String>;

/// Put the report into the output: the header in front of the text, the
/// landing pads' routines after it, each reason as an unknown, and the
/// lowest confidence for a part. `routines` holds what became of each pad
/// [`Pads::to_show`] named.
pub(super) fn apply(
    decompilation: &mut Decompilation,
    mut report: Report,
    mut routines: BTreeMap<u64, PadRoutine>,
) {
    let mut header = std::mem::take(&mut report.lines);
    let mut after = Vec::new();
    if let Some(pads) = report.pads.take() {
        // The routines that fit in the text, in address order.
        let mut lines = decompilation.lines.len() + header.len() + 2;
        let mut bytes: usize = decompilation
            .lines
            .iter()
            .map(|line| line.text.len() + 1)
            .sum::<usize>()
            + header.iter().map(|line| line.len() + 1).sum::<usize>()
            + pads.observed.len()
            + 2 * 512;
        let mut shown = Vec::new();
        let mut missing = Vec::new();
        for pad in &pads.pads {
            let routine = match routines.remove(&pad.address) {
                Some(Ok(routine)) => {
                    let notes = pads.notes(pad);
                    let added = notes.iter().map(|note| note.len() + 1).sum::<usize>()
                        + routine
                            .lines
                            .iter()
                            .map(|line| line.text.len() + 1)
                            .sum::<usize>();
                    let count = notes.len() + routine.lines.len();
                    if lines + count >= super::MAX_LINES || bytes + added >= super::MAX_TEXT_BYTES {
                        Err("the text would exceed the pseudocode limit".to_owned())
                    } else {
                        lines += count;
                        bytes += added;
                        Ok((notes, routine))
                    }
                }
                Some(Err(reason)) => Err(reason),
                None => Err(format!(
                    "more than {MAX_PAD_ROUTINES} landing pads are not shown as routines"
                )),
            };
            match routine {
                Ok(routine) => shown.push((pad, routine)),
                Err(reason) => missing.push((pad, reason)),
            }
        }
        if !shown.is_empty() {
            header.push(format!(
                "{SHOWN_NOTE}{} ({}), routines of their own that the unwinder enters when a call in a guarded range raises",
                shown.len(),
                listed(shown.iter(), |(pad, _)| pads.item(pad))
            ));
        }
        if !missing.is_empty() {
            header.push(format!(
                "{PADS_NOTE}{} ({}), entered by the unwinder when a call in a guarded range raises; this text shows only the paths on which no call raises",
                missing.len(),
                listed(missing.iter(), |(pad, reason)| format!(
                    "{}: {reason}",
                    pads.item(pad)
                ))
            ));
        }
        header.push(pads.observed.clone());
        if !missing.is_empty() {
            report.unknowns.push((
                missing.first().map(|(pad, _)| pad.address),
                format!(
                    "{} landing pad{} not shown: code the unwinder enters when a call raises (the exception table{})",
                    missing.len(),
                    if missing.len() == 1 { "" } else { "s" },
                    pads.at
                ),
            ));
        }
        for (pad, (notes, routine)) in shown {
            let address = pad.address;
            after.extend(notes.into_iter().map(super::pe_catch::comment));
            let from = format!("sub_{address:x}");
            let to = format!("landing_pad_{address:x}");
            after.extend(routine.lines.into_iter().map(|mut line| {
                // The tokens index the routine's own provenance document,
                // which is not stored.
                line.tokens = Vec::new();
                if line.text.contains(&from) {
                    line.text = line.text.replace(&from, &to);
                }
                line
            }));
            if routine.status != super::DecompilationStatus::Complete && routine.unknowns.is_empty()
            {
                report
                    .unknowns
                    .push((Some(address), "landing pad routine is partial".to_owned()));
            }
            for unknown in routine.unknowns {
                report.unknowns.push((
                    unknown.address.or(Some(address)),
                    format!("in a landing pad: {}", unknown.reason),
                ));
            }
            decompilation.omitted_unknowns += routine.omitted_unknowns;
            if let (Some(total), Some(part)) =
                (decompilation.confidence.as_mut(), routine.confidence)
            {
                total.abi_assumed_calls += part.abi_assumed_calls;
                total.prototype_calls += part.prototype_calls;
                total.documented_arc_signature_calls += part.documented_arc_signature_calls;
                total.summary_calls += part.summary_calls;
                total.heuristic_arity_calls += part.heuristic_arity_calls;
                total.alias_assumptions += part.alias_assumptions;
                total.live_unknown_values += part.live_unknown_values;
                total.unstructured_edges += part.unstructured_edges;
                total.min = total.min.min(part.min);
            }
        }
    }
    let header: Vec<_> = header.into_iter().map(super::pe_catch::comment).collect();
    decompilation.lines.splice(0..0, header);
    decompilation.lines.extend(after);
    for (address, reason) in report.unknowns {
        decompilation.unknown(address, reason);
    }
    if report.part
        && let Some(confidence) = decompilation.confidence.as_mut()
    {
        confidence.min = Confidence::Low;
    }
}

/// The first line of a result the x87 register stack holds at a return.
pub const RESULT_NOTE: &str = "// result not shown: ";

/// The change one x86-64 instruction makes to the depth of the x87
/// register stack, from its bytes (Intel SDM vol. 2, the x87 opcode maps
/// D8 to DF): `Some(0)` for an instruction that is no x87 instruction,
/// `None` for one whose change this reader does not know (a state load or
/// reset), which leaves the depth unknown.
fn x87_change(bytes: &[u8]) -> Option<i32> {
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        match byte {
            0x26 | 0x2e | 0x36 | 0x3e | 0x64 | 0x65 | 0x66 | 0x67 | 0xf0 | 0xf2 | 0xf3 => at += 1,
            0x40..=0x4f => at += 1,
            _ => break,
        }
    }
    let Some(&opcode) = bytes.get(at) else {
        return Some(0);
    };
    if !(0xd8..=0xdf).contains(&opcode) {
        return Some(0);
    }
    let modrm = *bytes.get(at + 1)?;
    let reg = (modrm >> 3) & 7;
    if modrm < 0xc0 {
        // Memory operands.
        return match (opcode, reg) {
            // fld m32/m64/m80, fild m16/m32/m64, fbld.
            (0xd9 | 0xdd, 0) | (0xdb, 0 | 5) | (0xdf, 0 | 4 | 5) => Some(1),
            // fstp m32/m64/m80, fisttp, fistp, fbstp, fcomp, ficomp.
            (0xd9, 3) | (0xdd, 1 | 3) | (0xdb, 1 | 3 | 7) | (0xdf, 1 | 3 | 6 | 7) => Some(-1),
            (0xd8 | 0xdc | 0xda | 0xde, 3) => Some(-1),
            // fldenv, frstor and fnsave load or reset the whole state.
            (0xd9, 4) | (0xdd, 4 | 6) => None,
            _ => Some(0),
        };
    }
    Some(match opcode {
        0xd8 | 0xdc => i32::from(reg == 3).wrapping_neg(), // fcomp st(i)
        0xd9 => match modrm {
            0xc0..=0xc7 | 0xe8..=0xee | 0xf2 | 0xf4 | 0xfb => 1, // fld st(i), constants, fptan, fxtract, fsincos
            0xf1 | 0xf3 | 0xf9 => -1,                            // fyl2x, fpatan, fyl2xp1
            _ => 0,
        },
        0xda => {
            if modrm == 0xe9 {
                -2 // fucompp
            } else {
                0
            }
        }
        0xdb => {
            if modrm == 0xe3 {
                return None; // fninit
            }
            0
        }
        0xdd => match modrm {
            0xd8..=0xdf | 0xe8..=0xef => -1, // fstp st(i), fucomp st(i)
            _ => 0,
        },
        0xde => {
            if modrm == 0xd9 {
                -2 // fcompp
            } else {
                -1 // faddp, fmulp, fsubp, fsubrp, fdivp, fdivrp
            }
        }
        _ => match modrm {
            // 0xdf: ffreep, fucomip, fcomip.
            0xc0..=0xc7 | 0xe8..=0xf7 => -1,
            _ => 0,
        },
    })
}

/// Where an x86-64 ELF function returns with values left on the x87
/// register stack: the System V ABI returns a `long double` in st(0) (and
/// a complex one in st(0) and st(1)); the lifter does not model the stack,
/// so the text shows no such result. Read from the graph's bytes for a
/// function with no call (whose callee could push a result of its own),
/// no indirect branch, and one depth on every path into each block;
/// `None` otherwise, and for a function whose returns leave the stack
/// empty.
fn x87_result(graph: &FunctionGraph) -> Option<(u64, i32)> {
    if graph.format != "elf" || graph.architecture != "x86_64" {
        return None;
    }
    let records = || graph.blocks.iter().flat_map(|block| &block.instructions);
    // Most functions hold no x87 instruction: nothing else is read.
    if !records().any(|record| x87_change(record.bytes.as_slice()) != Some(0)) {
        return None;
    }
    if records().any(|record| {
        matches!(
            record.flow.as_str(),
            "call" | "indirect_call" | "indirect_branch"
        )
    }) {
        return None;
    }
    let blocks: std::collections::HashMap<u64, &crate::analysis::Block> = graph
        .blocks
        .iter()
        .map(|block| (block.start, block))
        .collect();
    let mut depth_at = std::collections::HashMap::from([(graph.entry, 0_i32)]);
    let mut work = vec![graph.entry];
    let mut found = None;
    while let Some(start) = work.pop() {
        let block = blocks.get(&start)?;
        let mut depth = depth_at[&start];
        for record in &block.instructions {
            depth += x87_change(record.bytes.as_slice())?;
            if !(0..=8).contains(&depth) {
                return None;
            }
            if record.flow == "return" && depth > 0 && found.is_none() {
                found = Some((record.address, depth));
            }
        }
        for &next in &block.successors {
            match depth_at.entry(next) {
                std::collections::hash_map::Entry::Occupied(known) => {
                    if *known.get() != depth {
                        return None;
                    }
                }
                std::collections::hash_map::Entry::Vacant(slot) => {
                    slot.insert(depth);
                    work.push(next);
                }
            }
        }
    }
    found
}

/// What a decompile reply says of the layer's header in the first lines of
/// a text: the landing pads not shown and shown, and the part's owner.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Header {
    /// Landing pads the text does not show; `Some(None)` for a table that
    /// was not read.
    pub pads: Option<Option<usize>>,
    /// Landing pads shown after the body as routines of their own.
    pub shown: Option<usize>,
    /// The function a part belongs to; `Some(None)` when not identified.
    pub part_of: Option<Option<u64>>,
    /// The return that leaves a long double result on the x87 stack.
    pub x87_result: Option<u64>,
}

impl Header {
    /// Read the header from the lines of a text, in order.
    pub(crate) fn read<'a>(lines: impl Iterator<Item = &'a str>) -> Self {
        let mut found = Self::default();
        for line in lines {
            let line = line.trim_start();
            if !line.starts_with("//") {
                break;
            }
            let count = |rest: &str| rest.split(' ').next().and_then(|count| count.parse().ok());
            if let Some(rest) = line.strip_prefix(PADS_NOTE) {
                found.pads = Some(count(rest));
            } else if let Some(rest) = line.strip_prefix(SHOWN_NOTE) {
                found.shown = count(rest);
            } else if line.starts_with(TABLE_NOTE) {
                found.pads = Some(None);
            } else if let Some(rest) = line.strip_prefix(RESULT_NOTE) {
                found.x87_result = rest.strip_prefix("the return at 0x").and_then(|rest| {
                    let end = rest
                        .find(|c: char| !c.is_ascii_hexdigit())
                        .unwrap_or(rest.len());
                    u64::from_str_radix(&rest[..end], 16).ok()
                });
            } else if let Some(rest) = line.strip_prefix(PART_NOTE) {
                let owner = rest
                    .strip_prefix("code split from the function at 0x")
                    .and_then(|rest| {
                        let end = rest
                            .find(|c: char| !c.is_ascii_hexdigit())
                            .unwrap_or(rest.len());
                        u64::from_str_radix(&rest[..end], 16).ok()
                    });
                found.part_of = Some(owner);
            }
        }
        found
    }
}

#[cfg(test)]
#[path = "unwind_parts_tests.rs"]
pub(crate) mod tests;
