//! Code search: text the code uses (`find_string`: each site that encodes a
//! matching string's address), byte patterns (`search_bytes`), instruction
//! patterns (`search_instructions`) and constants (`search_constants`),
//! paged by an opaque cursor (a text search's offset, as text). Matched
//! bytes and instructions are observed; the function that holds a hit and
//! a constant's label are inferred.

use serde_json::{Value, json};

use super::common::{Status, parse_address, partial_reasons, reply_message, string_list};
use super::text;

/// Hits a page: the engine's largest page.
pub const PAGE: usize = 256;

/// Strings a text search reads a page (the tool's largest page), and the
/// sites listed for each.
pub const TEXT_PAGE: usize = 32;
const TEXT_SITES: usize = 32;

/// What a search looks for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum SearchKind {
    #[default]
    Text,
    Bytes,
    Instructions,
    Constants,
}

/// Where a search looks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Scope {
    /// Every mapped byte (bytes), every function (instructions), code and
    /// data (constants).
    #[default]
    WholeFile,
    /// Bytes: also headers and overlays, which no loader maps.
    EveryByte,
    /// Constants: instruction operands only.
    Code,
    /// Constants: data words only.
    Data,
}

impl Scope {
    pub fn label(self) -> &'static str {
        match self {
            Scope::WholeFile => "Whole file",
            Scope::EveryByte => "Whole file and headers",
            Scope::Code => "Code",
            Scope::Data => "Data",
        }
    }
}

impl SearchKind {
    pub const ALL: [SearchKind; 4] = [SearchKind::Text, SearchKind::Bytes, SearchKind::Instructions, SearchKind::Constants];

    pub fn label(self) -> &'static str {
        match self {
            SearchKind::Text => "Text",
            SearchKind::Bytes => "Bytes",
            SearchKind::Instructions => "Instructions",
            SearchKind::Constants => "Constants",
        }
    }

    pub fn tool(self) -> &'static str {
        match self {
            SearchKind::Text => "find_string",
            SearchKind::Bytes => "search_bytes",
            SearchKind::Instructions => "search_instructions",
            SearchKind::Constants => "search_constants",
        }
    }

    /// The scopes the tool can search, the first its default.
    pub fn scopes(self) -> &'static [Scope] {
        match self {
            SearchKind::Bytes => &[Scope::WholeFile, Scope::EveryByte],
            SearchKind::Constants => &[Scope::WholeFile, Scope::Code, Scope::Data],
            SearchKind::Text | SearchKind::Instructions => &[Scope::WholeFile],
        }
    }

    /// The pattern field's placeholder.
    pub fn placeholder(self) -> &'static str {
        match self {
            SearchKind::Text => "Text in a string",
            SearchKind::Bytes => "48 8B ?? 24",
            SearchKind::Instructions => "call ->name",
            SearchKind::Constants => "0x68, 104 or crc32",
        }
    }

    /// What the mode finds and how to write it, under the field.
    pub fn hint(self) -> &'static str {
        match self {
            SearchKind::Text => "Finds the code that uses a string holding the text.",
            SearchKind::Bytes => "Finds the bytes anywhere in the file. ?? is any byte, ? one nibble (4?).",
            SearchKind::Instructions => {
                "Finds instructions: mnemonic op, op, separated by ;. _ is any operand; reg, imm, mem, ->name for a call target."
            }
            SearchKind::Constants => "Finds the value in instructions and data. Known constants include crc32, aes_sbox and sha256_k.",
        }
    }

    /// The arguments for one page in `scope`, `None` for an empty query. A
    /// constant is a `value` when it reads as a number, else a well-known
    /// `name`. Hits name their function (`build_functions`). A text search's
    /// cursor is the offset among matching strings.
    pub fn arguments(self, binary_id: &str, query: &str, scope: Scope, cursor: Option<&str>) -> Option<Value> {
        let query = query.trim();
        if query.is_empty() {
            return None;
        }
        if self == SearchKind::Text {
            let offset = cursor.and_then(|cursor| cursor.parse::<usize>().ok()).unwrap_or(0);
            return Some(json!({
                "binary_id": binary_id, "text": query, "ignore_case": true,
                "offset": offset, "limit": TEXT_PAGE, "max_references": TEXT_SITES,
            }));
        }
        let mut arguments = json!({
            "binary_id": binary_id,
            "limit": PAGE,
            "build_functions": true,
        });
        match self {
            SearchKind::Text => {}
            SearchKind::Bytes | SearchKind::Instructions => arguments["pattern"] = json!(query),
            SearchKind::Constants => {
                let number = match query.strip_prefix('-').unwrap_or(query) {
                    digits if digits.starts_with("0x") || digits.starts_with("0X") => u64::from_str_radix(&digits[2..], 16).is_ok(),
                    digits => digits.parse::<u64>().is_ok(),
                };
                arguments[if number { "value" } else { "name" }] = json!(query);
            }
        }
        match (self, scope) {
            (SearchKind::Bytes, Scope::EveryByte) => arguments["scope"] = json!("file"),
            (SearchKind::Constants, Scope::Code) => arguments["where"] = json!("code"),
            (SearchKind::Constants, Scope::Data) => arguments["where"] = json!("data"),
            _ => {}
        }
        if let Some(cursor) = cursor {
            arguments["cursor"] = json!(cursor);
        }
        Some(arguments)
    }

    /// Read one page of this kind's reply.
    pub fn parse(self, reply: &Value) -> Result<HitPage, String> {
        match self {
            SearchKind::Text => HitPage::parse_text(reply),
            _ => HitPage::parse(reply),
        }
    }
}

