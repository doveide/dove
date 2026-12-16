//! The `types` listing: structs, unions, enums, typedefs, function
//! signatures, variables and globals stored for a binary.
//!
//! Types are stated by a user or an agent (`declared`) or read from a debug
//! file (`debug_info`, observed); the engine infers none of them.

use serde_json::{Value, json};

use super::common::{PREPARE_BUDGET_MS, Status, malformed_rows, parse_address, parse_rows, reply_message};
use super::text;

/// Rows one listing page asks for.
pub const PAGE: usize = 128;

/// What a stored type entry is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TypeKind {
    Struct,
    Union,
    Enum,
    Typedef,
    /// A function's prototype.
    Signature,
    /// The type of a parameter or local of one function.
    Variable,
    Global,
    DebugFile,
    Other,
}

impl TypeKind {
    pub fn parse(kind: &str) -> TypeKind {
        match kind.strip_prefix("type.").unwrap_or(kind) {
            "struct" => TypeKind::Struct,
            "union" => TypeKind::Union,
            "enum" => TypeKind::Enum,
            "typedef" => TypeKind::Typedef,
            "function_signature" | "signature" => TypeKind::Signature,
            "variable" => TypeKind::Variable,
            "global" => TypeKind::Global,
            "debug_file" => TypeKind::DebugFile,
            _ => TypeKind::Other,
        }
    }

    /// The C keyword or a word for the list (`struct`, `function`).
    pub fn label(self) -> &'static str {
        match self {
            TypeKind::Struct => "struct",
            TypeKind::Union => "union",
            TypeKind::Enum => "enum",
            TypeKind::Typedef => "typedef",
            TypeKind::Signature => "function",
            TypeKind::Variable => "variable",
            TypeKind::Global => "global",
            TypeKind::DebugFile => "debug file",
            TypeKind::Other => "other",
        }
    }

    /// A definition keyed by its name (struct, union, enum, typedef).
    pub fn is_definition(self) -> bool {
        matches!(self, TypeKind::Struct | TypeKind::Union | TypeKind::Enum | TypeKind::Typedef)
    }

    /// The `kind` argument of a `types` filter.
    fn argument(self) -> Option<&'static str> {
        Some(match self {
            TypeKind::Struct => "struct",
            TypeKind::Union => "union",
            TypeKind::Enum => "enum",
            TypeKind::Typedef => "typedef",
            TypeKind::Signature => "signature",
            TypeKind::Variable => "variable",
            TypeKind::Global => "global",
            TypeKind::DebugFile => "debug_file",
            TypeKind::Other => return None,
        })
    }
}

/// Where a type came from, as the engine labels it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TypeSource {
    /// Stated by a user or an agent.
    Declared,
    /// Read from a debug file that matches the binary: observed.
    DebugInfo,
    /// Read from a debug file imported although it did not match.
    DebugInfoForced,
    /// Stated by another tool (an IDA or Ghidra export).
    Imported,
    /// The built-in library of the binary's platform.
    Builtin,
    /// A source label the engine could not verify.
    Unverified,
    /// The decompiler's own inference.
    Inferred,
}

impl TypeSource {
    pub fn parse(source: Option<&str>) -> TypeSource {
        match source.unwrap_or("declared") {
            "declared" => TypeSource::Declared,
            "debug_info" => TypeSource::DebugInfo,
            "debug_info_forced" => TypeSource::DebugInfoForced,
            "imported" => TypeSource::Imported,
            "builtin" => TypeSource::Builtin,
            "inferred" => TypeSource::Inferred,
            _ => TypeSource::Unverified,
        }
    }

    /// The provenance mark, in sentence case.
    pub fn label(self) -> &'static str {
        match self {
            TypeSource::Declared => "Declared",
            TypeSource::DebugInfo => "Observed",
            TypeSource::DebugInfoForced => "Observed, forced",
            TypeSource::Imported => "Imported",
            TypeSource::Builtin => "Built-in",
            TypeSource::Unverified => "Unverified",
            TypeSource::Inferred => "Inferred",
        }
    }

    /// What the mark means.
    pub fn tip(self) -> &'static str {
        match self {
            TypeSource::Declared => "Stated by a user or an agent. Dove infers no stored types.",
            TypeSource::DebugInfo => "Read from a debug file whose identity matches the binary.",
            TypeSource::DebugInfoForced => {
                "Read from a debug file that did not match the binary; it was imported only because the import was forced."
            }
            TypeSource::Imported => "Stated by another tool and read by an import.",
            TypeSource::Builtin => "From the built-in library of the binary's platform.",
            TypeSource::Unverified => "The store names a source Dove could not verify; treat it as stated, not observed.",
            TypeSource::Inferred => "The decompiler inferred this layout from the accesses in the code; it is not stored.",
        }
    }

    /// The mark warns (a forced or unverified source).
    pub fn warns(self) -> bool {
        matches!(self, TypeSource::DebugInfoForced | TypeSource::Unverified)
    }
}

