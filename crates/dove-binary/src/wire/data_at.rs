//! `resolve_data`: what is at an address before you go there (state 15's
//! hover card): its name and kind, the section, the type saved for it, the
//! bytes the file holds there and what they point to.

use serde_json::{Value, json};

use super::common::{BinaryRef, Status, hex, parse_address, reply_message};
use super::text;

pub fn arguments(binary: &BinaryRef, address: u64) -> Value {
    let mut arguments = json!({ "address": hex(address) });
    binary.insert(&mut arguments);
    arguments
}

/// What the bytes at an address are, read through.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pointee {
    Code,
    /// A C string, a CFString, a number read as text…
    Text(String),
    Import {
        name: String,
        library: Option<String>,
    },
    /// A function, class or other named thing it points to.
    Named(String),
    Number(String),
    ZeroFill,
}

/// A `resolve_data` answer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DataAt {
    pub address: u64,
    /// The symbol's name, when one names the address.
    pub name: Option<String>,
    /// `data`, `function`, `import`, `import_thunk`, `unnamed`…
    pub kind: Option<String>,
    pub section: Option<String>,
    /// The type saved or read from debug info, in C.
    pub declared_type: Option<String>,
    /// The bytes the file holds there, hex digits.
    pub bytes: Option<String>,
    pub pointee: Option<Pointee>,
    /// The address starts a function.
    pub code: bool,
}

impl DataAt {
    pub fn parse(reply: &Value) -> Result<DataAt, String> {
        match Status::parse(&reply["status"]) {
            Status::Complete | Status::Partial | Status::Missing => {}
            _ => return Err(reply_message(reply, "Nothing is known at this address.")),
        }
        let symbol = &reply["symbol"];
        let label = |value: &Value| value.as_str().filter(|text| !text.is_empty()).map(text::label);
        let pointee = &reply["pointee"];
        let pointee = match pointee["kind"].as_str() {
            Some("code") => Some(Pointee::Code),
            Some("zero_fill") => Some(Pointee::ZeroFill),
            Some("import") => label(&pointee["name"]).map(|name| Pointee::Import { name, library: label(&pointee["library"]) }),
            Some("number") => {
                pointee["value"].as_str().map(text::label).or_else(|| pointee["value"].as_u64().map(|n| n.to_string())).map(Pointee::Number)
            }
            Some(_) => label(&pointee["text"]).map(Pointee::Text).or_else(|| label(&pointee["name"]).map(Pointee::Named)),
            None => None,
        };
        Ok(DataAt {
            address: parse_address(&reply["address"]).unwrap_or_default(),
            name: label(&symbol["name"]).or_else(|| label(&reply["declared_type"]["name"])),
            kind: label(&symbol["kind"]).or_else(|| label(&reply["kind"])),
            section: label(&reply["section"]).or_else(|| label(&reply["segment"])),
            declared_type: label(&reply["declared_type"]["c"]),
            bytes: reply["bytes"].as_str().filter(|bytes| bytes.bytes().all(|b| b.is_ascii_hexdigit() || b == b' ')).map(str::to_owned),
            code: reply["decompilable"].as_bool().unwrap_or(false),
            pointee,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_global_reads_as_its_name_section_type_bytes_and_value() {
        let at = DataAt::parse(&json!({
            "status": "complete", "address": "0x180005010", "kind": "data", "section": ".data",
            "symbol": {"name": "g_default_mode", "kind": "data", "address": "0x180005010"},
            "declared_type": {"c": "MODE", "size": 4, "source": "user"},
            "bytes": "00000000", "decompilable": false,
            "pointee": {"kind": "number", "value": "0x0"}
        }))
        .unwrap();
        assert_eq!(at.address, 0x180005010);
        assert_eq!(
            (at.name.as_deref(), at.section.as_deref(), at.declared_type.as_deref()),
            (Some("g_default_mode"), Some(".data"), Some("MODE"))
        );
        assert_eq!(at.bytes.as_deref(), Some("00000000"));
        assert_eq!(at.pointee, Some(Pointee::Number("0x0".into())));
        let import = DataAt::parse(
            &json!({"kind": "import", "symbol": null, "pointee": {"kind": "import", "name": "CreateFileW", "library": "KERNEL32.dll"}}),
        )
        .unwrap();
        assert_eq!(import.pointee, Some(Pointee::Import { name: "CreateFileW".into(), library: Some("KERNEL32.dll".into()) }));
        assert!(DataAt::parse(&json!({"status": "unsupported", "message": "not mapped"})).is_err());
    }
}
