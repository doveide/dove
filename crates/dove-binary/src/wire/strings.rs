//! `search_strings` pages the binary's string index; a string's users come
//! from `xrefs` on its address, grouped by the function that holds each
//! site.
//!
//! A string's bytes are observed; its encoding, boundaries and users are
//! inferred (an empty user list is not evidence that nothing uses it).

use serde_json::{Value, json};

use super::common::{Status, hex, page_number, parse_address, partial_reasons, reply_message, string_list};
use super::text;

/// Rows a page: the engine's largest page for both tools.
pub const PAGE: usize = 256;

/// One encoding the index keeps strings of.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StringEncoding {
    Ascii,
    Utf8,
    Utf16,
}

impl StringEncoding {
    pub const ALL: [StringEncoding; 3] = [StringEncoding::Ascii, StringEncoding::Utf8, StringEncoding::Utf16];

    pub fn label(self) -> &'static str {
        match self {
            StringEncoding::Ascii => "ASCII",
            StringEncoding::Utf8 => "UTF-8",
            StringEncoding::Utf16 => "UTF-16",
        }
    }

    fn argument(self) -> &'static str {
        match self {
            StringEncoding::Ascii => "ascii",
            StringEncoding::Utf8 => "utf8",
            StringEncoding::Utf16 => "utf16le",
        }
    }
}

/// Which strings a page lists.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct StringQuery {
    /// Text the strings contain (any case); empty for all.
    pub text: String,
    /// One encoding only.
    pub encoding: Option<StringEncoding>,
    /// Least decoded characters (the index holds strings of 4 or more).
    pub min_length: Option<usize>,
}

impl StringQuery {
    /// The arguments of one page: [`PAGE`] strings from `offset`.
    pub fn arguments(&self, binary_id: &str, offset: usize) -> Value {
        let mut arguments = json!({
            "binary_id": binary_id,
            "offset": offset,
            "limit": PAGE,
            "ignore_case": true,
        });
        let text = self.text.trim();
        if !text.is_empty() {
            arguments["query"] = json!(text);
        }
        if let Some(encoding) = self.encoding {
            arguments["encoding"] = json!(encoding.argument());
        }
        if let Some(min_length) = self.min_length {
            arguments["min_length"] = json!(min_length);
        }
        arguments
    }
}

/// One string of the index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StringRow {
    /// Where the loader maps it; none for bytes outside the image (headers,
    /// overlays).
    pub address: Option<u64>,
    pub file_offset: u64,
    pub byte_length: u64,
    /// The text for one listing line (escaped).
    pub text: String,
    /// The original for copying, when the shown text differs.
    pub raw_text: Option<String>,
    /// The index keeps the first 256 bytes of a longer string.
    pub text_truncated: bool,
    pub encoding: String,
    pub section: Option<String>,
    /// `high`, `medium` or `low`: how likely the bytes are text.
    pub confidence: Option<String>,
}

impl StringRow {
    fn parse(row: &Value) -> Result<StringRow, String> {
        let value = required_text(row, "text")?;
        let (text, raw_text) = text::listing(value);
        Ok(StringRow {
            address: parse_address(&row["address"]),
            file_offset: required_number(row, "file_offset")?,
            byte_length: required_number(row, "byte_length")?,
            text,
            raw_text,
            text_truncated: value.len() > text::MAX_VALUE_BYTES || row["text_truncated"].as_bool().unwrap_or(false),
            encoding: text::label(required_text(row, "encoding")?),
            section: row["section"].as_str().map(text::label),
            confidence: row["confidence"].as_str().map(text::label),
        })
    }

    /// The exact text, for copying.
    pub fn copy_text(&self) -> &str {
        self.raw_text.as_deref().unwrap_or(&self.text)
    }
}

/// One page of `search_strings`.
#[derive(Debug, Clone, Default)]
pub struct StringPage {
    pub status: Status,
    pub rows: Vec<StringRow>,
    pub total: Option<usize>,
    pub next_offset: Option<usize>,
    /// Why the answer is partial, the index's warnings and the engine's notes.
    pub warnings: Vec<String>,
    /// What the whole index holds, whatever the query.
    pub coverage: Option<Coverage>,
}

/// The string index's counts (`index.coverage`): every string, and those
/// of each encoding.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Coverage {
    pub strings: usize,
    pub ascii: usize,
    pub utf8: usize,
    pub utf16: usize,
}

impl Coverage {
    fn parse(index: &Value) -> Option<Coverage> {
        let coverage = &index["coverage"];
        let count = |key: &str| coverage[key].as_u64().map(|count| count as usize);
        Some(Coverage {
            strings: count("strings")?,
            ascii: count("ascii").unwrap_or(0),
            utf8: count("utf8").unwrap_or(0),
            utf16: count("utf16le").unwrap_or(0),
        })
    }
}