/// One match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    /// None for bytes outside the loaded image.
    pub address: Option<u64>,
    pub file_offset: Option<u64>,
    pub section: Option<String>,
    /// The matched bytes, `48 8b 5c 24`.
    pub bytes: Option<String>,
    /// The instruction text (instructions joined by `; `), or a constant
    /// hit's kind and width.
    pub text: Option<String>,
    /// `text` is instructions (the engine's, MASM-style), not a kind.
    pub instruction: bool,
    /// The original text for copying when the shown text differs.
    pub raw_text: Option<String>,
    /// The function that holds the hit (inferred).
    pub function: Option<u64>,
    pub function_name: Option<String>,
    /// A constant's well-known name and form, `crc32 polynomial_reflected`
    /// (inferred from equality).
    pub label: Option<String>,
}

impl Hit {
    fn parse(hit: &Value) -> Hit {
        let function = if hit["function"].is_object() { &hit["function"] } else { &hit["reached_in"] };
        let instruction = hit["text"].as_str().map(str::to_owned).or_else(|| {
            let instructions = hit["instructions"].as_array()?;
            let texts: Vec<&str> = instructions.iter().filter_map(|insn| insn["text"].as_str()).collect();
            (!texts.is_empty()).then(|| texts.join("; "))
        });
        let is_instruction = instruction.is_some();
        let text = instruction.or_else(|| {
            hit["kind"].as_str().map(|kind| match hit["width"].as_u64() {
                Some(width) => format!("{kind} · {width}-bit"),
                None => kind.to_owned(),
            })
        });
        let (text, raw_text) = text.as_deref().map_or((None, None), |value| {
            let (shown, raw) = text::listing(value);
            (Some(shown), raw)
        });
        let label = &hit["label"];
        let label = label["name"].as_str().map(|name| match label["form"].as_str() {
            Some(form) => text::label(&format!("{name} {form}")),
            None => text::label(name),
        });
        Hit {
            address: parse_address(&hit["address"]),
            file_offset: hit["file_offset"].as_u64(),
            section: hit["section"].as_str().map(text::label),
            bytes: hit["bytes"]
                .as_str()
                .filter(|bytes| bytes.len() <= text::MAX_VALUE_BYTES && bytes.bytes().all(|byte| byte.is_ascii_hexdigit() || byte == b' '))
                .map(str::to_owned),
            text,
            instruction: is_instruction,
            raw_text,
            function: parse_address(&function["address"]),
            function_name: function["name"].as_str().map(text::label),
            label,
        }
    }

