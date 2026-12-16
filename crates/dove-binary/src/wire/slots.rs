//! Calls through one vtable slot (B5, "Calls through slot 1"). No tool
//! lists them, so they are derived:
//!
//! 1. Candidate sites: `search_instructions` for the slot's load and call,
//!    `call [reg+K]` (`jmp` for a tail call), and the Control Flow Guard
//!    forms that load the slot then call the dispatcher (`mov reg, [reg+K]`,
//!    at most one instruction, then a call), where K is the slot's offset.
//! 2. Each candidate's function is decompiled: the decompiler's class facts
//!    (`classes.virtual_calls`, read from the function's data flow) say
//!    which indirect calls go through a vtable slot, which slot, and, when
//!    the object's vtable is known, its class (`classes.unresolved` when it
//!    is not).
//! 3. A site is kept when a virtual call through the same slot follows the
//!    candidate's load within a few instructions: it loads from this table
//!    when its class is one whose table is this one (the class, a class
//!    deriving from it), and from an unknown table otherwise. A call
//!    resolved to another class is dropped.
//!
//! The load and call instructions are observed; the slot, the class and
//! which function holds a site are inferred, and the pane says so.

use serde_json::{Value, json};

use super::common::{BinaryRef, parse_address};
use super::text;

/// Hits per `search_instructions` page (the most the tool returns).
pub const PAGE: usize = 256;
/// How far after a candidate's load (bytes) its call may sit: the load,
/// at most a couple of argument moves, then the call.
const CALL_REACH: u64 = 24;

/// The slot asked about.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Slot {
    /// The slot's index in its table (0 is the first).
    pub index: u32,
    /// The size of a table entry: 8 on a 64-bit image, 4 on a 32-bit one.
    pub entry_size: u32,
    /// The classes whose objects use this table: the class and the ones
    /// deriving from it (a derived object's table starts with the base's
    /// slots).
    pub classes: Vec<String>,
    /// AArch64 code (`ldr` then `blr`) instead of x86.
    pub aarch64: bool,
}

impl Slot {
    /// The slot's byte offset in its table.
    pub fn offset(&self) -> u64 {
        u64::from(self.index) * u64::from(self.entry_size)
    }

    /// The instruction patterns whose hits may call through the slot.
    pub fn patterns(&self) -> Vec<String> {
        let disp = format!("mem:disp={:#x}", self.offset());
        if self.aarch64 {
            return vec![format!("ldr reg, {disp}; blr reg"), format!("ldr reg, {disp}; br reg")];
        }
        let wide = if self.entry_size == 8 { "r64" } else { "r32" };
        vec![format!("call {disp}"), format!("jmp {disp}"), format!("mov {wide}, {disp}; call"), format!("mov {wide}, {disp}; *; call")]
    }

    /// The `search_instructions` arguments of one page of `pattern`.
    pub fn arguments(binary: &BinaryRef, pattern: &str, cursor: Option<&str>) -> Value {
        let mut arguments = json!({"pattern": pattern, "limit": PAGE, "build_functions": true});
        if let Some(cursor) = cursor {
            arguments["cursor"] = json!(cursor);
        }
        binary.insert(&mut arguments);
        arguments
    }
}

/// An indirect call the decompiler tied to a vtable slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VirtualCall {
    /// The call instruction.
    pub site: u64,
    pub slot: u32,
    /// The object's class, when its vtable is known.
    pub class: Option<String>,
    /// The class is known exactly (a vtable stored into the object, or its
    /// constructor called), not only the static type.
    pub dynamic: bool,
}

/// The virtual calls of a `decompile` reply: resolved ones with their
/// class, then the ones whose object's class is not known.
pub fn virtual_calls(reply: &Value) -> Vec<VirtualCall> {
    let classes = &reply["classes"];
    let mut calls: Vec<VirtualCall> = classes["virtual_calls"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| {
            Some(VirtualCall {
                site: parse_address(&row["site"])?,
                slot: u32::try_from(row["slot"].as_u64()?).ok()?,
                class: row["class"].as_str().filter(|class| *class != "unknown").map(text::label),
                dynamic: row["dynamic"].as_bool() == Some(true),
            })
        })
        .collect();
    calls.extend(classes["unresolved"].as_array().into_iter().flatten().filter_map(|row| {
        Some(VirtualCall {
            site: parse_address(&row["site"])?,
            slot: u32::try_from(row["slot"].as_u64()?).ok()?,
            class: None,
            dynamic: false,
        })
    }));
    calls
}

