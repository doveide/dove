//! Class lists: C++ classes from RTTI (MSVC or Itanium) and vtables found
//! from code that stores their address (`list_classes`); Objective-C
//! classes and Swift types of a Mach-O image (`metadata`).
//!
//! Names, bases, table addresses and slot counts are observed; where a
//! table ends, `vtable_store` tables and constructors without symbols are
//! inferred.

use serde_json::{Value, json};

use super::common::{Status, parse_address, parse_rows, reply_message};
use super::text;

/// Classes a `list_classes` page (the engine allows 500).
pub const CLASS_PAGE: usize = 200;
/// Rows a `metadata` list page (the engine allows 256).
pub const META_PAGE: usize = 256;

/// Where classes come from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ClassSource {
    #[default]
    Cpp,
    Objc,
    Swift,
}

impl ClassSource {
    pub const ALL: [ClassSource; 3] = [ClassSource::Cpp, ClassSource::Objc, ClassSource::Swift];

    pub fn label(self) -> &'static str {
        match self {
            ClassSource::Cpp => "C++",
            ClassSource::Objc => "Objective-C",
            ClassSource::Swift => "Swift",
        }
    }

    /// What the list's provenance line says.
    pub fn provenance(self) -> &'static str {
        match self {
            ClassSource::Cpp => {
                "Names, bases, table addresses and slot values are read from RTTI and symbols. Where a table ends, tables found from code \
                 that stores their address, constructors without symbols and slot names are inferred."
            }
            ClassSource::Objc | ClassSource::Swift => {
                "Names, selectors, type encodings, fields and tables are read from the image's metadata. That a method IMP or an access \
                 function starts a function is inferred."
            }
        }
    }

    /// The tool of a list page.
    pub fn tool(self) -> &'static str {
        match self {
            ClassSource::Cpp => "list_classes",
            ClassSource::Objc | ClassSource::Swift => "metadata",
        }
    }

    /// The arguments of one list page, names containing `filter`.
    pub fn list_arguments(self, binary_id: &str, filter: &str, offset: usize) -> Value {
        let mut arguments = match self {
            ClassSource::Cpp => json!({"binary_id": binary_id, "offset": offset, "limit": CLASS_PAGE, "detail": "full"}),
            ClassSource::Objc => json!({"binary_id": binary_id, "kind": "classes", "offset": offset, "limit": META_PAGE, "methods": 0}),
            ClassSource::Swift => json!({"binary_id": binary_id, "kind": "swift_types", "offset": offset, "limit": META_PAGE}),
        };
        let filter = filter.trim();
        if !filter.is_empty() {
            arguments[if self == ClassSource::Cpp { "query" } else { "filter" }] = json!(filter);
        }
        arguments
    }
}

/// A direct base (C++) or the superclass (Objective-C).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BaseRef {
    /// As a label.
    pub name: String,
    /// Offset of the base subobject (C++); negative for a virtual base's
    /// offset slot.
    pub offset: Option<i64>,
    pub is_virtual: bool,
}

/// One class of a list, from any source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClassRow {
    pub source: ClassSource,
    /// Exact name, for lookups and copying.
    pub name: String,
    display_name: Option<String>,
    /// The engine's kind: `class`, `si_class`, `vmi_class` (C++); `struct`,
    /// `enum`, `class` (Swift).
    pub kind: Option<String>,
    /// Where the row comes from (`itanium_rtti`, `msvc_rtti`, `vtable_store`, ...).
    pub origin: Option<String>,
    /// The row is inferred (a vtable found only from code).
    pub inferred: bool,
    pub bases: Vec<BaseRef>,
    pub vtables: usize,
    pub slots: usize,
    pub derived: usize,
    /// Objective-C methods (instance and class) or Swift vtable entries.
    pub methods: Option<usize>,
    /// Objective-C ivars or Swift fields.
    pub fields: Option<usize>,
    /// The first vtable or the typeinfo (C++), the class object
    /// (Objective-C) or the type descriptor (Swift).
    pub address: Option<u64>,
    /// The engine read the record only in part.
    pub partial: bool,
}

impl ClassRow {
    /// The name for a label (escaped).
    pub fn display_name(&self) -> &str {
        self.display_name.as_deref().unwrap_or(&self.name)
    }

    fn names(name: &str) -> Option<(String, Option<String>)> {
        if name.len() > text::MAX_VALUE_BYTES {
            return None;
        }
        let label = text::label(name);
        Some((name.to_owned(), (name != label).then_some(label)))
    }

