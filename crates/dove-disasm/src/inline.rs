//! The calls the compiler inlined into a function, from the PDB: each
//! `S_INLINESITE` directly inside the function's procedure names the
//! function inlined (through the IPI stream) and, in its binary
//! annotations, where its code starts. A PDB's line table maps that code to
//! the line of the call, so the instruction there says which line the call
//! was on.

use std::path::Path;

/// A call the compiler inlined.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Inlined {
    /// Where its code starts.
    pub addr: u64,
    /// The function inlined, as the PDB names it.
    pub name: String,
}

/// The calls inlined directly into the function at `addr` (its outermost
/// inline sites), in the PDB at `path` of a binary loaded at `image_base`.
pub fn pdb_inlined(path: &Path, image_base: u64, addr: u64) -> Result<Vec<Inlined>, String> {
    use pdb::FallibleIterator as _;
    let file = std::fs::File::open(path).map_err(|err| err.to_string())?;
    let mut pdb = pdb::PDB::open(file).map_err(|err| err.to_string())?;
    let address_map = pdb.address_map().map_err(|err| err.to_string())?;
    let ids = pdb.id_information().map_err(|err| err.to_string())?;
    let mut finder = ids.finder();
    let mut items = ids.iter();
    while let Ok(Some(_)) = items.next() {
        finder.update(&items);
    }
    let name_of = |index: pdb::IdIndex| -> Option<String> {
        match finder.find(index).ok()?.parse().ok()? {
            pdb::IdData::Function(function) => Some(function.name.to_string().into_owned()),
            pdb::IdData::MemberFunction(function) => Some(function.name.to_string().into_owned()),
            _ => None,
        }
    };
    let dbi = pdb.debug_information().map_err(|err| err.to_string())?;
    let mut modules = dbi.modules().map_err(|err| err.to_string())?;
    while let Ok(Some(module)) = modules.next() {
        let Ok(Some(info)) = pdb.module_info(&module) else {
            continue;
        };
        let Ok(mut symbols) = info.symbols() else {
            continue;
        };
        // The procedure at `addr`, once found: its index and end.
        let mut found: Option<(pdb::SymbolIndex, pdb::SymbolIndex)> = None;
        let mut inlined = Vec::new();
        while let Ok(Some(symbol)) = symbols.next() {
            match (found, symbol.parse()) {
                (None, Ok(pdb::SymbolData::Procedure(procedure))) => {
                    if procedure.offset.to_rva(&address_map).is_some_and(|rva| image_base + u64::from(rva.0) == addr) {
                        found = Some((symbol.index(), procedure.end));
                    }
                }
                (Some((_, end)), _) if symbol.index() >= end => return Ok(inlined),
                (Some((procedure, _)), Ok(pdb::SymbolData::InlineSite(site))) if site.parent == Some(procedure) => {
                    let (Some(offset), Some(name)) = (first_offset(&site.annotations), name_of(site.inlinee)) else {
                        continue;
                    };
                    inlined.push(Inlined { addr: addr + u64::from(offset), name });
                }
                _ => {}
            }
        }
        if found.is_some() {
            return Ok(inlined);
        }
    }
    Ok(Vec::new())
}

/// Where an inline site's code starts, from the function's start: its
/// first line record's code offset.
fn first_offset(annotations: &pdb::BinaryAnnotations) -> Option<u32> {
    use pdb::FallibleIterator as _;
    let mut base = 0u32;
    let mut iter = annotations.iter();
    while let Ok(Some(annotation)) = iter.next() {
        match annotation {
            pdb::BinaryAnnotation::ChangeCodeOffsetBase(value) => base = value,
            pdb::BinaryAnnotation::CodeOffset(offset)
            | pdb::BinaryAnnotation::ChangeCodeOffset(offset)
            | pdb::BinaryAnnotation::ChangeCodeOffsetAndLineOffset(offset, _)
            | pdb::BinaryAnnotation::ChangeCodeLengthAndCodeOffset(_, offset) => return Some(base + offset),
            _ => {}
        }
    }
    None
}

impl crate::Binary {
    /// The calls inlined directly into `function`. Read from the PDB;
    /// DWARF's inlined subroutines aren't read (none, then).
    pub fn inlined(&self, function: &crate::Function) -> Vec<Inlined> {
        match &self.debug {
            crate::binary::DebugInfo::Pdb(pdb) => pdb_inlined(pdb, self.image_base, function.addr).unwrap_or_default(),
            _ => Vec::new(),
        }
    }
}