impl StringPage {
    pub fn parse(reply: &Value) -> Result<StringPage, String> {
        let status = Status::parse(&reply["status"]);
        let rows = match reply["strings"].as_array() {
            Some(rows) => rows.iter().map(StringRow::parse).collect::<Result<_, _>>()?,
            None if !status.has_answer() => Vec::new(),
            None => return Err(reply_message(reply, "The string search returned no strings.")),
        };
        let mut warnings = partial_reasons(reply);
        warnings.extend(string_list(&reply["warnings"]));
        for field in ["note", "message"] {
            if let Some(message) = reply[field].as_str() {
                warnings.push(text::label(message));
            }
        }
        warnings.extend(string_list(&reply["index"]["warnings"]));
        if let Some(stop) = reply.get("stopped").filter(|value| !value.is_null()) {
            let reason = stop.as_str().map_or_else(|| stop.to_string(), str::to_owned);
            warnings.push(text::label(&format!("The string search stopped early ({reason}).")));
        }
        Ok(StringPage {
            status,
            rows,
            total: page_number(&reply["total"]),
            next_offset: page_number(&reply["next_offset"]),
            warnings,
            coverage: Coverage::parse(&reply["index"]),
        })
    }
}

/// The functions that use one address: the sites of each, in the order
/// the engine listed them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Users {
    /// References in all pages (more than the sites listed when the reply
    /// was cut).
    pub total: usize,
    pub functions: Vec<UserFunction>,
    /// The engine's index is partial: zero is not evidence of none.
    pub partial: bool,
    /// The engine's word on what the rows mean.
    pub note: Option<String>,
}

/// A function that uses an address, and where.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UserFunction {
    /// Its start; none for a site no indexed function holds.
    pub address: Option<u64>,
    /// Its saved or engine name, as a label.
    pub name: Option<String>,
    pub sites: Vec<u64>,
}

impl Users {
    /// `xrefs` arguments for the users of `address`: one page of the most
    /// rows the tool returns.
    pub fn arguments(binary_id: &str, address: u64) -> Value {
        json!({
            "binary_id": binary_id,
            "address": hex(address),
            "limit": PAGE,
        })
    }

    pub fn parse(reply: &Value) -> Result<Users, String> {
        let status = Status::parse(&reply["status"]);
        let Some(rows) = reply["references"].as_array() else {
            // An address nothing indexed refers to: an answer, inconclusive.
            if status == Status::NotFound {
                return Ok(Users { partial: true, note: reply["message"].as_str().map(text::label), ..Users::default() });
            }
            return Err(reply_message(reply, "The reference search returned no references."));
        };
        let mut functions: Vec<UserFunction> = Vec::new();
        for row in rows {
            // Data words do not run; only instruction sites use a string.
            if matches!(row["kind"].as_str(), Some("data_word" | "pointer")) {
                continue;
            }
            let Some(site) = parse_address(&row["source"]) else { continue };
            let function = &row["function"];
            let address = parse_address(&function["address"]);
            let name = function["annotation"]["name"].as_str().or_else(|| function["name"].as_str()).map(text::label);
            match functions.iter_mut().find(|user| user.address == address && address.is_some()) {
                Some(user) => user.sites.push(site),
                None => functions.push(UserFunction { address, name, sites: vec![site] }),
            }
        }
        let listed = functions.iter().map(|user| user.sites.len()).sum::<usize>();
        Ok(Users {
            total: page_number(&reply["total"]).unwrap_or(listed).max(listed),
            functions,
            partial: status != Status::Complete,
            note: reply["note"].as_str().map(text::label),
        })
    }

    /// Where to go for a click: the first site, in its function.
    pub fn first(&self) -> Option<(u64, Option<u64>)> {
        let user = self.functions.first()?;
        Some((*user.sites.first()?, user.address))
    }
}

fn required_number(row: &Value, field: &str) -> Result<u64, String> {
    row[field].as_u64().ok_or_else(|| format!("A string row has no valid {field}."))
}