/// Which types a listing shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TypeFilter {
    #[default]
    All,
    Structs,
    Unions,
    Enums,
    Typedefs,
    Functions,
    Globals,
    Builtin,
}

impl TypeFilter {
    pub const ALL: [TypeFilter; 8] = [
        TypeFilter::All,
        TypeFilter::Structs,
        TypeFilter::Unions,
        TypeFilter::Enums,
        TypeFilter::Typedefs,
        TypeFilter::Functions,
        TypeFilter::Globals,
        TypeFilter::Builtin,
    ];

    pub fn label(self) -> &'static str {
        match self {
            TypeFilter::All => "All",
            TypeFilter::Structs => "Structs",
            TypeFilter::Unions => "Unions",
            TypeFilter::Enums => "Enums",
            TypeFilter::Typedefs => "Typedefs",
            TypeFilter::Functions => "Functions",
            TypeFilter::Globals => "Globals",
            TypeFilter::Builtin => "Built-in",
        }
    }

    fn kind(self) -> Option<TypeKind> {
        Some(match self {
            TypeFilter::Structs => TypeKind::Struct,
            TypeFilter::Unions => TypeKind::Union,
            TypeFilter::Enums => TypeKind::Enum,
            TypeFilter::Typedefs => TypeKind::Typedef,
            TypeFilter::Functions => TypeKind::Signature,
            TypeFilter::Globals => TypeKind::Global,
            TypeFilter::All | TypeFilter::Builtin => return None,
        })
    }
}

/// One row of a `types` listing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypeRow {
    pub kind: TypeKind,
    /// The entry's key: a name, `0x<address>`, or `0x<entry>/<identifier>`.
    pub key: String,
    /// Exact name, for copying and lookups.
    pub name: String,
    display_name: Option<String>,
    display_decl: Option<String>,
    /// The C declaration, as the engine renders it.
    pub decl: Option<String>,
    /// A variable's or global's type, in C.
    pub ty: Option<String>,
    pub size: Option<u64>,
    pub field_count: Option<usize>,
    pub source: TypeSource,
    /// Who stated it (`user`, `agent`).
    pub by: Option<String>,
    /// A signature's or global's address, a variable's function.
    pub address: Option<u64>,
    /// A variable's identifier in the pseudocode.
    pub variable: Option<String>,
}

impl TypeRow {
    /// The name for a label (escaped).
    pub fn display_name(&self) -> &str {
        self.display_name.as_deref().unwrap_or(&self.name)
    }

    /// The declaration for display (escaped, line breaks kept).
    pub fn display_decl(&self) -> Option<&str> {
        self.display_decl.as_deref().or(self.decl.as_deref())
    }