    /// How many bytes the hit covers, from its byte text.
    pub fn byte_count(&self) -> Option<u64> {
        let count = self.bytes.as_deref()?.split_whitespace().map(|token| token.len().div_ceil(2)).sum::<usize>();
        (count > 0).then_some(count as u64)
    }
}

/// One page of hits.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HitPage {
    pub status: Status,
    pub hits: Vec<Hit>,
    pub total: Option<u64>,
    /// The scan stopped early: `total` is a lower bound.
    pub total_at_least: bool,
    /// Pass as `cursor`, with the same other arguments, for the next page.
    pub next_cursor: Option<String>,
    /// Why the answer is partial.
    pub warnings: Vec<String>,
    /// Why there is no answer (unsupported, not found).
    pub message: Option<String>,
}

impl HitPage {
    pub fn parse(reply: &Value) -> Result<HitPage, String> {
        let status = Status::parse(&reply["status"]);
        let Some(hits) = reply["hits"].as_array() else {
            if matches!(status, Status::Unsupported | Status::NotFound | Status::Preparing) {
                return Ok(HitPage { message: reply["message"].as_str().map(text::label), status, ..HitPage::default() });
            }
            return Err(reply_message(reply, "The search returned no hits."));
        };
        let (total, total_at_least) = match reply["total"].as_u64() {
            Some(total) => (Some(total), false),
            None => (reply["total_at_least"].as_u64(), true),
        };
        let mut warnings = partial_reasons(reply);
        warnings.extend(string_list(&reply["warnings"]));
        Ok(HitPage {
            hits: hits.iter().map(Hit::parse).collect(),
            status,
            total,
            total_at_least,
            next_cursor: reply["next_cursor"].as_str().map(str::to_owned),
            warnings,
            message: None,
        })
    }

    /// A `find_string` page: one hit per site that encodes a matching
    /// string's address, labelled with the string. The next page starts at
    /// `next_offset` among the strings.
    pub fn parse_text(reply: &Value) -> Result<HitPage, String> {
        let status = Status::parse(&reply["status"]);
        let Some(strings) = reply["strings"].as_array() else {
            if matches!(status, Status::Unsupported | Status::NotFound | Status::Preparing) {
                return Ok(HitPage { message: reply["message"].as_str().map(text::label), status, ..HitPage::default() });
            }
            return Err(reply_message(reply, "The text search returned no strings."));
        };
        let mut hits = Vec::new();
        for string in strings {
            let label = string["text"].as_str().map(text::label);
            for function in string["functions"].as_array().into_iter().flatten() {
                let address = parse_address(&function["address"]);
                let name = function["annotation"]["name"].as_str().or_else(|| function["name"].as_str()).map(text::label);
                for site in function["sites"].as_array().into_iter().flatten() {
                    hits.push(Hit {
                        address: parse_address(site),
                        file_offset: None,
                        section: None,
                        bytes: None,
                        text: None,
                        instruction: false,
                        raw_text: None,
                        function: address,
                        function_name: name.clone(),
                        label: label.clone(),
                    });
                }
            }
        }
        let mut warnings = partial_reasons(reply);
        warnings.extend(string_list(&reply["warnings"]));
        Ok(HitPage {
            status,
            hits,
            total: None,
            total_at_least: false,
            next_cursor: reply["next_offset"].as_u64().map(|offset| offset.to_string()),
            warnings,
            message: None,
        })
    }
}

/// How the hits read under the field: "6 hits in 4 functions" (the
/// engine's total when it gave one; "256+ hits" while more pages wait).
pub fn hits_text(hits: &[Hit], total: Option<u64>, more: bool) -> String {
    let functions = group_by_function(hits).iter().filter(|group| group.function.is_some()).count();
    let functions = if functions == 1 { "1 function".to_owned() } else { format!("{functions} functions") };
    format!("{} in {functions}", hits_count(hits, total, more))
}

