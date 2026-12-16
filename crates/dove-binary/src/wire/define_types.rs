//! `define_types`: C declarations checked (`check`, layout only, nothing
//! stored) or stored as the binary's own types; and `remove_types`.
//!
//! A definition's layout (sizes, offsets, enumerators) is computed by the
//! engine for the binary's ABI; the same record comes back in the `types`
//! listing's `definition` with `detail: full`.

use serde_json::{Value, json};

use super::common::{Status, parse_rows, reply_message};
use super::text;
use super::types::TypeKind;

/// The most C text one call takes (the engine's limit).
pub const MAX_C_BYTES: usize = 256 * 1024;

/// Who states the types: the person at the keyboard.
const BY: &str = "user";

/// `define_types` arguments: `c` checked (`check`) or stored, replacing
/// stored definitions of the same names.
pub fn define_arguments(binary_id: &str, c: &str, check: bool) -> Value {
    json!({"binary_id": binary_id, "c": c, "check": check, "replace": true, "by": BY})
}

/// `remove_types` arguments for definition `name` of `kind`.
pub fn remove_definition_arguments(binary_id: &str, kind: TypeKind, name: &str) -> Value {
    json!({"binary_id": binary_id, "kind": kind.label(), "name": name, "by": BY})
}

/// `types` arguments listing the stored definitions with their layouts.
pub fn definitions_arguments(binary_id: &str, offset: usize) -> Value {
    json!({"binary_id": binary_id, "offset": offset, "limit": 256, "detail": "full"})
}

/// The binary's ABI as the user says it ("Microsoft x64").
pub fn abi_label(abi: &str) -> String {
    match abi {
        "win64" | "msvc" | "microsoft_x64" => "Microsoft x64".to_owned(),
        "sysv-x86_64" | "sysv_x86_64" | "sysv" => "System V x64".to_owned(),
        "aapcs64" | "aarch64" => "AAPCS64".to_owned(),
        "aapcs64-darwin" | "aapcs64_darwin" => "Apple ARM64".to_owned(),
        "win-arm64" | "aapcs64_windows" => "Windows ARM64".to_owned(),
        "i386" | "x86" | "cdecl" => "x86 cdecl".to_owned(),
        "aapcs32" | "arm" => "AAPCS".to_owned(),
        other => text::label(&other.replace(['_', '-'], " ")),
    }
}

/// One field of a struct or union.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    pub name: String,
    pub offset: u64,
    /// Bytes; a bitfield has none.
    pub size: Option<u64>,
    /// Its type, in C ("wchar_t [260]").
    pub ty: String,
    /// A bitfield's first bit and width.
    pub bits: Option<(u32, u32)>,
}

impl Field {
    fn parse(value: &Value) -> Option<Field> {
        let bits = &value["bits"];
        Some(Field {
            name: text::label(value["name"].as_str().unwrap_or("")),
            offset: value["offset"].as_u64()?,
            size: value["size"].as_u64(),
            ty: text::label(value["type"].as_str()?),
            bits: bits["width"].as_u64().map(|width| (bits["bit_offset"].as_u64().unwrap_or(0) as u32, width as u32)),
        })
    }
}

/// A definition's layout, as the engine computed it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    pub kind: TypeKind,
    pub name: String,
    pub size: Option<u64>,
    pub align: Option<u64>,
    pub fields: Vec<Field>,
    pub enumerators: Vec<(String, i64)>,
    /// A typedef's type.
    pub target: Option<String>,
}