    pub fn parse(row: &Value) -> Option<TypeRow> {
        let kind = TypeKind::parse(row["kind"].as_str()?);
        // Never clip a declaration, name or key: they name the entry.
        if ["key", "name", "decl", "type"].iter().any(|field| row[*field].as_str().is_some_and(|value| value.len() > text::MAX_VALUE_BYTES))
        {
            return None;
        }
        let key = row["key"].as_str().or_else(|| row["name"].as_str())?.to_owned();
        let owned = |value: &Value| value.as_str().map(str::to_owned);
        let (address, variable) = match key.split_once('/') {
            Some((address, variable)) => (parse_address(&json!(address)), Some(variable.to_owned())),
            None if !kind.is_definition() => (parse_address(&row["address"]).or_else(|| parse_address(&json!(key))), None),
            None => (None, None),
        };
        let name = match kind {
            TypeKind::Signature => owned(&row["name"])
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| address.map_or_else(|| key.clone(), |address| format!("sub_{address:x}"))),
            TypeKind::Global => owned(&row["name"])
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| address.map_or_else(|| key.clone(), |address| format!("g_{address:x}"))),
            TypeKind::Variable => {
                owned(&row["name"]).filter(|name| !name.is_empty()).or_else(|| variable.clone()).unwrap_or_else(|| key.clone())
            }
            _ => owned(&row["name"]).unwrap_or_else(|| key.clone()),
        };
        let label = text::label(&name);
        let decl = owned(&row["decl"]);
        let display_decl = decl.as_deref().and_then(|raw| {
            let shown = text::document(raw);
            (shown != raw).then_some(shown)
        });
        Some(TypeRow {
            kind,
            key,
            display_name: (label != name).then_some(label),
            name,
            display_decl,
            decl,
            ty: owned(&row["type"]),
            size: row["size"].as_u64(),
            field_count: row["field_count"].as_u64().map(|count| count as usize).or_else(|| row["fields"].as_array().map(Vec::len)),
            source: TypeSource::parse(row["source"].as_str()),
            by: row["by"].as_str().map(text::label),
            address,
            variable,
        })
    }

    /// The row's C text: a definition's or prototype's declaration, a
    /// variable's or global's declarator.
    pub fn c_text(&self) -> String {
        match (&self.decl, &self.ty) {
            (Some(decl), _) => decl.clone(),
            (None, Some(ty)) => {
                let name = match self.kind {
                    TypeKind::Variable => self.variable.as_deref().unwrap_or(&self.name),
                    _ => &self.name,
                };
                declarator(ty, name)
            }
            (None, None) => self.name.clone(),
        }
    }
}

/// A declaration of `name` with type `ty`, as C writes it: `struct conn *`
/// and `c` give `struct conn *c`, `char [8]` and `n` give `char n[8]`.
pub fn declarator(ty: &str, name: &str) -> String {
    let ty = ty.trim();
    if let Some(open) = ty.find('[') {
        let (base, array) = ty.split_at(open);
        return format!("{} {name}{array}", base.trim_end());
    }
    if ty.ends_with('*') { format!("{ty}{name}") } else { format!("{ty} {name}") }
}

/// What a `types` listing asks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TypesQuery {
    pub filter: TypeFilter,
    /// Text the names must contain (any case).
    pub query: String,
}

impl TypesQuery {
    pub fn arguments(&self, binary_id: &str, offset: usize) -> Value {
        let mut arguments = json!({
            "binary_id": binary_id,
            "offset": offset,
            "limit": PAGE,
            "budget_ms": PREPARE_BUDGET_MS,
        });
        if self.filter == TypeFilter::Builtin {
            arguments["builtin"] = json!(true);
        }
        if let Some(kind) = self.filter.kind().and_then(TypeKind::argument) {
            arguments["kind"] = json!(kind);
        }
        let query = self.query.trim();
        if !query.is_empty() {
            arguments["query"] = json!(query);
        }
        arguments
    }
}

/// One page of a `types` listing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TypePage {
    pub status: Status,
    pub total: Option<usize>,
    pub rows: Vec<TypeRow>,
    /// Malformed rows left out.
    pub skipped: usize,
    pub next_offset: Option<usize>,
    /// The annotation revision the listing was read at.
    pub revision: Option<u64>,
    /// Entries of each kind in the whole set (`struct`, `global`, ...).
    pub counts: Vec<(String, usize)>,
    /// The engine's word on where types come from.
    pub note: Option<String>,
    pub message: Option<String>,
}

impl TypePage {
    pub fn parse(reply: &Value) -> Result<TypePage, String> {
        let status = Status::parse(&reply["status"]);
        match status {
            Status::Complete | Status::Partial | Status::NotFound => {}
            Status::Unsupported | Status::Failed => return Err(reply_message(reply, "The types could not be listed.")),
            _ if reply["rows"].is_array() => {}
            _ => return Err(reply_message(reply, "The types answer has no rows.")),
        }
        let (rows, skipped) = parse_rows(reply["rows"].as_array().map_or(&[], Vec::as_slice), TypeRow::parse);
        let counts = reply["counts"]
            .as_object()
            .map(|counts| counts.iter().filter_map(|(kind, count)| Some((text::label(kind), count.as_u64()? as usize))).collect())
            .unwrap_or_default();
        Ok(TypePage {
            status: status.with_skipped(skipped),
            total: reply["total"].as_u64().map(|total| total as usize),
            rows,
            skipped,
            next_offset: reply["next_offset"].as_u64().map(|offset| offset as usize),
            revision: reply["revision"].as_u64(),
            counts,
            note: reply["note"].as_str().map(text::label),
            message: reply["message"].as_str().map(text::label),
        })
    }