/// "6 hits", "1 hit", "64+ hits" while more pages remain.
pub fn hits_count(hits: &[Hit], total: Option<u64>, more: bool) -> String {
    match total {
        Some(1) => "1 hit".to_owned(),
        Some(total) => format!("{total} hits"),
        None if more => format!("{}+ hits", hits.len()),
        None if hits.len() == 1 => "1 hit".to_owned(),
        None => format!("{} hits", hits.len()),
    }
}

/// Hits of one function, in the order the function first appears.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HitGroup {
    /// None for hits no indexed function holds (data, gaps).
    pub function: Option<u64>,
    pub name: Option<String>,
    /// Indexes into the hits.
    pub hits: Vec<usize>,
}

/// Group `hits` by the function that holds each.
pub fn group_by_function(hits: &[Hit]) -> Vec<HitGroup> {
    let mut groups: Vec<HitGroup> = Vec::new();
    for (index, hit) in hits.iter().enumerate() {
        match groups.iter_mut().find(|group| group.function == hit.function) {
            Some(group) => {
                group.hits.push(index);
                if group.name.is_none() {
                    group.name.clone_from(&hit.function_name);
                }
            }
            None => groups.push(HitGroup { function: hit.function, name: hit.function_name.clone(), hits: vec![index] }),
        }
    }
    groups
}

/// A well-known constant `search_constants` takes by name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownConstant {
    pub name: String,
    pub description: Option<String>,
    /// Its forms (`polynomial_reflected`, `table_reflected_head`, ...).
    pub forms: Vec<String>,
}

impl KnownConstant {
    /// `search_constants` arguments that list the well-known constants.
    pub fn list_arguments(binary_id: &str) -> Value {
        json!({ "binary_id": binary_id, "list": true })
    }

    pub fn parse_list(reply: &Value) -> Result<Vec<KnownConstant>, String> {
        let Some(constants) = reply["constants"].as_array() else {
            return Err(reply_message(reply, "The engine listed no constants."));
        };
        Ok(constants
            .iter()
            .filter_map(|constant| {
                Some(KnownConstant {
                    name: text::label(constant["name"].as_str()?),
                    description: constant["description"].as_str().map(text::label),
                    forms: constant["forms"]
                        .as_array()
                        .map(|forms| forms.iter().filter_map(|form| form["form"].as_str().map(text::label)).collect())
                        .unwrap_or_default(),
                })
            })
            .collect())
    }
}

/// Whether `query` reads as a byte pattern: hex digit pairs and `?`/`??`
/// wildcards, spaced or not.
pub fn is_byte_pattern(query: &str) -> bool {
    let mut tokens = query.split_whitespace().peekable();
    tokens.peek().is_some()
        && tokens.all(|token| token == "?" || (token.len() % 2 == 0 && token.chars().all(|c| c.is_ascii_hexdigit() || c == '?')))
}