    fn parse_cpp(row: &Value) -> Option<ClassRow> {
        let (name, display_name) = ClassRow::names(row["name"].as_str()?)?;
        let origin = row["source"].as_str().map(text::label);
        let vtable = row["vtable_list"].as_array().and_then(|tables| tables.first()).and_then(|table| parse_address(&table["address"]));
        Some(ClassRow {
            source: ClassSource::Cpp,
            display_name,
            inferred: origin.as_deref() == Some("vtable_store"),
            name,
            kind: row["kind"].as_str().map(text::label),
            origin,
            bases: row["bases"].as_array().map(|bases| bases.iter().filter_map(parse_base).collect()).unwrap_or_default(),
            vtables: count(&row["vtables"]),
            slots: count(&row["slots"]),
            derived: count(&row["derived"]),
            methods: None,
            fields: None,
            address: vtable.or_else(|| parse_address(&row["type_info"])).or_else(|| parse_address(&row["type_descriptor"])),
            partial: false,
        })
    }

    fn parse_objc(row: &Value) -> Option<ClassRow> {
        let (name, display_name) = ClassRow::names(row["name"].as_str()?)?;
        let methods = row["instance_methods"].as_u64().unwrap_or(0).saturating_add(row["class_methods"].as_u64().unwrap_or(0));
        let superclass = match &row["superclass"] {
            Value::String(name) => Some(text::label(name)),
            other => other["name"].as_str().map(text::label),
        };
        Some(ClassRow {
            source: ClassSource::Objc,
            display_name,
            name,
            kind: Some(if row["swift_class"].as_bool() == Some(true) { "swift class" } else { "class" }.to_owned()),
            origin: Some("objc".to_owned()),
            inferred: false,
            bases: superclass.map(|name| BaseRef { name, offset: None, is_virtual: false }).into_iter().collect(),
            vtables: 0,
            slots: 0,
            derived: 0,
            methods: Some(methods as usize),
            fields: row["ivars"].as_u64().map(|count| count as usize),
            address: parse_address(&row["address"]),
            partial: record_partial(row),
        })
    }

    fn parse_swift(row: &Value) -> Option<ClassRow> {
        let (name, display_name) = ClassRow::names(row["name"].as_str().or_else(|| row["qualified_name"].as_str())?)?;
        Some(ClassRow {
            source: ClassSource::Swift,
            display_name,
            name,
            kind: row["kind"].as_str().map(text::label),
            origin: Some("swift".to_owned()),
            inferred: false,
            bases: Vec::new(),
            vtables: 0,
            slots: 0,
            derived: 0,
            methods: row["vtable_entries"].as_u64().map(|count| count as usize),
            fields: row["fields"].as_u64().map(|count| count as usize),
            address: parse_address(&row["descriptor"]),
            partial: record_partial(row),
        })
    }

    /// The row's one-line summary: bases or the superclass, then counts.
    /// "Animal · 1 vtable, 8 slots", "NSObject · 7 methods, 3 ivars".
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if !self.bases.is_empty() {
            let bases: Vec<String> = self
                .bases
                .iter()
                .take(8)
                .map(|base| if base.is_virtual { format!("virtual {}", base.name) } else { base.name.clone() })
                .collect();
            parts.push(bases.join(", "));
        }
        let counts: Vec<String> = match self.source {
            ClassSource::Cpp => {
                let mut counts = Vec::new();
                if self.vtables > 0 {
                    counts.push(counted(self.vtables, "vtable", "vtables"));
                    counts.push(counted(self.slots, "slot", "slots"));
                }
                if self.derived > 0 {
                    counts.push(format!("{} derived", self.derived));
                }
                counts
            }
            ClassSource::Objc => [self.methods.map(|n| counted(n, "method", "methods")), self.fields.map(|n| counted(n, "ivar", "ivars"))]
                .into_iter()
                .flatten()
                .collect(),
            ClassSource::Swift => [
                self.kind.clone(),
                self.fields.filter(|&n| n > 0).map(|n| counted(n, "field", "fields")),
                self.methods.filter(|&n| n > 0).map(|n| counted(n, "vtable entry", "vtable entries")),
            ]
            .into_iter()
            .flatten()
            .collect(),
        };
        if !counts.is_empty() {
            parts.push(counts.join(", "));
        }
        parts.join(" · ")
    }

    /// What the engine's kind means, for the row's tooltip.
    pub fn kind_text(&self) -> Option<String> {
        let kind = self.kind.as_deref()?;
        Some(match (self.source, kind) {
            (ClassSource::Cpp, "class") => "Class without bases (RTTI)".to_owned(),
            (ClassSource::Cpp, "si_class") => "Class with one public base (RTTI)".to_owned(),
            (ClassSource::Cpp, "vmi_class") => "Class with several or virtual bases (RTTI)".to_owned(),
            (ClassSource::Cpp, _) if self.inferred => {
                "A vtable without RTTI, found from code that stores its address (inferred)".to_owned()
            }
            (_, other) => sentence_case(&other.replace('_', " ")),
        })
    }
}