    /// The note for malformed rows left out, if any.
    pub fn skipped_note(&self) -> Option<String> {
        (self.skipped > 0).then(|| malformed_rows(self.skipped, "type"))
    }

    /// Entries of `kind` in the whole set, from the counts.
    pub fn count(&self, kind: &str) -> Option<usize> {
        self.counts.iter().find(|(name, _)| name == kind).map(|(_, count)| *count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_listing_keeps_the_engines_note() {
        // Shaped like `types` on a small test program: nothing stored yet.
        let page = TypePage::parse(&json!({
            "abi": "sysv-x86_64", "counts": {}, "offset": 0, "revision": 0, "rows": [], "status": "not_found", "total": 0,
            "note": "Types are stated by a user or an agent (source declared) or read from a debug file (source debug_info); zword infers none of them."
        }))
        .unwrap();
        assert_eq!(page.status, Status::NotFound);
        assert!(page.rows.is_empty());
        assert!(page.note.unwrap().starts_with("Types are stated by a user or an agent"));
        assert!(TypePage::parse(&json!({"status": "failed", "message": "boom"})).is_err());
    }

    #[test]
    fn malformed_rows_are_counted_without_losing_the_page() {
        let page = TypePage::parse(
            &json!({"status": "complete", "rows": [{}, {"kind": "struct", "name": "ok"}, null], "total": 5, "next_offset": 3}),
        )
        .unwrap();
        assert_eq!(page.status, Status::Partial);
        assert_eq!((page.rows.len(), page.skipped, page.next_offset), (1, 2, Some(3)));
        assert_eq!(page.skipped_note().as_deref(), Some("Could not read 2 malformed type rows."));
    }

    #[test]
    fn rows_name_definitions_signatures_variables_and_globals() {
        let page = TypePage::parse(&json!({
            "status": "complete", "total": 4, "revision": 7, "next_offset": null,
            "counts": {"struct": 1, "variable": 1, "global": 1, "function_signature": 1},
            "rows": [
                {"kind": "struct", "key": "fts_ent", "decl": "struct fts_ent {\n};", "size": 112, "field_count": 3, "source": "declared", "by": "user"},
                {"kind": "function_signature", "key": "0x1000040f4", "address": "0x1000040f4", "decl": "void report(struct err_s *e)", "source": "declared"},
                {"kind": "variable", "key": "0x1000007f4/x0", "type": "struct fts_ent *", "size": 8, "source": "debug_info"},
                {"kind": "global", "key": "0x10000c02c", "type": "char [8]", "name": "tag\u{202e}", "source": "mystery"},
            ],
        }))
        .unwrap();
        assert_eq!(page.count("struct"), Some(1));
        let [s, f, v, g] = &page.rows[..] else { panic!("four rows") };
        assert_eq!((s.kind, s.name.as_str(), s.size, s.field_count), (TypeKind::Struct, "fts_ent", Some(112), Some(3)));
        assert_eq!((f.kind, f.address, f.name.as_str()), (TypeKind::Signature, Some(0x1_0000_40f4), "sub_1000040f4"));
        assert_eq!((v.address, v.variable.as_deref()), (Some(0x1_0000_07f4), Some("x0")));
        assert_eq!(v.source.label(), "Observed");
        assert_eq!(v.c_text(), "struct fts_ent *x0");
        assert_eq!(g.display_name(), r"tag\u{202e}");
        assert_eq!(g.c_text(), "char tag\u{202e}[8]");
        assert!(g.source.warns());
    }

    #[test]
    fn queries_name_the_kind_and_text() {
        let arguments = TypesQuery { filter: TypeFilter::Functions, query: " rep ".into() }.arguments("b", 128);
        assert_eq!((arguments["kind"].as_str(), arguments["query"].as_str()), (Some("signature"), Some("rep")));
        assert_eq!(arguments["offset"], 128);
        let builtin = TypesQuery { filter: TypeFilter::Builtin, query: String::new() }.arguments("b", 0);
        assert_eq!(builtin["builtin"], true);
        assert!(builtin.get("kind").is_none() && builtin.get("query").is_none());
    }
}
