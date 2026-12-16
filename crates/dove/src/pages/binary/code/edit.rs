//! What N, ; and Y write (states 13 and 24): a name, a comment or a type,
//! saved through the engine as the user's own (`annotate`, `apply_type`),
//! so callers show the new name too and the old one stays in the history.

use dove_binary::wire::{annotations, decompile::TokenKind, hex};
use serde_json::{Value, json};

/// What a name in the C names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Named {
    Function(u64),
    Global(u64),
    /// A parameter or local of `function`, by the identifier the engine
    /// prints (`v3`, `rcx`).
    Variable {
        function: u64,
        identifier: String,
    },
}

impl Named {
    /// What a token names, in the function starting at `function`.
    pub fn of(kind: TokenKind, address: Option<u64>, identifier: &str, function: u64) -> Option<Named> {
        match (kind, address) {
            (TokenKind::Function | TokenKind::Import, Some(address)) => Some(Named::Function(address)),
            (TokenKind::Global, Some(address)) => Some(Named::Global(address)),
            (TokenKind::Local | TokenKind::Param, _) => Some(Named::Variable { function, identifier: identifier.to_owned() }),
            _ => None,
        }
    }

    /// The address it lives at (a variable: its function).
    pub fn address(&self) -> u64 {
        match self {
            Named::Function(address) | Named::Global(address) => *address,
            Named::Variable { function, .. } => *function,
        }
    }
}

/// What an editor in the C writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Edit {
    Rename(Named),
    /// A comment at the end of the line of the instruction at this
    /// address.
    Comment(u64),
    /// A comment on the function itself (a line citing no instruction).
    FunctionComment(u64),
    SetType(Named),
    /// The note of the bookmark just made at this address (state 23).
    Bookmark(u64),
}

/// A name the engine takes: not empty, no spaces, no quotes.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 256
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '$' | '@' | ':' | '~' | '.' | '?' | '<' | '>'))
}

/// The `annotate` edit for `edit` with `value`; an empty comment removes
/// the comment. `None` for a type, which `apply_type` sets.
pub fn annotate_edit(edit: &Edit, value: &str) -> Option<Value> {
    let value = value.trim();
    Some(match edit {
        Edit::Rename(Named::Function(address)) => json!({"kind": annotations::FUNCTION_NAME, "address": hex(*address), "value": value}),
        Edit::Rename(Named::Global(address)) => json!({"kind": annotations::GLOBAL_NAME, "address": hex(*address), "value": value}),
        Edit::Rename(Named::Variable { function, identifier }) => {
            json!({"kind": annotations::VARIABLE_NAME, "address": hex(*function), "variable": identifier, "value": value})
        }
        Edit::Comment(address) | Edit::FunctionComment(address) => {
            let kind = if matches!(edit, Edit::Comment(_)) { annotations::ADDRESS_COMMENT } else { annotations::FUNCTION_COMMENT };
            if value.is_empty() {
                json!({"kind": kind, "address": hex(*address), "op": "remove"})
            } else {
                json!({"kind": kind, "address": hex(*address), "value": value})
            }
        }
        Edit::SetType(_) | Edit::Bookmark(_) => return None,
    })
}

/// The `apply_type` arguments that give `named` the type (or, for a
/// function, the prototype) `text`.
pub fn apply_type_arguments(binary_id: &str, named: &Named, text: &str) -> Value {
    let text = text.trim();
    let mut arguments = json!({"binary_id": binary_id, "address": hex(named.address()), "by": "user"});
    match named {
        Named::Function(_) => arguments["signature"] = json!(text),
        Named::Global(_) => {
            arguments["global"] = json!(true);
            arguments["type"] = json!(text);
        }
        Named::Variable { identifier, .. } => {
            arguments["variable"] = json!(identifier);
            arguments["type"] = json!(text);
        }
    }
    arguments
}