fn counted(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

fn sentence_case(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

fn record_partial(row: &Value) -> bool {
    row["status"].as_str().is_some_and(|status| status != "complete")
}

fn count(value: &Value) -> usize {
    match value {
        Value::Array(items) => items.len(),
        other => other.as_u64().unwrap_or(0) as usize,
    }
}

fn parse_base(base: &Value) -> Option<BaseRef> {
    let name = base["name"].as_str().filter(|name| name.len() <= text::MAX_VALUE_BYTES)?;
    Some(BaseRef { name: text::label(name), offset: base["offset"].as_i64(), is_virtual: base["virtual"].as_bool().unwrap_or(false) })
}

/// One page of a class list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClassPage {
    pub status: Status,
    pub rows: Vec<ClassRow>,
    /// Malformed rows left out.
    pub skipped: usize,
    pub total: Option<usize>,
    pub next_offset: Option<usize>,
    /// Vtables found (`list_classes`), with or without RTTI.
    pub vtables: Option<usize>,
    /// The engine's word on an empty or partial answer ("No RTTI was found…").
    pub note: Option<String>,
    /// Why there is no answer (unsupported, not found).
    pub message: Option<String>,
}

impl ClassPage {
    pub fn parse(source: ClassSource, reply: &Value) -> Result<ClassPage, String> {
        let status = Status::parse(&reply["status"]);
        let key = if source == ClassSource::Swift { "types" } else { "classes" };
        let Some(rows) = reply[key].as_array() else {
            if matches!(status, Status::Unsupported | Status::NotFound) || status.has_answer() {
                return Ok(ClassPage {
                    message: Some(reply_message(reply, "The engine returned no class list.")),
                    status,
                    ..ClassPage::default()
                });
            }
            return Err(reply_message(reply, "The class list could not be read."));
        };
        let parse = match source {
            ClassSource::Cpp => ClassRow::parse_cpp,
            ClassSource::Objc => ClassRow::parse_objc,
            ClassSource::Swift => ClassRow::parse_swift,
        };
        let (rows, skipped) = parse_rows(rows, parse);
        Ok(ClassPage {
            status: status.with_skipped(skipped),
            rows,
            skipped,
            total: reply["total"].as_u64().map(|total| total as usize),
            next_offset: reply["next_offset"].as_u64().map(|offset| offset as usize),
            vtables: reply["vtables"].as_u64().map(|count| count as usize),
            note: reply["note"].as_str().or_else(|| reply["partial_note"].as_str()).map(text::label),
            message: None,
        })
    }
}

/// The rows as a tree of bases: each row with its depth, every class
/// right under its first base when that base is listed too (in list
/// order), the rest at the top level. A cycle of bases (a malformed
/// record) is broken where it closes.
pub fn class_tree(rows: &[ClassRow]) -> Vec<(usize, usize)> {
    let index: std::collections::HashMap<&str, usize> = rows.iter().enumerate().rev().map(|(ix, row)| (row.display_name(), ix)).collect();
    let parent: Vec<Option<usize>> = rows
        .iter()
        .enumerate()
        .map(|(ix, row)| row.bases.first().and_then(|base| index.get(base.name.as_str()).copied()).filter(|&parent| parent != ix))
        .collect();
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); rows.len()];
    let mut roots = Vec::new();
    for (ix, parent) in parent.iter().enumerate() {
        match parent {
            Some(parent) => children[*parent].push(ix),
            None => roots.push(ix),
        }
    }
    let mut out = Vec::with_capacity(rows.len());
    let mut placed = vec![false; rows.len()];
    let mut stack: Vec<(usize, usize)> = roots.into_iter().rev().map(|ix| (ix, 0)).collect();
    loop {
        while let Some((ix, depth)) = stack.pop() {
            if std::mem::replace(&mut placed[ix], true) {
                continue;
            }
            out.push((ix, depth));
            stack.extend(children[ix].iter().rev().map(|&child| (child, depth + 1)));
        }
        // Rows in a cycle have no root: start at the first one left.
        match placed.iter().position(|placed| !placed) {
            Some(ix) => stack.push((ix, 0)),
            None => break,
        }
    }
    out
}