/// Whether a Bytes query looks like an instruction instead (`call
/// ->malloc`, `mov rax, rbx`): it starts with a mnemonic-like word and is
/// not a byte pattern. Such a query gets an offer to search instructions.
pub fn suggests_instruction(kind: SearchKind, query: &str) -> bool {
    let query = query.trim();
    let Some(first) = query.split_whitespace().next() else {
        return false;
    };
    kind == SearchKind::Bytes
        && !is_byte_pattern(query)
        && first.starts_with(|c: char| c.is_ascii_alphabetic())
        && first.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_'))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Shaped like `search_bytes` `48 8B ?? 24` on a small test program.
    fn bytes_reply() -> Value {
        json!({
            "binary_id": "8".repeat(64), "functions": "stored", "status": "complete", "total": 113, "returned": 3,
            "hits": [
                {"address": "0x1400012df", "bytes": "48 8b 5c 24", "file_offset": 4831,
                 "function": {"address": "0x140001140", "name": null}, "section": ".text"},
                {"address": "0x1400013ca", "bytes": "48 8b 4c 24", "file_offset": 5066,
                 "function": {"address": "0x140001370", "name": "main"}, "section": ".text"},
                {"address": "0x1400012e4", "bytes": "48 8b 74 24", "file_offset": 4836,
                 "function": {"address": "0x140001140", "name": null}, "section": ".text"},
            ],
            "inferred": ["function"],
            "next_cursor": "c1.e713e4c28b29bc5c.0.0.919.a",
        })
    }

    #[test]
    fn byte_hits_name_their_function_and_cursor() {
        let page = HitPage::parse(&bytes_reply()).unwrap();
        let hit = &page.hits[0];
        assert_eq!(hit.address, Some(0x1_4000_12df));
        assert_eq!(hit.function, Some(0x1_4000_1140));
        assert_eq!(hit.bytes.as_deref(), Some("48 8b 5c 24"));
        assert_eq!(hit.byte_count(), Some(4));
        assert_eq!(hit.section.as_deref(), Some(".text"));
        assert_eq!((page.total, page.total_at_least), (Some(113), false));
        assert_eq!(page.next_cursor.as_deref(), Some("c1.e713e4c28b29bc5c.0.0.919.a"));
        let groups = group_by_function(&page.hits);
        assert_eq!(groups.len(), 2);
        assert_eq!((groups[0].function, &groups[0].hits[..]), (Some(0x1_4000_1140), &[0, 2][..]));
        assert_eq!(groups[1].name.as_deref(), Some("main"));
    }

    #[test]
    fn constant_and_instruction_hits_keep_their_text() {
        let page = HitPage::parse(&json!({
            "status": "partial", "total_at_least": 5, "next_cursor": "c", "partial": ["function_index"],
            "hits": [
                {"address": "0x100000700", "bytes": "00 a0 01 91", "kind": "immediate", "reached": "function_graph",
                 "reached_in": {"address": "0x100000700", "name": null}, "text": "add x0, x0, #0x68", "value": "0x68", "width": 32},
                {"address": "0x140001000", "kind": "data", "width": 32, "label": {"name": "crc32", "form": "polynomial_reflected"}},
                {"address": "0x140002000", "instructions": [{"text": "mov ecx, 5"}, {"text": "call 0x140003000\u{202e}"}]},
            ],
        }))
        .unwrap();
        assert!(page.total_at_least);
        assert_eq!(page.total, Some(5));
        assert_eq!(page.warnings, ["function_index: incomplete"]);
        assert_eq!(page.hits[0].text.as_deref(), Some("add x0, x0, #0x68"));
        assert_eq!(page.hits[0].function, Some(0x1_0000_0700));
        assert_eq!(page.hits[1].text.as_deref(), Some("data · 32-bit"));
        assert_eq!(page.hits[1].label.as_deref(), Some("crc32 polynomial_reflected"));
        assert_eq!(page.hits[1].function, None);
        assert_eq!(page.hits[2].text.as_deref(), Some(r"mov ecx, 5; call 0x140003000\u{202e}"));
        assert!(page.hits[2].raw_text.is_some());
        let empty = HitPage::parse(&json!({"status": "complete", "total": 0, "hits": [], "next_cursor": null})).unwrap();
        assert!(empty.hits.is_empty() && empty.next_cursor.is_none());
        let unsupported = HitPage::parse(&json!({"status": "unsupported", "message": "MIPS is not decoded"})).unwrap();
        assert_eq!(unsupported.message.as_deref(), Some("MIPS is not decoded"));
        assert!(HitPage::parse(&json!({"status": "failed", "message": "operand constraint `*` is not understood"})).is_err());
    }

    #[test]
    fn arguments_name_a_pattern_value_or_constant() {
        let whole = Scope::WholeFile;
        let value = SearchKind::Constants.arguments("b", "0x68", whole, None).unwrap();
        assert_eq!(value["value"], "0x68");
        assert!(value.get("name").is_none() && value.get("where").is_none());
        assert_eq!(SearchKind::Constants.arguments("b", "-104", whole, None).unwrap()["value"], "-104");
        let named = SearchKind::Constants.arguments("b", " crc32 ", Scope::Data, Some("c1.x")).unwrap();
        assert_eq!(
            (named["name"].as_str(), named["cursor"].as_str(), named["where"].as_str()),
            (Some("crc32"), Some("c1.x"), Some("data"))
        );
        let bytes = SearchKind::Bytes.arguments("b", "48 8B ?? 24", Scope::EveryByte, None).unwrap();
        assert_eq!((bytes["pattern"].as_str(), bytes["scope"].as_str()), (Some("48 8B ?? 24"), Some("file")));
        assert_eq!(bytes["build_functions"], true);
        assert_eq!(bytes["limit"], PAGE);
        assert_eq!(SearchKind::Instructions.arguments("b", "call ->name", whole, None).unwrap()["pattern"], "call ->name");
        assert!(SearchKind::Instructions.arguments("b", "  ", whole, None).is_none());
        let text = SearchKind::Text.arguments("b", "UTF-8", whole, Some("32")).unwrap();
        assert_eq!(
            (text["text"].as_str(), text["offset"].as_u64(), text["limit"].as_u64()),
            (Some("UTF-8"), Some(32), Some(TEXT_PAGE as u64))
        );
    }

    #[test]
    fn a_text_search_lists_each_site_under_its_function() {
        // Shaped like `find_string` "USAGE" on a small test program.
        let page = SearchKind::Text
            .parse(&json!({"status": "partial", "total": 2, "next_offset": 8, "strings": [
                {"address": "0x140008740", "text": "USAGE", "references_total": 2, "functions": [
                    {"address": "0x140005384", "sites": ["0x140005566", "0x1400055a0"]}]},
                {"address": "0x140008918", "text": "usage.pdb", "references_total": 0, "functions": []},
            ]}))
            .unwrap();
        assert_eq!(page.hits.iter().map(|hit| hit.address).collect::<Vec<_>>(), [Some(0x1_4000_5566), Some(0x1_4000_55a0)]);
        assert_eq!(page.hits[0].function, Some(0x1_4000_5384));
        assert_eq!(page.hits[0].label.as_deref(), Some("USAGE"));
        assert_eq!(page.next_cursor.as_deref(), Some("8"));
        assert_eq!(hits_text(&page.hits, None, false), "2 hits in 1 function");
        assert_eq!(hits_text(&page.hits[..1], None, true), "1+ hits in 1 function");
        assert_eq!(hits_text(&page.hits, Some(6), true), "6 hits in 1 function");
    }

    #[test]
    fn the_constant_list_reads_names_and_forms() {
        let list = KnownConstant::parse_list(&json!({"status": "complete", "total": 2, "constants": [
            {"name": "crc32", "description": "CRC-32 (IEEE 802.3, zlib, PNG)", "forms": [
                {"form": "polynomial_reflected", "kind": "value32", "value": "0xedb88320"},
                {"form": "table_reflected_head", "kind": "words32", "value": ["0x00000000", "0x77073096"]}]},
            {"name": "magic_png", "forms": []},
            {"description": "no name"},
        ]}))
        .unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].forms, ["polynomial_reflected", "table_reflected_head"]);
        assert_eq!(list[1].name, "magic_png");
        assert!(KnownConstant::parse_list(&json!({"status": "failed"})).is_err());
        assert_eq!(KnownConstant::list_arguments("b"), json!({"binary_id": "b", "list": true}));
    }

    #[test]
    fn mnemonics_typed_as_bytes_offer_an_instruction_search() {
        assert!(suggests_instruction(SearchKind::Bytes, " call ->malloc"));
        assert!(suggests_instruction(SearchKind::Bytes, "mov rax, rbx"));
        assert!(!suggests_instruction(SearchKind::Bytes, "48 8b ?? 24"));
        assert!(!suggests_instruction(SearchKind::Bytes, "c0035fd6"));
        assert!(!suggests_instruction(SearchKind::Bytes, "dead"));
        assert!(!suggests_instruction(SearchKind::Instructions, "call"));
        assert!(is_byte_pattern("48 8B ?? 24") && is_byte_pattern("4? ?8"));
        assert!(!is_byte_pattern("48 8b ? 2") && !is_byte_pattern(""));
    }
}