impl Layout {
    pub fn parse(value: &Value) -> Option<Layout> {
        let kind = TypeKind::parse(value["kind"].as_str()?);
        if !kind.is_definition() {
            return None;
        }
        let name = value["name"].as_str().filter(|name| !name.is_empty() && name.len() <= text::MAX_VALUE_BYTES)?;
        let fields = value["fields"].as_array().map(|fields| fields.iter().filter_map(Field::parse).collect()).unwrap_or_default();
        let enumerators = value["enumerators"]
            .as_array()
            .map(|values| {
                values
                    .iter()
                    .filter_map(|pair| {
                        Some((text::label(pair[0].as_str()?), pair[1].as_i64().or_else(|| pair[1].as_u64().map(|v| v as i64))?))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Some(Layout {
            kind,
            name: text::label(name),
            size: value["size"].as_u64(),
            align: value["align"].as_u64(),
            fields,
            enumerators,
            target: value["type"].as_str().map(text::label),
        })
    }

    /// The field whose name is `name`.
    pub fn field(&self, name: &str) -> Option<usize> {
        self.fields.iter().position(|field| field.name == name)
    }
}

/// A stored definition (`types` row with `detail: full`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Definition {
    pub layout: Layout,
    /// The C the engine renders, offset comments included.
    pub decl: String,
    /// `user` or `agent`.
    pub by: Option<String>,
    pub revision: Option<u64>,
}

impl Definition {
    pub fn parse(row: &Value) -> Option<Definition> {
        if row["source"].as_str().is_some_and(|source| source != "declared") {
            return None;
        }
        let layout = Layout::parse(&row["definition"]).or_else(|| Layout::parse(row))?;
        let decl = row["decl"].as_str().filter(|decl| decl.len() <= MAX_C_BYTES)?;
        Some(Definition { layout, decl: text::document(decl), by: row["by"].as_str().map(text::label), revision: row["revision"].as_u64() })
    }
}

/// One page of the stored definitions: the user's and agents' own
/// (`declared`); debug-info and built-in rows are left to the sidebar.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Definitions {
    pub rows: Vec<Definition>,
    pub abi: Option<String>,
    pub revision: Option<u64>,
    pub next_offset: Option<usize>,
}

impl Definitions {
    pub fn parse(reply: &Value) -> Result<Definitions, String> {
        match Status::parse(&reply["status"]) {
            Status::Complete | Status::Partial | Status::NotFound => {}
            _ if reply["rows"].is_array() => {}
            _ => return Err(reply_message(reply, "The types could not be listed.")),
        }
        let (rows, _) = parse_rows(reply["rows"].as_array().map_or(&[], Vec::as_slice), Definition::parse);
        Ok(Definitions {
            rows,
            abi: reply["abi"].as_str().map(text::label),
            revision: reply["revision"].as_u64(),
            next_offset: reply["next_offset"].as_u64().map(|offset| offset as usize),
        })
    }
}

/// A mistake in the C, where the engine found it (1-based).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CError {
    pub line: usize,
    pub column: usize,
    pub message: String,
}

/// What `define_types` answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// `check`: laid out, nothing stored.
    Checked,
    Applied,
    /// Stored already, the same.
    Unchanged,
    /// Errors in the C, or a name refused; nothing stored.
    Rejected,
}

/// A `define_types` reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DefineReply {
    pub outcome: Outcome,
    pub abi: Option<String>,
    pub revision: Option<u64>,
    pub errors: Vec<CError>,
    /// Names the store refused, with why ("already defined differently").
    pub refused: Vec<(String, String)>,
    pub layouts: Vec<Layout>,
    pub message: Option<String>,
}