/// What a site's call is known to load from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tie {
    /// An object of the table's class (or one deriving from it).
    Table,
    /// An object whose class is not known here.
    Unknown,
}

/// A call through the slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotSite {
    /// The call instruction.
    pub site: u64,
    pub tie: Tie,
    pub class: Option<String>,
}

/// The calls through `slot` among one function's virtual calls, given the
/// candidate loads the search found in it (addresses of the first matched
/// instruction). Sorted: the table's first, then by address.
pub fn sites(slot: &Slot, candidates: &[u64], calls: &[VirtualCall]) -> Vec<SlotSite> {
    let mut sites: Vec<SlotSite> = calls
        .iter()
        .filter(|call| call.slot == slot.index)
        .filter(|call| candidates.iter().any(|&load| load <= call.site && call.site - load <= CALL_REACH))
        .filter_map(|call| {
            let tie = match &call.class {
                Some(class) if slot.classes.iter().any(|known| known == class) => Tie::Table,
                Some(_) => return None,
                None => Tie::Unknown,
            };
            Some(SlotSite { site: call.site, tie, class: call.class.clone() })
        })
        .collect();
    sites.sort_by_key(|site| (site.tie, site.site));
    sites.dedup_by_key(|site| site.site);
    sites
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot() -> Slot {
        Slot { index: 3, entry_size: 8, classes: vec!["CEditorWindow".into(), "CSaveDialog".into()], aarch64: false }
    }

    #[test]
    fn the_patterns_name_the_slot_offset() {
        let patterns = slot().patterns();
        assert_eq!(patterns[0], "call mem:disp=0x18");
        assert!(patterns.contains(&"mov r64, mem:disp=0x18; *; call".to_owned()));
        let arm = Slot { index: 1, entry_size: 8, classes: Vec::new(), aarch64: true };
        assert_eq!(arm.patterns()[0], "ldr reg, mem:disp=0x8; blr reg");
        let arguments = Slot::arguments(&BinaryRef::Id("ab".into()), "call mem:disp=0x18", Some("c1"));
        assert_eq!(arguments["cursor"], "c1");
        assert_eq!(arguments["limit"], PAGE);
    }

    /// A synthetic `decompile` reply's `classes`: resolved virtual calls and
    /// three whose object's class is not known.
    #[test]
    fn calls_after_a_slot_load_are_kept_and_tied_to_the_table_when_the_class_is_its() {
        let reply = json!({"classes": {
            "applied": true,
            "virtual_calls": [
                {"site": "0x180007900", "class": "CSaveDialog", "slot": 3, "dynamic": true},
                {"site": "0x180007950", "class": "COther", "slot": 3, "dynamic": true},
                {"site": "0x180007990", "class": "CEditorWindow", "slot": 4}
            ],
            "unresolved": [{"site": "0x1800077ef", "slot": 3}, {"site": "0x1800077ae", "slot": 4}, {"site": "0x180007845", "slot": 3}]
        }});
        let calls = virtual_calls(&reply);
        assert_eq!(calls.len(), 6);
        assert_eq!(calls[0].class.as_deref(), Some("CSaveDialog"));
        assert!(calls[0].dynamic);
        // The search found the slot loads `mov rax,[rax+18h]` just before
        // 0x1800077ef and 0x180007900, and one far from any call.
        let candidates = [0x1_8000_77eb, 0x1_8000_78fc, 0x1_8000_7950 - 0x40, 0x1_8000_7841];
        let sites = sites(&slot(), &candidates, &calls);
        let found: Vec<(u64, Tie)> = sites.iter().map(|site| (site.site, site.tie)).collect();
        assert_eq!(found, [(0x1_8000_7900, Tie::Table), (0x1_8000_77ef, Tie::Unknown), (0x1_8000_7845, Tie::Unknown)]);
    }

    #[test]
    fn a_reply_without_class_facts_has_no_virtual_calls() {
        assert!(virtual_calls(&json!({"lines": []})).is_empty());
        assert!(sites(&slot(), &[0x1000], &[]).is_empty());
    }
}
