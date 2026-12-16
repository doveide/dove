//! `instructions_at`: native instructions decoded linearly from an address,
//! with their original bytes, file offsets and direct branch and call
//! targets; and `function_at`, for the extent of the function to decode.

use serde_json::{Value, json};

use super::common::{BinaryRef, Status, hex, malformed_rows, parse_address, parse_rows, partial_reasons, string_list};
use super::decompile::{hex_size, instruction_bytes};
use super::text;

/// `instructions_at` arguments.
#[derive(Debug, Clone, PartialEq)]
pub struct InstructionsAt {
    /// The tool takes an imported binary's ID only.
    pub binary_id: String,
    /// An instruction boundary.
    pub address: u64,
    pub count: usize,
}

impl InstructionsAt {
    pub const MAX_COUNT: usize = 64;

    pub fn arguments(&self) -> Value {
        json!({
            "binary_id": self.binary_id,
            "address": hex(self.address),
            "count": self.count.clamp(1, Self::MAX_COUNT),
        })
    }
}

/// What a direct branch or call operand reaches.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Target {
    pub address: u64,
    /// `branch`, `call`, or another kind the engine names.
    pub kind: String,
    /// The name at the target, when the engine knows one.
    pub name: Option<String>,
}

impl Target {
    pub fn is_call(&self) -> bool {
        self.kind == "call"
    }
}

/// One decoded instruction with its original bytes (observed).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Instruction {
    pub address: u64,
    pub size: u64,
    /// Hexadecimal digits.
    pub bytes: String,
    /// The disassembly as shown (escaped).
    pub text: String,
    /// The original, for copying, when escaping changed it.
    pub raw_text: Option<String>,
    pub file_offset: Option<u64>,
    pub target: Option<Target>,
}

/// Prefixes written before a mnemonic, as part of it.
const PREFIXES: [&str; 9] = ["lock", "rep", "repe", "repz", "repne", "repnz", "notrack", "bnd", "xacquire"];

impl Instruction {
    pub fn parse(value: &Value) -> Option<Instruction> {
        let address = parse_address(&value["address"])?;
        let bytes = instruction_bytes(value)?;
        let size = value["size"].as_u64().unwrap_or_else(|| hex_size(&bytes));
        let (text, raw_text) =
            match value["instruction"].as_str().or_else(|| value["text"].as_str()).or_else(|| value["disassembly"].as_str()) {
                Some(shown) => text::listing(shown),
                None => {
                    let mnemonic = value["mnemonic"].as_str().unwrap_or("");
                    let operands = value["operands"].as_str().unwrap_or("");
                    text::listing(format!("{mnemonic} {operands}").trim())
                }
            };
        let target = parse_address(&value["target"]).map(|target| Target {
            address: target,
            kind: value["target_kind"].as_str().map_or_else(String::new, text::label),
            name: value["target_name"].as_str().map(text::label),
        });
        Some(Instruction { address, size, bytes, text, raw_text, file_offset: value["file_offset"].as_u64(), target })
    }

    /// The mnemonic (with its prefixes) and the operands.
    pub fn split(&self) -> (&str, &str) {
        let text = self.text.trim();
        let mut end = 0;
        for word in text.split(' ') {
            let word_end = end + word.len();
            end = word_end;
            if !PREFIXES.contains(&word.to_ascii_lowercase().as_str()) {
                break;
            }
            end += 1;
        }
        let end = end.min(text.len());
        (&text[..end], text[end..].trim_start())
    }

    /// The address after this instruction.
    pub fn end(&self) -> u64 {
        self.address.saturating_add(self.size.max(1))
    }

    pub fn contains(&self, address: u64) -> bool {
        (self.address..self.end()).contains(&address)
    }

    /// The text to copy.
    pub fn copy_text(&self) -> &str {
        self.raw_text.as_deref().unwrap_or(&self.text)
    }
}

/// A page of `instructions_at`.
#[derive(Debug, Clone, Default)]
pub struct InstructionPage {
    pub status: Status,
    pub instructions: Vec<Instruction>,
    /// Where decoding continues.
    pub next_address: Option<u64>,
    pub warnings: Vec<String>,
    pub message: Option<String>,
}

impl InstructionPage {
    pub fn parse(reply: &Value) -> InstructionPage {
        let rows = reply["instructions"].as_array().or_else(|| reply["rows"].as_array());
        let (instructions, skipped) = parse_rows(rows.map_or(&[], Vec::as_slice), Instruction::parse);
        let mut warnings = partial_reasons(reply);
        warnings.extend(string_list(&reply["warnings"]));
        if skipped > 0 {
            warnings.insert(0, malformed_rows(skipped, "instruction"));
        }
        let next_address = parse_address(&reply["next_address"])
            .or_else(|| instructions.last().map(Instruction::end))
            .filter(|next| instructions.first().is_none_or(|first| *next > first.address));
        InstructionPage {
            status: Status::parse(&reply["status"]).with_skipped(skipped),
            instructions,
            next_address,
            warnings,
            message: reply["message"].as_str().map(text::label),
        }
    }
}