fn required_text<'a>(row: &'a Value, field: &str) -> Result<&'a str, String> {
    row[field].as_str().ok_or_else(|| format!("A string row has no valid {field}."))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Shaped like `search_strings` on a small test program with query `error`.
    fn strings() -> Value {
        json!({
            "index": {"status": "complete", "warnings": [], "coverage": {"strings": 536, "ascii": 495, "utf16le": 24, "utf8": 17}},
            "next_offset": 2, "offset": 0, "status": "complete", "total": 5,
            "strings": [
                {"address": "0x140009b5a", "byte_length": 12, "chars": 12, "confidence": "high", "encoding": "ascii",
                 "file_offset": 39770, "section": ".rdata", "text": "log_error", "text_truncated": false},
                {"address": null, "byte_length": 44, "confidence": "medium", "encoding": "ascii", "file_offset": 77,
                 "section": null, "text": "!This program cannot\r\n be run\u{202e}", "text_truncated": false},
            ],
            "untrusted_text": "…"
        })
    }

    #[test]
    fn strings_keep_their_place_and_are_escaped_for_a_row() {
        let page = StringPage::parse(&strings()).unwrap();
        assert_eq!((page.total, page.next_offset), (Some(5), Some(2)));
        let [mapped, header] = &page.rows[..] else { panic!("two rows") };
        assert_eq!(mapped.address, Some(0x1_4000_9b5a));
        assert_eq!(mapped.section.as_deref(), Some(".rdata"));
        assert_eq!(mapped.text, "log_error");
        assert_eq!(mapped.copy_text(), "log_error");
        assert_eq!(header.address, None);
        assert!(!header.text.contains('\n') && !header.text.contains('\u{202e}'), "{}", header.text);
        assert_eq!(header.copy_text(), "!This program cannot\r\n be run\u{202e}");
        assert!(page.warnings.is_empty());
        assert_eq!(page.coverage, Some(Coverage { strings: 536, ascii: 495, utf8: 17, utf16: 24 }));
    }

    #[test]
    fn a_malformed_row_fails_the_page_and_preparing_has_no_rows() {
        let mut reply = strings();
        reply["strings"][0]["file_offset"] = json!("x");
        assert!(StringPage::parse(&reply).is_err());
        let preparing = StringPage::parse(&json!({"status": "preparing"})).unwrap();
        assert!(preparing.rows.is_empty());
        assert_eq!(preparing.status, Status::Preparing);
        let stopped = StringPage::parse(&json!({"status": "partial", "strings": [], "stopped": "budget"})).unwrap();
        assert_eq!(stopped.warnings, ["The string search stopped early (budget)."]);
    }

    #[test]
    fn arguments_trim_the_query_and_page_by_offset() {
        let query = StringQuery { text: "  usage ".into(), encoding: Some(StringEncoding::Utf16), min_length: Some(6) };
        let arguments = query.arguments("b", 512);
        assert_eq!(arguments["query"], "usage");
        assert_eq!(arguments["encoding"], "utf16le");
        assert_eq!(arguments["limit"], PAGE);
        assert_eq!(arguments["offset"], 512);
        assert_eq!(arguments["min_length"], 6);
        let all = StringQuery { text: " ".into(), ..StringQuery::default() }.arguments("b", 0);
        assert!(all.get("query").is_none() && all.get("min_length").is_none() && all.get("encoding").is_none());
    }

    #[test]
    fn users_are_grouped_by_function() {
        // Shaped like `xrefs` on a string of a small test program.
        let reply = json!({
            "status": "partial", "total": 4, "partial": ["reference_index"],
            "references": [
                {"function": {"address": "0x140005384"}, "kind": "data_address", "source": "0x140005566", "target": "0x140008740"},
                {"function": {"address": "0x140001000", "name": "main", "annotation": {"name": "entry\u{202e}"}}, "kind": "data_address", "source": "0x140001010"},
                {"function": {"address": "0x140005384"}, "kind": "data_address", "source": "0x1400055a0"},
                {"kind": "data_word", "source": "0x14000c000"},
            ]
        });
        let users = Users::parse(&reply).unwrap();
        assert_eq!(users.total, 4);
        assert!(users.partial);
        assert_eq!(users.functions.len(), 2);
        assert_eq!(users.functions[0].sites, [0x1_4000_5566, 0x1_4000_55a0]);
        assert_eq!(users.functions[1].name.as_deref(), Some(r"entry\u{202e}"));
        assert_eq!(users.first(), Some((0x1_4000_5566, Some(0x1_4000_5384))));
        assert_eq!(Users::arguments("b", 0x1_4000_8740)["address"], "0x140008740");
    }

    #[test]
    fn no_users_is_an_inconclusive_answer_not_an_error() {
        let none =
            Users::parse(&json!({"status": "complete", "total": 0, "references": [], "note": "An empty answer is not evidence."})).unwrap();
        assert_eq!((none.total, none.first(), none.partial), (0, None, false));
        assert_eq!(none.note.as_deref(), Some("An empty answer is not evidence."));
        let unknown = Users::parse(&json!({"status": "not_found", "message": "No indexed reference."})).unwrap();
        assert!(unknown.partial && unknown.functions.is_empty());
        assert_eq!(Users::parse(&json!({"status": "failed", "message": "boom"})).unwrap_err(), "boom");
    }
}
