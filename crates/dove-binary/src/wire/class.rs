//! `read_class`: one C++ class — its bases, derived classes, vtables with
//! their slots, and the functions that construct and destroy it.
//!
//! Names, bases and slot values are read from RTTI and symbols (observed);
//! tables found only from code that stores their address, constructors
//! and destructors without symbols and `Class::slot_N` names are inferred.

use serde_json::{Value, json};

use super::common::{Status, parse_address, parse_rows, reply_message};
use super::text;

/// Slots read per vtable per call (the engine allows 1024).
pub const SLOT_PAGE: usize = 1024;

/// `read_class` arguments: `class` by name, raw name or `0x` address, its
/// tables' slots from `slot_offset`.
pub fn arguments(binary_id: &str, class: &str, slot_offset: usize) -> Value {
    json!({"binary_id": binary_id, "class": class, "slot_offset": slot_offset, "slot_limit": SLOT_PAGE, "detail": "full"})
}

/// A direct or indirect base.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Base {
    pub name: String,
    pub offset: Option<i64>,
    pub is_virtual: bool,
    /// A direct base (not one of a base's).
    pub direct: bool,
}

/// One slot of a vtable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Slot {
    pub index: usize,
    /// Bytes from the address point.
    pub offset: u64,
    /// The function the slot points to.
    pub target: Option<u64>,
    /// `Class::slot_N` when inferred.
    pub name: String,
    /// The name is a symbol's (observed), not inferred.
    pub named_by_symbol: bool,
    /// A pure virtual function (`_purecall`).
    pub pure: bool,
    /// An import (the slot points into another module).
    pub import: Option<String>,
}

impl Slot {
    fn parse(value: &Value) -> Option<Slot> {
        Some(Slot {
            index: value["index"].as_u64()? as usize,
            offset: parse_address(&value["offset"]).or_else(|| value["offset"].as_u64()).unwrap_or(0),
            target: parse_address(&value["target"]),
            name: text::label(value["name"].as_str().unwrap_or("")),
            named_by_symbol: value["name_source"].as_str() == Some("symbol"),
            pure: value["pure"].as_bool().unwrap_or(false),
            import: match &value["import"] {
                Value::String(name) => Some(text::label(name)),
                Value::Object(import) => import.get("name").and_then(Value::as_str).map(text::label),
                _ => None,
            },
        })
    }
}

/// One virtual table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VTable {
    /// The address point.
    pub address: u64,
    /// The subobject it serves (0: the primary table).
    pub offset: i64,
    pub slot_count: usize,
    pub slots: Vec<Slot>,
    /// Slots left to read from here.
    pub next_slot_offset: Option<usize>,
    /// Found only from code storing its address (no RTTI).
    pub inferred: bool,
    /// Functions that store its address.
    pub stored_by: Vec<u64>,
}

impl VTable {
    fn parse(value: &Value) -> Option<VTable> {
        let (slots, _) = parse_rows(value["slots"].as_array().map_or(&[], Vec::as_slice), Slot::parse);
        Some(VTable {
            address: parse_address(&value["address"])?,
            offset: value["offset"].as_i64().unwrap_or(0),
            slot_count: value["slot_count"].as_u64().map_or(slots.len(), |count| count as usize),
            slots,
            next_slot_offset: value["next_slot_offset"].as_u64().map(|offset| offset as usize),
            inferred: value["source"].as_str() == Some("vtable_store"),
            stored_by: value["stored_by"].as_array().map(|rows| rows.iter().filter_map(parse_address).collect()).unwrap_or_default(),
        })
    }

    /// The slot whose function is `target`, if any.
    pub fn slot_of(&self, target: u64) -> Option<&Slot> {
        self.slots.iter().find(|slot| slot.target == Some(target))
    }
}

/// A constructor, destructor or method.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member {
    pub address: u64,
    /// Its symbol, when it has one.
    pub name: Option<String>,
    /// Found from a function that writes the class's vtable, not named.
    pub inferred: bool,
}

impl Member {
    fn parse(value: &Value) -> Option<Member> {
        Some(Member {
            address: parse_address(&value["address"]).or_else(|| parse_address(value))?,
            name: value["name"].as_str().map(text::label),
            inferred: value["inferred"].as_bool().unwrap_or(value["source"].as_str() == Some("vtable_store")),
        })
    }
}