/// The type a variable is declared with in the C (`uint64_t v3;`,
/// `uint8_t buf_20[0x20];`), to start the Set type field from.
pub fn declared_type(lines: &[&str], identifier: &str) -> Option<String> {
    for line in lines {
        let code = line.trim().trim_end_matches(';').trim_end_matches(" {");
        let code = code.split(" = ").next().unwrap_or(code);
        // `type a, b, c` or `type *name` or `type name[n]`.
        let Some(space) = code.find(' ') else { continue };
        let (ty, names) = code.split_at(space);
        if matches!(ty, "return" | "if" | "else" | "while" | "for" | "goto" | "extern") {
            continue;
        }
        for name in names.split(',') {
            let name = name.trim();
            let pointers = name.chars().take_while(|c| *c == '*').count();
            let bare = name[pointers..].split('[').next().unwrap_or("");
            if bare == identifier {
                return Some(format!("{ty}{}", if pointers > 0 { format!(" {}", "*".repeat(pointers)) } else { String::new() }));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn a_rename_says_what_it_renames() {
        let function = Named::of(TokenKind::Function, Some(0x180001400), "sub_180001400", 0x180001400).unwrap();
        assert_eq!(
            annotate_edit(&Edit::Rename(function), " fill_choices "),
            Some(json!({"kind": "function_name", "address": "0x180001400", "value": "fill_choices"}))
        );
        let variable = Named::of(TokenKind::Local, None, "v1", 0x180001200).unwrap();
        assert_eq!(
            annotate_edit(&Edit::Rename(variable), "encoding"),
            Some(json!({"kind": "variable_name", "address": "0x180001200", "variable": "v1", "value": "encoding"}))
        );
        let global = Named::of(TokenKind::Global, Some(0x180005010), "g_180005010", 0x180001200).unwrap();
        assert_eq!(annotate_edit(&Edit::Rename(global), "g_default_mode").unwrap()["kind"], "global_name");
        assert_eq!(Named::of(TokenKind::Global, None, "rsp", 0x10), None, "a register kept as a global is not a name");
        assert_eq!(Named::of(TokenKind::Literal, None, "3", 0x10), None);
        assert!(
            valid_name("classify_input") && valid_name("Foo::bar") && !valid_name("two words") && !valid_name("") && !valid_name("1st")
        );
    }

    #[test]
    fn a_comment_goes_on_its_instruction_or_the_function() {
        assert_eq!(
            annotate_edit(&Edit::Comment(0x180001234), "default encoding"),
            Some(json!({"kind": "address_comment", "address": "0x180001234", "value": "default encoding"}))
        );
        assert_eq!(
            annotate_edit(&Edit::FunctionComment(0x180001200), " "),
            Some(json!({"kind": "function_comment", "address": "0x180001200", "op": "remove"})),
            "an emptied comment is removed"
        );
    }

    #[test]
    fn set_type_asks_for_a_signature_a_global_or_a_variable() {
        let id = "ab".repeat(32);
        assert_eq!(
            apply_type_arguments(&id, &Named::Function(0x10), "int parse(char *s)"),
            json!({"binary_id": id, "address": "0x10", "by": "user", "signature": "int parse(char *s)"})
        );
        assert_eq!(
            apply_type_arguments(&id, &Named::Global(0x20), "MODE"),
            json!({"binary_id": id, "address": "0x20", "by": "user", "global": true, "type": "MODE"})
        );
        let variable = Named::Variable { function: 0x10, identifier: "v3".into() };
        assert_eq!(apply_type_arguments(&id, &variable, "HANDLE")["variable"], "v3");
        assert_eq!(annotate_edit(&Edit::SetType(variable), "HANDLE"), None);
    }

    #[test]
    fn the_type_field_starts_from_the_declaration() {
        let lines = [
            "uint64_t sub_10(uint64_t rcx) {",
            "    uint32_t local_8;",
            "    extern uint32_t g_180005010;",
            "    uint8_t buf_20[0x400];",
            "    uint64_t *v3, v4;",
            "    return v4;",
        ];
        assert_eq!(declared_type(&lines, "local_8").as_deref(), Some("uint32_t"));
        assert_eq!(declared_type(&lines, "buf_20").as_deref(), Some("uint8_t"));
        assert_eq!(declared_type(&lines, "v3").as_deref(), Some("uint64_t *"));
        assert_eq!(declared_type(&lines, "v4").as_deref(), Some("uint64_t"));
        assert_eq!(declared_type(&lines, "v9"), None);
    }
}