/// `function_at` arguments: the function holding an address.
#[derive(Debug, Clone, PartialEq)]
pub struct FunctionAt {
    pub binary: BinaryRef,
    pub address: u64,
}

impl FunctionAt {
    pub fn arguments(&self) -> Value {
        let mut arguments = json!({"address": hex(self.address)});
        self.binary.insert(&mut arguments);
        arguments
    }
}

/// A function's start and end (exclusive), as `function_at` found them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionExtent {
    pub start: u64,
    pub end: u64,
    pub name: Option<String>,
}

impl FunctionExtent {
    pub fn parse(reply: &Value) -> Option<FunctionExtent> {
        let function = &reply["function"];
        let start = parse_address(&function["address"])?;
        let end = parse_address(&function["end"]).or_else(|| start.checked_add(function["size"].as_u64()?))?;
        (end > start).then(|| FunctionExtent { start, end, name: function["name"].as_str().map(text::label) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "867816f8a714a87f5f573ebbe3a526931fbe787cc03b4ec7ac8a970c9d8c0264";

    #[test]
    fn a_page_reads_rows_targets_and_where_to_continue() {
        let page = InstructionPage::parse(&json!({
            "address": "0x140005384", "binary_id": ID, "next_address": "0x1400053ef", "status": "complete",
            "instructions": [
                {"address": "0x140005384", "bytes": "48895c2418", "file_offset": 21380, "instruction": "mov [rsp+18h],rbx", "size": 5, "source_index": 0},
                {"address": "0x1400053e5", "bytes": "f3a4", "file_offset": 21477, "instruction": "rep movsb", "size": 2},
                {"address": "0x1400053ea", "bytes": "e83f120000", "file_offset": 21482, "instruction": "call 000000014000662Eh", "size": 5,
                 "target": "0x14000662e", "target_kind": "call", "target_name": "memset", "target_name_source": "import_stub"}
            ]
        }));
        assert_eq!(page.status, Status::Complete);
        assert_eq!(page.next_address, Some(0x1_4000_53ef));
        let [mov, rep, call] = &page.instructions[..] else { panic!("three rows") };
        assert_eq!(mov.split(), ("mov", "[rsp+18h],rbx"));
        assert_eq!((mov.file_offset, mov.end()), (Some(21380), 0x1_4000_5389));
        assert_eq!(rep.split(), ("rep movsb", ""));
        assert_eq!(call.split(), ("call", "000000014000662Eh"));
        let target = call.target.as_ref().unwrap();
        assert!(target.is_call());
        assert_eq!((target.address, target.name.as_deref()), (0x1_4000_662e, Some("memset")));
        assert!(call.contains(0x1_4000_53ee) && !call.contains(0x1_4000_53ef));
    }

    #[test]
    fn malformed_rows_make_the_page_partial_and_bad_bytes_are_not_evidence() {
        let page = InstructionPage::parse(&json!({"status": "complete", "instructions": [
            {"address": "0x10", "bytes": "90", "instruction": "nop"},
            {"address": "0x11", "bytes": "zz", "instruction": "nop"},
            null
        ]}));
        assert_eq!(page.status, Status::Partial);
        assert_eq!(page.instructions.len(), 1);
        assert_eq!(page.instructions[0].size, 1);
        // Without next_address, decoding continues after the last row.
        assert_eq!(page.next_address, Some(0x11));
        assert_eq!(page.warnings, ["Could not read 2 malformed instruction rows."]);
        // A next address that goes back is not followed.
        let page = InstructionPage::parse(&json!({"status": "complete", "next_address": "0x10",
            "instructions": [{"address": "0x10", "bytes": "90", "instruction": "nop"}]}));
        assert_eq!(page.next_address, None);
    }

    #[test]
    fn requests_name_the_binary_and_bound_the_count() {
        let arguments = InstructionsAt { binary_id: ID.to_owned(), address: 0x1_4000_5384, count: 500 }.arguments();
        assert_eq!(arguments, json!({"binary_id": ID, "address": "0x140005384", "count": 64}));
    }

    #[test]
    fn a_function_extent_reads_its_end_or_size() {
        let reply = json!({"function": {"address": "0x140005384", "confidence": "runtime_table", "end": "0x1400064a3"}, "match": "body"});
        assert_eq!(FunctionExtent::parse(&reply), Some(FunctionExtent { start: 0x1_4000_5384, end: 0x1_4000_64a3, name: None }));
        let reply = json!({"function": {"address": "0x10", "size": 32, "name": "f"}});
        assert_eq!(FunctionExtent::parse(&reply).map(|extent| extent.end), Some(0x30));
        assert_eq!(FunctionExtent::parse(&json!({"function": {"address": "0x10", "end": "0x10"}})), None);
        assert_eq!(FunctionExtent::parse(&json!({"status": "not_found"})), None);
    }
}