/// What `metadata` kind `summary` says a Mach-O image holds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MetadataSummary {
    pub objc_classes: usize,
    pub swift_types: usize,
    /// Not a Mach-O image, or no metadata reader for it.
    pub unsupported: Option<String>,
}

impl MetadataSummary {
    pub fn arguments(binary_id: &str) -> Value {
        json!({ "binary_id": binary_id, "kind": "summary" })
    }

    pub fn parse(reply: &Value) -> Result<MetadataSummary, String> {
        let status = Status::parse(&reply["status"]);
        if matches!(status, Status::Unsupported | Status::NotFound) {
            return Ok(MetadataSummary {
                unsupported: Some(reply_message(reply, "Objective-C and Swift metadata are read from Mach-O images only.")),
                ..MetadataSummary::default()
            });
        }
        if !status.has_answer() {
            return Err(reply_message(reply, "The metadata could not be read."));
        }
        Ok(MetadataSummary {
            objc_classes: count(&reply["objc"]["classes"]),
            swift_types: count(&reply["swift"]["types"]),
            unsupported: None,
        })
    }

    /// The image has classes of `source` to list.
    pub fn has(&self, source: ClassSource) -> bool {
        match source {
            ClassSource::Cpp => true,
            ClassSource::Objc => self.objc_classes > 0,
            ClassSource::Swift => self.swift_types > 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cpp_list() -> Value {
        json!({
            "status": "complete", "total": 4, "next_offset": null, "vtables": 5,
            "classes": [
                {"name": "Animal", "kind": "class", "source": "itanium_rtti", "bases": [],
                 "vtables": 1, "slots": 8, "derived": 1, "type_info": "0x1400021b0",
                 "vtable_list": [{"address": "0x140002510", "offset": 0, "slots": 8}]},
                {"name": "Dog", "kind": "si_class", "source": "itanium_rtti",
                 "bases": [{"name": "Animal", "offset": 0, "virtual": false}], "vtables": 1, "slots": 8, "derived": 0},
                {"name": "Left", "kind": "vmi_class", "source": "itanium_rtti",
                 "bases": [{"name": "Base", "offset": -24, "virtual": true}],
                 "vtables": 4, "slots": 4, "derived": 1, "type_info": "0x140002000", "vtable_list": []},
                {"name": "vtable_140003000", "source": "vtable_store", "vtables": 1, "slots": 2},
            ],
        })
    }

    #[test]
    fn a_cpp_list_reads_names_bases_and_counts() {
        let page = ClassPage::parse(ClassSource::Cpp, &cpp_list()).unwrap();
        assert_eq!((page.rows.len(), page.vtables), (4, Some(5)));
        let animal = &page.rows[0];
        assert_eq!(animal.address, Some(0x1_4000_2510), "first vtable");
        assert_eq!(animal.summary(), "1 vtable, 8 slots, 1 derived");
        assert_eq!(page.rows[1].summary(), "Animal · 1 vtable, 8 slots");
        assert_eq!(page.rows[2].address, Some(0x1_4000_2000), "typeinfo");
        assert!(page.rows[2].summary().starts_with("virtual Base · "));
        assert!(page.rows[3].inferred && !animal.inferred);
        assert_eq!(page.rows[1].kind_text().as_deref(), Some("Class with one public base (RTTI)"));
    }

    #[test]
    fn an_empty_list_keeps_the_engines_note() {
        // Shaped like `list_classes` on a small test program.
        let page = ClassPage::parse(
            ClassSource::Cpp,
            &json!({"abi": "none", "classes": [], "classes_with_rtti": 0, "next_offset": null, "offset": 0, "status": "complete", "total": 0,
                    "vtables": 0, "note": "No RTTI was found. Images built without RTTI (-fno-rtti, /GR-) still have classes."}),
        )
        .unwrap();
        assert!(page.rows.is_empty());
        assert!(page.note.unwrap().starts_with("No RTTI was found."));
        let missing = ClassPage::parse(ClassSource::Cpp, &json!({"status": "partial"})).unwrap();
        assert_eq!(missing.message.as_deref(), Some("The engine returned no class list."));
        let unsupported = ClassPage::parse(ClassSource::Objc, &json!({"status": "unsupported", "message": "Mach-O only"})).unwrap();
        assert_eq!(unsupported.message.as_deref(), Some("Mach-O only"));
        assert!(ClassPage::parse(ClassSource::Cpp, &json!({"status": "failed"})).is_err());
    }

    #[test]
    fn malformed_rows_are_counted_and_names_escaped() {
        for (source, key) in [(ClassSource::Cpp, "classes"), (ClassSource::Objc, "classes"), (ClassSource::Swift, "types")] {
            let mut reply = json!({"status": "complete", "note": "original", "total": 4, "next_offset": 3});
            reply[key] = json!([null, {"name": "Animal\u{202e}"}, {"name": 123}]);
            let page = ClassPage::parse(source, &reply).unwrap();
            assert_eq!((page.status.clone(), page.rows.len(), page.skipped), (Status::Partial, 1, 2));
            assert_eq!(page.rows[0].name, "Animal\u{202e}");
            assert_eq!(page.rows[0].display_name(), r"Animal\u{202e}");
            assert_eq!(page.note.as_deref(), Some("original"));
        }
    }

    #[test]
    fn objc_and_swift_lists_read_their_rows() {
        let objc = ClassPage::parse(
            ClassSource::Objc,
            &json!({"status": "complete", "total": 1, "classes": [
                {"name": "HeaderOpenState", "address": "0x10001c500", "superclass": "NSObject",
                 "instance_methods": 7, "class_methods": 1, "ivars": 3, "status": "complete"}]}),
        )
        .unwrap();
        assert_eq!(objc.rows[0].summary(), "NSObject · 8 methods, 3 ivars");
        let swift = ClassPage::parse(
            ClassSource::Swift,
            &json!({"status": "partial", "total": 16, "next_offset": 3, "types": [
                {"name": "Shortcuts.Runner", "kind": "class", "descriptor": "0x100012c54", "fields": 8, "vtable_entries": 15, "status": "partial"}]}),
        )
        .unwrap();
        assert_eq!(swift.rows[0].summary(), "class, 8 fields, 15 vtable entries");
        assert!(swift.rows[0].partial);
        assert_eq!(swift.rows[0].kind_text().as_deref(), Some("Class"));
    }

    #[test]
    fn classes_sit_under_their_first_listed_base() {
        let page = ClassPage::parse(
            ClassSource::Cpp,
            &json!({"status": "complete", "classes": [
                {"name": "std::bad_alloc", "bases": [{"name": "std::exception"}]},
                {"name": "wil::ResultException", "bases": [{"name": "std::exception"}]},
                {"name": "std::exception"},
                {"name": "std::bad_array_new_length", "bases": [{"name": "std::bad_alloc"}]},
                {"name": "Orphan", "bases": [{"name": "NotListed"}]},
                {"name": "A", "bases": [{"name": "B"}]},
                {"name": "B", "bases": [{"name": "A"}]},
            ]}),
        )
        .unwrap();
        let tree: Vec<(&str, usize)> = class_tree(&page.rows).into_iter().map(|(ix, depth)| (page.rows[ix].name.as_str(), depth)).collect();
        assert_eq!(
            tree,
            [
                ("std::exception", 0),
                ("std::bad_alloc", 1),
                ("std::bad_array_new_length", 2),
                ("wil::ResultException", 1),
                ("Orphan", 0),
                ("A", 0),
                ("B", 1),
            ]
        );
    }

    #[test]
    fn list_arguments_name_the_filter_as_each_tool_wants() {
        let cpp = ClassSource::Cpp.list_arguments("b", " dog ", 200);
        assert_eq!((cpp["query"].as_str(), cpp["offset"].as_u64(), cpp["detail"].as_str()), (Some("dog"), Some(200), Some("full")));
        let objc = ClassSource::Objc.list_arguments("b", "Header", 0);
        assert_eq!((objc["kind"].as_str(), objc["filter"].as_str()), (Some("classes"), Some("Header")));
        assert!(ClassSource::Swift.list_arguments("b", "", 0).get("filter").is_none());
        let summary = MetadataSummary::parse(&json!({"status": "complete", "objc": {"classes": 1}, "swift": {"types": 0}})).unwrap();
        assert!(summary.has(ClassSource::Objc) && !summary.has(ClassSource::Swift));
        let elf = MetadataSummary::parse(&json!({"status": "unsupported"})).unwrap();
        assert!(elf.unsupported.is_some());
    }
}