/// One class, as `read_class` reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Class {
    pub name: String,
    pub raw_name: Option<String>,
    /// `msvc_rtti`, `itanium_rtti`, `vtable_store`.
    pub source: Option<String>,
    /// A table without RTTI: no class names it.
    pub inferred: bool,
    pub bases: Vec<Base>,
    pub derived: Vec<String>,
    pub vtables: Vec<VTable>,
    pub constructors: Vec<Member>,
    pub destructors: Vec<Member>,
    pub methods: Vec<Member>,
    /// The type descriptor (MSVC) or typeinfo (Itanium).
    pub type_info: Option<u64>,
    /// The engine's word on an inferred record.
    pub note: Option<String>,
}

impl Class {
    /// Bases this class derives from directly.
    pub fn direct_bases(&self) -> impl Iterator<Item = &Base> {
        self.bases.iter().filter(|base| base.direct)
    }

    /// Slots of all its tables.
    pub fn virtual_functions(&self) -> usize {
        self.vtables.iter().map(|table| table.slot_count).sum()
    }
}

/// A `read_class` reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClassReply {
    Found(Box<Class>),
    /// No such class, with the engine's word.
    Missing(String),
}

impl ClassReply {
    pub fn parse(reply: &Value) -> Result<ClassReply, String> {
        match Status::parse(&reply["status"]) {
            Status::NotFound => return Ok(ClassReply::Missing(reply_message(reply, "No such class in this file."))),
            status if status.has_answer() => {}
            _ => return Err(reply_message(reply, "The class could not be read.")),
        }
        let class = &reply["class"];
        let name = class["name"].as_str().filter(|name| name.len() <= text::MAX_VALUE_BYTES).ok_or("The class answer has no name.")?;
        let members = |key: &str| parse_rows(class[key].as_array().map_or(&[], Vec::as_slice), Member::parse).0;
        let bases = class["bases"]
            .as_array()
            .map(|bases| {
                bases
                    .iter()
                    .filter_map(|base| {
                        Some(Base {
                            name: text::label(base["name"].as_str()?),
                            offset: base["offset"].as_i64(),
                            is_virtual: base["virtual"].as_bool().unwrap_or(false),
                            direct: base["direct"].as_bool().unwrap_or(true),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(ClassReply::Found(Box::new(Class {
            name: name.to_owned(),
            raw_name: class["raw_name"].as_str().map(text::label),
            source: class["source"].as_str().map(text::label),
            inferred: class["inferred"].as_bool().unwrap_or(false) || class["source"].as_str() == Some("vtable_store"),
            bases,
            derived: class["derived"]
                .as_array()
                .map(|rows| rows.iter().filter_map(Value::as_str).map(text::label).collect())
                .unwrap_or_default(),
            vtables: parse_rows(class["vtables"].as_array().map_or(&[], Vec::as_slice), VTable::parse).0,
            constructors: members("constructors"),
            destructors: members("destructors"),
            methods: members("methods"),
            type_info: parse_address(&class["evidence"]["type_info"]).or_else(|| parse_address(&class["type_info"])),
            note: class["note"].as_str().map(text::label),
        })))
    }
}

impl Class {
    /// Add the slots of a later page (`slot_offset` > 0) to the tables.
    pub fn append_slots(&mut self, page: Class) {
        for table in page.vtables {
            if let Some(mine) = self.vtables.iter_mut().find(|mine| mine.address == table.address) {
                let known = mine.slots.last().map_or(0, |slot| slot.index + 1);
                mine.slots.extend(table.slots.into_iter().filter(|slot| slot.index >= known));
                mine.next_slot_offset = table.next_slot_offset;
            }
        }
    }

    /// Where the next slot page starts, if a table has more.
    pub fn next_slot_offset(&self) -> Option<usize> {
        self.vtables.iter().filter_map(|table| table.next_slot_offset).min()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `read_class std::exception detail:full`, hand-written in the engine's shape.
    fn exception() -> Value {
        json!({
            "abi": "msvc", "status": "complete",
            "class": {
                "bases": [], "derived": ["std::bad_alloc"], "kind": "single", "methods": [],
                "constructors": [{"address": "0x180002630", "inferred": true, "source": "vtable_store"},
                                 {"address": "0x180002698", "inferred": true, "source": "vtable_store"}],
                "destructors": [{"address": "0x180002760", "inferred": true, "source": "vtable_store"}],
                "evidence": {"hierarchy": "0x18002e3a8", "type_info": "0x180034370"},
                "name": "std::exception", "raw_name": ".?AVexception@std@@", "source": "msvc_rtti",
                "vtables": [{"address": "0x180029018", "end": "next_table", "next_slot_offset": null, "offset": 0, "slot_count": 2,
                    "source": "msvc_rtti", "stored_by": ["0x180002630", "0x180002698"],
                    "slots": [
                        {"index": 0, "name": "std::exception::slot_0", "name_source": "inferred", "offset": "0x0", "target": "0x180002760"},
                        {"index": 1, "name": "std::exception::slot_1", "name_source": "inferred", "offset": "0x8", "target": "0x180002800"}]}]
            }
        })
    }

    #[test]
    fn a_class_reads_its_tables_and_members() {
        let ClassReply::Found(class) = ClassReply::parse(&exception()).unwrap() else { panic!("found") };
        assert_eq!(
            (class.name.as_str(), class.type_info, class.derived.as_slice()),
            ("std::exception", Some(0x1_8003_4370), &["std::bad_alloc".to_owned()][..])
        );
        let table = &class.vtables[0];
        assert_eq!(
            (table.address, table.slot_count, table.slots[1].offset, table.slots[1].target),
            (0x1_8002_9018, 2, 8, Some(0x1_8000_2800))
        );
        assert!(!table.slots[0].named_by_symbol && !table.inferred);
        assert_eq!(table.slot_of(0x1_8000_2760).map(|slot| slot.index), Some(0));
        assert_eq!((class.constructors.len(), class.destructors[0].address, class.virtual_functions()), (2, 0x1_8000_2760, 2));
        assert!(class.constructors[0].inferred);
        assert_eq!(class.next_slot_offset(), None);
    }

    #[test]
    fn a_table_without_rtti_and_a_missing_class() {
        let ClassReply::Found(table) = ClassReply::parse(&json!({"status": "complete", "class": {
            "inferred": true, "name": "vtable_140029090", "note": "A table of code pointers whose address code stores; no RTTI names its class.",
            "source": "vtable_store",
            "vtables": [{"address": "0x180029090", "offset": 0, "slot_count": 5, "source": "vtable_store", "next_slot_offset": 1,
                "slots": [{"index": 0, "name": "_purecall", "name_source": "symbol", "offset": "0x0", "target": "0x180002940"}]}]}}))
        .unwrap() else {
            panic!("found")
        };
        assert!(table.inferred && table.vtables[0].inferred && table.vtables[0].slots[0].named_by_symbol);
        assert_eq!(table.next_slot_offset(), Some(1));
        let missing = ClassReply::parse(&json!({"status": "not_found", "message": "No class named nope."})).unwrap();
        assert_eq!(missing, ClassReply::Missing("No class named nope.".to_owned()));
        assert!(ClassReply::parse(&json!({"status": "failed", "message": "x"})).is_err());
    }

    #[test]
    fn later_slot_pages_join_their_tables() {
        let page = |from: usize, next: Option<usize>| {
            let slots: Vec<Value> =
                (from..from + 2).map(|ix| json!({"index": ix, "offset": ix * 8, "target": format!("0x{:x}", 0x1000 + ix)})).collect();
            json!({"status": "complete", "class": {"name": "type_info", "vtables": [{"address": "0x180029060", "slot_count": 4, "next_slot_offset": next, "slots": slots}]}})
        };
        let ClassReply::Found(mut class) = ClassReply::parse(&page(0, Some(2))).unwrap() else { panic!() };
        let ClassReply::Found(more) = ClassReply::parse(&page(2, None)).unwrap() else { panic!() };
        class.append_slots(*more);
        assert_eq!(class.vtables[0].slots.iter().map(|slot| slot.index).collect::<Vec<_>>(), [0, 1, 2, 3]);
        assert_eq!(class.next_slot_offset(), None);
        assert_eq!(arguments("b", "type_info", 2)["slot_offset"], 2);
    }
}
