//! The Class document's words, without a window: the bar's line, the
//! inheritance chain, what each vtable slot is, and where objects of the
//! class are made.

use dove_binary::wire::class::{Class, Slot, VTable};

fn counted(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// The bar's line after the name: "class · type information at
/// 0x18002f3a8 · 1 base · 2 virtual functions".
pub fn header_detail(class: &Class) -> String {
    let mut words = vec!["class".to_owned()];
    match (class.type_info, class.inferred) {
        (Some(address), _) => words.push(format!("type information at 0x{address:x}")),
        (None, true) => words.push("no type information, found from code that stores its table".to_owned()),
        (None, false) => {}
    }
    let bases = class.direct_bases().count();
    if bases > 0 {
        words.push(counted(bases, "base", "bases"));
    }
    words.push(counted(class.virtual_functions(), "virtual function", "virtual functions"));
    words.join(" · ")
}

/// The chain of classes the class derives from along its primary base,
/// the root first and the class last. RTTI lists a class's bases depth
/// first from the class, so the ones at offset 0 are that chain.
pub fn inherit_chain(class: &Class) -> Vec<String> {
    let mut chain: Vec<String> =
        class.bases.iter().filter(|base| !base.is_virtual && base.offset.unwrap_or(0) == 0).map(|base| base.name.clone()).collect();
    chain.reverse();
    chain.push(class.name.clone());
    chain
}

/// The primary base whose table the class's first table extends.
pub fn primary_base(class: &Class) -> Option<&str> {
    class.direct_bases().find(|base| !base.is_virtual && base.offset.unwrap_or(0) == 0).map(|base| base.name.as_str())
}

/// What a slot is: pure, imported, the class's destructor, or how it
/// stands against the same slot of the primary base's table
/// (`base`: its name and table).
pub fn slot_note(class: &Class, table: &VTable, slot: &Slot, base: Option<(&str, &VTable)>) -> String {
    if slot.pure {
        return "pure virtual".to_owned();
    }
    if let Some(import) = &slot.import {
        return format!("imported: {import}");
    }
    let destructor = slot.target.is_some_and(|target| class.destructors.iter().any(|member| member.address == target));
    let base_slot = base
        .filter(|_| table.offset == 0)
        .and_then(|(name, base)| Some((name, base.slots.iter().find(|other| other.index == slot.index)?)));
    let against = match base_slot {
        Some((_, other)) if other.target == slot.target => {
            Some(format!("inherited from {}", other.name.rsplit_once("::slot_").map_or(other.name.as_str(), |(class, _)| class)))
        }
        Some((_, other)) => Some(format!("replaces {}", other.name)),
        None if base.is_some() && table.offset == 0 => Some("new in this class".to_owned()),
        None => None,
    };
    match (destructor, against) {
        (true, Some(against)) => format!("destructor, {against}"),
        (true, None) => "destructor, inferred from the code that writes this table".to_owned(),
        (false, Some(against)) => against,
        (false, None) if slot.named_by_symbol => slot.name.clone(),
        (false, None) => String::new(),
    }
}

/// Where objects of the class are made: its constructors, else (a table
/// without RTTI) the functions that store the table's address; and
/// whether that is inferred.
pub fn made_at(class: &Class) -> (Vec<u64>, bool) {
    if !class.constructors.is_empty() {
        let inferred = class.constructors.iter().all(|member| member.inferred);
        return (class.constructors.iter().map(|member| member.address).collect(), inferred);
    }
    let mut seen = std::collections::HashSet::new();
    let stored = class
        .vtables
        .iter()
        .flat_map(|table| table.stored_by.iter().copied())
        .filter(|address| !class.destructors.iter().any(|member| member.address == *address) && seen.insert(*address))
        .collect();
    (stored, true)
}

/// The line under "Made at".
pub fn made_at_text(count: usize, inferred: bool) -> String {
    match (count, inferred) {
        (1, true) => "1 function stores this table's address into a new object. It is likely the constructor.".to_owned(),
        (n, true) => format!("{n} functions store this table's address into a new object. They are likely the constructors."),
        (1, false) => "1 function is named as its constructor.".to_owned(),
        (n, false) => format!("{n} functions are named as its constructors."),
    }
}

/// A function's name, or `sub_` and its address.
pub fn function_label(name: Option<&str>, address: u64) -> String {
    name.map_or_else(|| format!("sub_{address:x}"), str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dove_binary::wire::class::ClassReply;
    use serde_json::json;
    use std::prelude::rust_2024::test;

    fn parse(reply: serde_json::Value) -> Class {
        match ClassReply::parse(&reply).unwrap() {
            ClassReply::Found(class) => *class,
            ClassReply::Missing(message) => panic!("{message}"),
        }
    }

    /// A std::bad_array_new_length and std::exception, as
    /// `read_class` reads them.
    fn derived() -> Class {
        parse(json!({"status": "complete", "class": {
            "name": "std::bad_array_new_length", "source": "msvc_rtti", "evidence": {"type_info": "0x180034398"},
            "bases": [{"name": "std::bad_alloc", "offset": 0, "direct": true}, {"name": "std::exception", "offset": 0, "direct": false}],
            "constructors": [{"address": "0x1800026c4", "inferred": true, "source": "vtable_store"}],
            "destructors": [{"address": "0x180002760", "inferred": true}],
            "vtables": [{"address": "0x180029048", "offset": 0, "slot_count": 3, "slots": [
                {"index": 0, "name": "std::bad_array_new_length::slot_0", "name_source": "inferred", "offset": "0x0", "target": "0x180002760"},
                {"index": 1, "name": "std::bad_array_new_length::slot_1", "name_source": "inferred", "offset": "0x8", "target": "0x180002900"},
                {"index": 2, "name": "std::bad_array_new_length::slot_2", "name_source": "inferred", "offset": "0x10", "target": "0x180002990"}]}]
        }}))
    }

    fn base() -> Class {
        parse(
            json!({"status": "complete", "class": {"name": "std::bad_alloc", "vtables": [{"address": "0x180029030", "slot_count": 2, "slots": [
            {"index": 0, "name": "std::bad_alloc::slot_0", "offset": "0x0", "target": "0x180002760"},
            {"index": 1, "name": "std::bad_alloc::slot_1", "offset": "0x8", "target": "0x180002800"}]}]}}),
        )
    }

    #[test]
    fn the_bar_and_the_chain() {
        let class = derived();
        assert_eq!(header_detail(&class), "class · type information at 0x180034398 · 1 base · 3 virtual functions");
        assert_eq!(inherit_chain(&class), ["std::exception", "std::bad_alloc", "std::bad_array_new_length"]);
        assert_eq!(primary_base(&class), Some("std::bad_alloc"));
        let table = parse(json!({"status": "complete", "class": {"name": "vtable_140029090", "inferred": true, "source": "vtable_store",
            "vtables": [{"address": "0x180029090", "slot_count": 5, "stored_by": ["0x1800041f0", "0x180004230", "0x1800041f0"], "slots": []}]}}));
        assert_eq!(header_detail(&table), "class · no type information, found from code that stores its table · 5 virtual functions");
        assert_eq!(inherit_chain(&table), ["vtable_140029090"]);
        let (made, inferred) = made_at(&table);
        assert_eq!((made, inferred), (vec![0x1_8000_41f0, 0x1_8000_4230], true));
    }

    #[test]
    fn slots_stand_against_the_base_table() {
        let class = derived();
        let base = base();
        let base = Some(("std::bad_alloc", &base.vtables[0]));
        let table = &class.vtables[0];
        let notes: Vec<String> = table.slots.iter().map(|slot| slot_note(&class, table, slot, base)).collect();
        assert_eq!(notes, ["destructor, inherited from std::bad_alloc", "replaces std::bad_alloc::slot_1", "new in this class"]);
        assert_eq!(slot_note(&class, table, &table.slots[1], None), "");
        let (made, inferred) = made_at(&class);
        assert_eq!(
            made_at_text(made.len(), inferred),
            "1 function stores this table's address into a new object. It is likely the constructor."
        );
        assert_eq!(made_at_text(4, true), "4 functions store this table's address into a new object. They are likely the constructors.");
        assert_eq!(function_label(None, 0x1_8001_7a20), "sub_180017a20");
    }
}