impl DefineReply {
    pub fn parse(reply: &Value) -> Result<DefineReply, String> {
        let outcome = match reply["status"].as_str() {
            Some("checked") => Outcome::Checked,
            Some("applied") => Outcome::Applied,
            Some("unchanged") => Outcome::Unchanged,
            Some("rejected") => Outcome::Rejected,
            _ => return Err(reply_message(reply, "The declarations could not be checked.")),
        };
        let errors = reply["errors"]
            .as_array()
            .map(|errors| {
                errors
                    .iter()
                    .filter_map(|error| {
                        Some(CError {
                            line: error["line"].as_u64().unwrap_or(1).max(1) as usize,
                            column: error["column"].as_u64().unwrap_or(1).max(1) as usize,
                            message: text::label(error["message"].as_str()?),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let refused = reply["refused"]
            .as_array()
            .map(|refused| {
                refused
                    .iter()
                    .filter_map(|row| Some((text::label(row["name"].as_str()?), text::label(row["message"].as_str().unwrap_or("refused")))))
                    .collect()
            })
            .unwrap_or_default();
        let (layouts, _) = parse_rows(reply["types"].as_array().map_or(&[], Vec::as_slice), Layout::parse);
        Ok(DefineReply {
            outcome,
            abi: reply["abi"].as_str().map(text::label),
            revision: reply["revision"].as_u64(),
            errors,
            refused,
            layouts,
            message: reply["message"].as_str().map(text::label),
        })
    }

    /// The problems to show, as (line, column, message); a refused name
    /// has no place in the text (line 0).
    pub fn problems(&self) -> Vec<(usize, usize, String)> {
        let mut problems: Vec<(usize, usize, String)> =
            self.errors.iter().map(|error| (error.line, error.column, error.message.clone())).collect();
        problems.extend(self.refused.iter().map(|(name, message)| (0, 0, format!("{name}: {message}"))));
        problems
    }

    /// The layout of definition `name`. A typedef of a tag of the same name
    /// (`typedef enum E {…} E;`) yields to the tag's own layout.
    pub fn layout(&self, name: &str) -> Option<&Layout> {
        let mut matching = self.layouts.iter().filter(|layout| layout.name == name);
        let first = matching.next()?;
        if first.kind == TypeKind::Typedef { matching.next().or(Some(first)) } else { Some(first) }
    }
}

/// A `remove_types` reply: how many entries went.
pub fn removed(reply: &Value) -> Result<usize, String> {
    match reply["status"].as_str() {
        Some("applied" | "unchanged" | "complete") => Ok(reply["removed"].as_u64().unwrap_or(0) as usize),
        _ => Err(reply_message(reply, "The type could not be removed.")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_check_lays_out_fields_and_enumerators() {
        // `define_types check:true`, hand-written in the engine's shape (a PE x64).
        let reply = DefineReply::parse(&json!({
            "abi": "win64", "status": "checked", "message": "check: nothing was stored",
            "types": [
                {"align": 4, "enumerators": [["ENCODING_ANSI", 0], ["ENCODING_UTF8", 3]], "kind": "enum", "name": "ENCODING", "size": 4, "source": "declared"},
                {"align": 4, "kind": "typedef", "name": "ENCODING", "size": 4, "source": "declared", "type": "enum ENCODING"},
                {"align": 8, "kind": "struct", "name": "FILE_STATE", "size": 536, "source": "declared", "fields": [
                    {"align": 8, "name": "file", "offset": 0, "size": 8, "type": "HANDLE"},
                    {"align": 4, "name": "encoding", "offset": 8, "size": 4, "type": "ENCODING"},
                    {"align": 4, "name": "line_ending", "offset": 12, "size": 4, "type": "uint32_t"},
                    {"align": 2, "name": "path", "offset": 16, "size": 520, "type": "wchar_t [260]"}]},
            ],
        }))
        .unwrap();
        assert_eq!(reply.outcome, Outcome::Checked);
        assert_eq!(abi_label(reply.abi.as_deref().unwrap()), "Microsoft x64");
        let state = reply.layout("FILE_STATE").unwrap();
        assert_eq!((state.size, state.fields.len()), (Some(536), 4));
        assert_eq!((state.fields[3].offset, state.fields[3].size, state.fields[3].ty.as_str()), (16, Some(520), "wchar_t [260]"));
        assert_eq!(state.field("encoding"), Some(1));
        let encoding = reply.layout("ENCODING").unwrap();
        assert_eq!(encoding.kind, TypeKind::Enum, "the tag's layout, not its typedef's");
        assert_eq!(encoding.enumerators[1], ("ENCODING_UTF8".to_owned(), 3));
    }

    #[test]
    fn errors_and_refusals_are_problems() {
        let reply = DefineReply::parse(&json!({
            "status": "rejected", "message": "Nothing was stored: fix the declarations and send them again.",
            "errors": [{"column": 5, "line": 8, "message": "unknown type name 'ENCODING'; define it first or write 'struct ENCODING'"}],
        }))
        .unwrap();
        assert_eq!(reply.outcome, Outcome::Rejected);
        assert_eq!(reply.problems()[0], (8, 5, "unknown type name 'ENCODING'; define it first or write 'struct ENCODING'".to_owned()));
        let refused = DefineReply::parse(&json!({
            "status": "rejected", "types": [],
            "refused": [{"kind": "struct", "message": "already defined differently; pass replace true to replace it", "name": "EXC_DATA"}],
        }))
        .unwrap();
        assert_eq!(refused.problems()[0].0, 0);
        assert!(refused.problems()[0].2.starts_with("EXC_DATA: already defined"));
        assert!(DefineReply::parse(&json!({"status": "failed", "message": "boom"})).is_err());
    }

    #[test]
    fn stored_definitions_keep_their_c_and_bitfields() {
        // `types detail:full` after storing, hand-written in the engine's shape.
        let page = Definitions::parse(&json!({
            "abi": "win64", "status": "complete", "revision": 7, "rows": [
                {"by": "user", "decl": "struct BITS {\n    unsigned int a : 3; // 0x0 bits 0..2\n    int (*cb)(int, char *); // 0x8\n}; // size 0x10, align 8",
                 "definition": {"align": 8, "kind": "struct", "name": "BITS", "size": 16, "source": "declared", "fields": [
                    {"bits": {"bit_offset": 0, "width": 3}, "name": "a", "offset": 0, "type": "unsigned int"},
                    {"align": 8, "name": "cb", "offset": 8, "size": 8, "type": "int (*)(int, char *)"}]},
                 "key": "BITS", "kind": "struct", "revision": 7, "source": "declared"},
                {"by": "agent", "decl": "typedef struct EXC *PEXC;", "definition": {"align": 8, "kind": "typedef", "name": "PEXC", "size": 8, "type": "struct EXC *"},
                 "key": "PEXC", "kind": "typedef", "source": "declared"},
                {"key": "0x180002698/rcx", "kind": "variable", "type": "struct EXC *", "source": "declared"},
                {"decl": "typedef unsigned char BYTE;", "kind": "typedef", "name": "BYTE", "source": "debug_info"},
            ],
        }))
        .unwrap();
        assert_eq!(page.rows.len(), 2, "applied types and debug info are not definitions of yours");
        let bits = &page.rows[0];
        assert_eq!((bits.layout.fields[0].bits, bits.layout.fields[0].size), (Some((0, 3)), None));
        assert!(bits.decl.contains("int (*cb)(int, char *);"));
        assert_eq!((page.rows[1].by.as_deref(), page.rows[1].layout.target.as_deref()), (Some("agent"), Some("struct EXC *")));
        assert_eq!(page.revision, Some(7));
    }

    #[test]
    fn arguments_store_as_the_user() {
        let check = define_arguments("b", "struct A { int x; };", true);
        assert_eq!((check["check"].as_bool(), check["replace"].as_bool(), check["by"].as_str()), (Some(true), Some(true), Some("user")));
        let remove = remove_definition_arguments("b", TypeKind::Enum, "ENCODING");
        assert_eq!((remove["kind"].as_str(), remove["name"].as_str()), (Some("enum"), Some("ENCODING")));
        assert_eq!(removed(&json!({"status": "applied", "removed": 1, "revision": 8})), Ok(1));
        assert!(removed(&json!({"status": "rejected", "message": "no"})).is_err());
    }
}
