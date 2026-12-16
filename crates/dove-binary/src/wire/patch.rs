//! Patching instructions in a copy (frame C4): `assemble` (encode and
//! check an instruction, saving nothing), `patch` (a named set of byte
//! changes kept in the analysis, never in the file), `patches` (the sets,
//! or one set's changes), `patch_preview` (each affected function's
//! assembly and pseudocode before and after, as unified diffs), and the
//! answer of writing a patched copy (`Engine::write_patched_copy`, which is
//! `patch_write`'s).

use serde_json::{Value, json};

use super::common::{Status, hex, parse_address};
use super::text;

/// `assemble` arguments: `text` encoded at `address` of the binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assemble {
    pub binary_id: String,
    pub address: u64,
    /// One or more instructions, separated by `;`.
    pub text: String,
}

impl Assemble {
    pub fn arguments(&self) -> Value {
        json!({"binary_id": self.binary_id, "address": hex(self.address), "text": self.text})
    }
}

/// One instruction as encoded, and the decoder's reading of its bytes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Encoded {
    pub address: u64,
    /// Hexadecimal digits.
    pub bytes: String,
    /// The decoder's text (`mov esi,3`).
    pub decoded: String,
    /// The text it was asked for.
    pub source: String,
}

impl Encoded {
    fn parse(value: &Value) -> Option<Encoded> {
        Some(Encoded {
            address: parse_address(&value["address"])?,
            bytes: hex_digits(&value["bytes"])?,
            decoded: text::label(value["decoded"].as_str().unwrap_or_default()),
            source: text::label(value["source"].as_str().unwrap_or_default()),
        })
    }
}

/// What `assemble` answered: the encoding, or why there is none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Assembled {
    Encoded {
        bytes: String,
        length: u64,
        instructions: Vec<Encoded>,
    },
    /// The text does not assemble (`invalid`, `unsupported`).
    Refused {
        message: String,
    },
}

impl Assembled {
    pub fn parse(reply: &Value) -> Assembled {
        match (Status::parse(&reply["status"]), hex_digits(&reply["bytes"])) {
            (Status::Complete, Some(bytes)) => Assembled::Encoded {
                length: reply["length"].as_u64().unwrap_or(bytes.len() as u64 / 2),
                instructions: rows(&reply["instructions"], Encoded::parse),
                bytes,
            },
            _ => Assembled::Refused { message: message(reply, "the instruction doesn't assemble") },
        }
    }
}

/// An operation of a `patch` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    /// Assemble `text` over the instruction(s) at `address`; the rest of
    /// the replaced bytes become nops.
    Assemble { address: u64, text: String },
    /// Exactly these bytes (hex digits) at `address`.
    Bytes { address: u64, hex: String },
    /// Take operation `id` out of the set.
    Remove { id: u64 },
}

impl Op {
    fn value(&self) -> Value {
        match self {
            Op::Assemble { address, text } => json!({"kind": "assemble", "address": hex(*address), "text": text}),
            Op::Bytes { address, hex: bytes } => json!({"kind": "bytes", "address": hex(*address), "hex": bytes}),
            Op::Remove { id } => json!({"kind": "remove", "id": id}),
        }
    }
}

/// `patch` arguments: change set `set` (created on first use) by `ops`, or
/// drop it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Patch {
    pub binary_id: String,
    pub set: String,
    pub ops: Vec<Op>,
    pub drop: bool,
}

impl Patch {
    /// A set name the engine takes: 1 to 64 of `A-Z a-z 0-9 _ . -`.
    pub fn valid_name(name: &str) -> bool {
        (1..=64).contains(&name.len()) && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'))
    }

    pub fn arguments(&self) -> Value {
        let mut arguments = json!({"binary_id": self.binary_id, "set": self.set, "by": "user"});
        if self.drop {
            arguments["drop"] = json!(true);
        } else {
            arguments["ops"] = Value::Array(self.ops.iter().map(Op::value).collect());
        }
        arguments
    }
}

/// What a `patch` call did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Patched {
    /// Saved as a new version (or, for a drop, removed).
    Applied { added: Vec<Change>, set: Option<SetSummary> },
    /// Nothing changed: the set already was so.
    Unchanged,
    /// Nothing was saved; each refused operation's reason.
    Rejected { reasons: Vec<String> },
}

impl Patched {
    pub fn parse(reply: &Value) -> Patched {
        match reply["status"].as_str() {
            Some("applied") => Patched::Applied {
                added: rows(&reply["added"], Change::parse),
                set: reply.get("set").filter(|set| set.is_object()).and_then(SetSummary::parse),
            },
            Some("unchanged") => Patched::Unchanged,
            _ => {
                let mut reasons: Vec<String> = reply["errors"]
                    .as_array()
                    .map(|errors| errors.iter().filter_map(|error| error["message"].as_str().map(text::label)).collect())
                    .unwrap_or_default();
                if reasons.is_empty() {
                    reasons.push(message(reply, "the patch was refused"));
                }
                Patched::Rejected { reasons }
            }
        }
    }
}

/// A patch set, as `patches` lists it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SetSummary {
    pub name: String,
    /// Its operations.
    pub ops: usize,
    /// Bytes it changes.
    pub bytes: u64,
    pub version: u64,
    /// `user` or `agent` (who saved its last version).
    pub by: Option<String>,
    pub author: Option<String>,
    pub description: Option<String>,
    pub time_ms: Option<u64>,
}

impl SetSummary {
    fn parse(value: &Value) -> Option<SetSummary> {
        Some(SetSummary {
            name: value["name"].as_str()?.to_owned(),
            ops: value["ops"].as_u64().unwrap_or(0) as usize,
            bytes: value["bytes"].as_u64().unwrap_or(0),
            version: value["version"].as_u64().unwrap_or(0),
            by: value["by"].as_str().map(text::label),
            author: value["author"].as_str().map(text::label),
            description: value["description"].as_str().map(text::document),
            time_ms: value["time_ms"].as_u64(),
        })
    }

    /// Who saved it: an agent's set shows the same way as yours.
    pub fn by_agent(&self) -> bool {
        self.by.as_deref() == Some("agent")
    }
}

/// The sets `patches` lists (without `set`).
pub fn parse_sets(reply: &Value) -> Vec<SetSummary> {
    rows(&reply["sets"], SetSummary::parse)
}

/// One change of a set.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Change {
    pub id: u64,
    /// `assemble`, `bytes`, `fill`.
    pub kind: String,
    pub address: u64,
    pub length: u64,
    /// The new bytes, hex digits.
    pub bytes: String,
    /// The file's bytes there, hex digits.
    pub original: String,
    pub file_offset: Option<u64>,
    pub function: Option<u64>,
    /// Instructions the change overwrote.
    pub replaced: Option<u64>,
    /// Trailing nop bytes after the assembled code.
    pub padding: u64,
    /// The text it was assembled from.
    pub source: Option<String>,
    pub instructions: Vec<Encoded>,
}

impl Change {
    fn parse(value: &Value) -> Option<Change> {
        Some(Change {
            id: value["id"].as_u64()?,
            kind: value["kind"].as_str().map(text::label).unwrap_or_default(),
            address: parse_address(&value["address"])?,
            length: value["length"].as_u64().unwrap_or(0),
            bytes: hex_digits(&value["bytes"]).unwrap_or_default(),
            original: hex_digits(&value["original"]).unwrap_or_default(),
            file_offset: parse_address(&value["file_offset"]),
            function: parse_address(&value["function"]),
            replaced: value["replaced"].as_u64(),
            padding: value["padding"].as_u64().unwrap_or(0),
            source: value["source"].as_str().map(text::label),
            instructions: rows(&value["instructions"], Encoded::parse),
        })
    }
}

/// `patches` arguments: the sets, or one set's changes.
pub fn patches_arguments(binary_id: &str, set: Option<&str>) -> Value {
    let mut arguments = json!({"binary_id": binary_id, "limit": 256});
    if let Some(set) = set {
        arguments["set"] = json!(set);
        arguments["detail"] = json!("full");
    }
    arguments
}

/// One set's changes (`patches` with `set`), or none when it is gone.
pub fn parse_set(reply: &Value) -> Option<(SetSummary, Vec<Change>)> {
    let summary = SetSummary::parse(&reply["set"])?;
    Some((summary, rows(&reply["ops"], Change::parse)))
}

/// A unified diff line of a preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffLine {
    Same(String),
    Removed(String),
    Added(String),
}

impl DiffLine {
    fn parse(line: &str) -> DiffLine {
        if let Some(rest) = line.strip_prefix("- ").or_else(|| line.strip_prefix('-')) {
            DiffLine::Removed(text::line(rest))
        } else if let Some(rest) = line.strip_prefix("+ ").or_else(|| line.strip_prefix('+')) {
            DiffLine::Added(text::line(rest))
        } else {
            let rest = line.strip_prefix("  ").or_else(|| line.strip_prefix(' ')).unwrap_or(line);
            DiffLine::Same(text::line(rest))
        }
    }

    pub fn text(&self) -> &str {
        match self {
            DiffLine::Same(text) | DiffLine::Removed(text) | DiffLine::Added(text) => text,
        }
    }

    pub fn changed(&self) -> bool {
        !matches!(self, DiffLine::Same(_))
    }
}

/// A line of an assembly diff: `0x14000102f  b803000000 mov eax,3`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AsmLine {
    pub address: u64,
    pub bytes: String,
    pub text: String,
}

impl AsmLine {
    pub fn parse(line: &str) -> Option<AsmLine> {
        let line = line.trim_start();
        let (address, rest) = line.split_once(char::is_whitespace)?;
        let (bytes, text) = rest.trim_start().split_once(' ').unwrap_or((rest.trim_start(), ""));
        Some(AsmLine {
            address: parse_address(&json!(address))?,
            bytes: bytes.bytes().all(|byte| byte.is_ascii_hexdigit()).then(|| bytes.to_owned())?,
            text: text.trim().to_owned(),
        })
    }
}

/// One affected function of a preview.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Affected {
    pub function: Option<u64>,
    pub assembly: Vec<DiffLine>,
    pub pseudocode: Vec<DiffLine>,
    /// Both sides' pseudocode decompiled.
    pub pseudocode_complete: bool,
}

/// `patch_preview` arguments for set `set`.
pub fn preview_arguments(binary_id: &str, set: &str) -> Value {
    json!({"binary_id": binary_id, "set": set, "limit": 16})
}

/// The affected functions of a `patch_preview` reply.
pub fn parse_preview(reply: &Value) -> Vec<Affected> {
    let diff = |value: &Value| -> Vec<DiffLine> {
        value["lines"].as_array().map(|lines| lines.iter().filter_map(Value::as_str).map(DiffLine::parse).collect()).unwrap_or_default()
    };
    reply["groups"]
        .as_array()
        .map(|groups| {
            groups
                .iter()
                .map(|group| Affected {
                    function: parse_address(&group["function"]),
                    assembly: diff(&group["disassembly_diff"]),
                    pseudocode: diff(&group["pseudocode_diff"]),
                    pseudocode_complete: group["original"]["decompilation"] == "complete"
                        && group["patched"]["decompilation"] == "complete",
                })
                .collect()
        })
        .unwrap_or_default()
}

/// What writing a patched copy did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Written {
    Written {
        path: String,
        sha256: Option<String>,
        /// What the copy fixed in the format ("the PE checksum was
        /// recomputed: 0x0005af26 → 0x00059b08").
        fixes: Vec<String>,
        /// What it could not keep (a signature that no longer matches).
        notes: Vec<String>,
    },
    /// Nothing was written (`exists`: never over a file).
    Refused { reason: String, message: String },
}

impl Written {
    pub fn parse(reply: &Value) -> Written {
        if reply["status"] != "written" {
            return Written::Refused {
                reason: reply["reason"].as_str().map(text::label).unwrap_or_default(),
                message: message(reply, "the patched copy wasn't written"),
            };
        }
        let fixes = reply["format_fixes"]
            .as_array()
            .map(|fixes| {
                fixes
                    .iter()
                    .map(|fix| match (fix["fix"].as_str(), fix["original"].as_str(), fix["written"].as_str()) {
                        (Some("pe_checksum"), Some(original), Some(written)) => {
                            format!("The PE checksum was recomputed: {} \u{2192} {}", text::label(original), text::label(written))
                        }
                        _ => text::label(fix["fix"].as_str().unwrap_or("format fix")),
                    })
                    .collect()
            })
            .unwrap_or_default();
        Written::Written {
            path: text::label(reply["output"]["path"].as_str().unwrap_or_default()),
            sha256: reply["output"]["sha256"].as_str().map(text::label),
            fixes,
            notes: reply["format_notes"]
                .as_array()
                .map(|notes| notes.iter().filter_map(Value::as_str).map(text::document).collect())
                .unwrap_or_default(),
        }
    }
}

fn hex_digits(value: &Value) -> Option<String> {
    let digits = value.as_str()?;
    (digits.len() % 2 == 0 && digits.len() <= 8192 && digits.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| digits.to_ascii_lowercase())
}

fn rows<T>(value: &Value, parse: impl FnMut(&Value) -> Option<T>) -> Vec<T> {
    value.as_array().map(|rows| rows.iter().filter_map(parse).collect()).unwrap_or_default()
}

fn message(reply: &Value, fallback: &str) -> String {
    text::label(reply["message"].as_str().unwrap_or(fallback))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `tests/fixtures/patch-call.exe` (ours: see the fixtures' README),
    /// whose `read_mark` at `0x140001000` calls `CreateFileW` at
    /// `0x14000102f` (`ff 15 a3 10 00 00`). The replies below are in the
    /// engine's shape, trimmed.
    const FIXTURE: &[u8] = include_bytes!("../../tests/fixtures/patch-call.exe");
    const ID: &str = "81662f65f533affc8677a5b069c3c689c174cd9b776f0bc69c6384cdfe303840";

    #[test]
    fn an_instruction_assembles_or_says_why_not() {
        let reply = json!({
            "address": "0x14000102f", "architecture": "x86_64", "binary_id": ID,
            "at": {"executable": true, "file_offset": "0x42f", "region": ".text"},
            "bytes": "b803000000",
            "instructions": [{"address": "0x14000102f", "bytes": "b803000000", "decoded": "mov eax,3", "source": "mov eax, 3"}],
            "length": 5, "status": "complete"
        });
        let Assembled::Encoded { bytes, length, instructions } = Assembled::parse(&reply) else { panic!("refused") };
        assert_eq!((bytes.as_str(), length), ("b803000000", 5));
        assert_eq!(instructions[0].decoded, "mov eax,3");
        let bad = json!({
            "address": "0x14000102f", "instruction": 1, "reason": "invalid", "status": "invalid",
            "message": "`bogus`: a name is accepted as a branch target or inside brackets as a RIP-relative memory operand"
        });
        assert!(matches!(Assembled::parse(&bad), Assembled::Refused { message } if message.starts_with("`bogus`")));
        let arguments = Assemble { binary_id: ID.into(), address: 0x14000102f, text: "mov eax, 3".into() }.arguments();
        assert_eq!(arguments["address"], "0x14000102f");
    }

    #[test]
    fn a_patch_call_saves_drops_or_is_refused() {
        let arguments = Patch {
            binary_id: ID.into(),
            set: "no-file".into(),
            ops: vec![Op::Assemble { address: 0x14000102f, text: "mov eax, 3".into() }],
            drop: false,
        }
        .arguments();
        assert_eq!(arguments["ops"][0], json!({"kind": "assemble", "address": "0x14000102f", "text": "mov eax, 3"}));
        assert_eq!(arguments["by"], "user");
        let drop = Patch { binary_id: ID.into(), set: "no-file".into(), ops: Vec::new(), drop: true }.arguments();
        assert!(drop["drop"] == true && drop.get("ops").is_none());
        assert!(Patch::valid_name("no-file") && !Patch::valid_name("a b") && !Patch::valid_name(""));

        let applied = json!({
            "added": [{
                "address": "0x14000102f", "bytes": "b80300000090", "file_offset": "0x42f", "function": "0x140001000", "id": 1,
                "instructions": [{"address": "0x14000102f", "bytes": "b803000000", "decoded": "mov eax,3", "source": "mov eax, 3"}],
                "kind": "assemble", "length": 6, "original": "ff15a3100000", "padding": 1, "region": ".text", "replaced": 1, "source": "mov eax, 3"
            }],
            "annotation_revision": 1, "binary_id": ID, "removed": [],
            "set": {"architecture": "x86_64", "bytes": 6, "description": null, "name": "no-file", "ops": 1, "version": 1},
            "status": "applied"
        });
        let Patched::Applied { added, set } = Patched::parse(&applied) else { panic!("not applied") };
        assert_eq!(added[0].original, "ff15a3100000");
        assert_eq!((added[0].padding, added[0].file_offset, added[0].function), (1, Some(0x42f), Some(0x140001000)));
        assert_eq!(set.map(|set| (set.name, set.ops, set.version)), Some(("no-file".to_owned(), 1, 1)));
        let rejected = json!({
            "status": "rejected", "set": "s", "version": 0,
            "errors": [{"index": 0, "reason": "overrun", "message": "the code runs into the next function"}],
            "message": "nothing was saved: every operation of a call applies, or none"
        });
        assert_eq!(Patched::parse(&rejected), Patched::Rejected { reasons: vec!["the code runs into the next function".into()] });
    }

    #[test]
    fn sets_list_with_who_saved_them() {
        let reply = json!({
            "annotation_revision": 1, "binary_id": ID, "next_offset": null, "offset": 0, "status": "complete", "total": 2,
            "sets": [
                {"architecture": "x86_64", "author": null, "by": "agent", "bytes": 6, "description": null,
                 "name": "no-file", "ops": 1, "time_ms": 1797282318120u64, "version": 1},
                {"architecture": "x86_64", "by": "user", "bytes": 1, "name": "mine", "ops": 1, "version": 3}
            ]
        });
        let sets = parse_sets(&reply);
        assert_eq!(sets.len(), 2);
        assert!(sets[0].by_agent() && !sets[1].by_agent());
        assert_eq!(patches_arguments(ID, Some("no-file"))["detail"], "full");
        assert!(parse_set(&json!({"status": "not_found"})).is_none());
    }

    #[test]
    fn a_preview_carries_both_diffs() {
        let reply = json!({
            "groups": [{
                "changes": [{"address": "0x14000102f", "file_offset": "0x42f", "op": 1, "original": "ff15a3100000", "patched": "b80300000090"}],
                "disassembly_diff": {"lines": [
                    "  0x14000102c  4531c9 xor r9d,r9d",
                    "- 0x14000102f  ff15a3100000 call qword ptr [1400020d8h]",
                    "+ 0x14000102f  b803000000 mov eax,3",
                    "+ 0x140001034  90 nop"
                ]},
                "function": "0x140001000",
                "original": {"decompilation": "complete"}, "patched": {"decompilation": "complete"},
                "pseudocode_diff": {"lines": [
                    "  int32_t sub_140001000(LPCWSTR rcx) {",
                    "-     HANDLE v1 = CreateFileW(rcx, 0x80000000, 1, 0, 3, 0x80, 0);",
                    "+     HANDLE v1 = 3;"
                ]}
            }],
            "status": "complete", "total_groups": 1
        });
        let affected = parse_preview(&reply);
        assert_eq!(affected[0].function, Some(0x140001000));
        assert!(affected[0].pseudocode_complete);
        assert_eq!(affected[0].pseudocode[1], DiffLine::Removed("    HANDLE v1 = CreateFileW(rcx, 0x80000000, 1, 0, 3, 0x80, 0);".into()));
        assert_eq!(affected[0].pseudocode[0], DiffLine::Same("int32_t sub_140001000(LPCWSTR rcx) {".into()));
        let nop = AsmLine::parse(affected[0].assembly[3].text()).unwrap();
        assert_eq!(nop, AsmLine { address: 0x140001034, bytes: "90".into(), text: "nop".into() });
        let call = AsmLine::parse(affected[0].assembly[1].text()).unwrap();
        assert_eq!(call.text, "call qword ptr [1400020d8h]");
    }

    /// Frame C4 end to end on the fixture, through the calls the Patch tab
    /// makes: type over its CreateFileW call (an indirect call, 6 bytes)
    /// with `mov eax, 3` (5 bytes, so a nop fills the gap), save the
    /// patched copy where the user picks, and read its bytes.
    #[test]
    fn a_patched_copy_has_the_new_bytes_and_the_original_none() {
        use crate::{Client, Config, Engine};

        let scratch = std::env::temp_dir().join(format!("dove-binary-patch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&scratch);
        let (project, saved) = (scratch.join("project"), scratch.join("saved"));
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&saved).unwrap();
        std::fs::write(project.join("patch-call.exe"), FIXTURE).unwrap();
        let config =
            Config { workers: Some(1), in_process: true, patch_output: Some(scratch.join("store").join("patches")), ..Config::default() };
        let engine = Engine::new(scratch.join("store"), config);
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(async {
            let client = Client::connect(&engine, Some(&project)).await.expect("connects");
            let imported = client.call("import_artifact", json!({"path": "patch-call.exe"})).await.expect("imports");
            assert_eq!(imported["binary_id"], ID, "the fixture is the one the README names");
            let hits =
                client.call("search_instructions", json!({"binary_id": ID, "pattern": "call ->CreateFileW"})).await.expect("searches");
            let hit = &hits["hits"][0];
            let address = parse_address(&hit["address"]).expect("the fixture calls CreateFileW");
            assert_eq!(address, 0x14000102f, "{hit}");
            let offset = hit["file_offset"].as_u64().expect("a file offset") as usize;
            assert_eq!(FIXTURE[offset..offset + 6], [0xff, 0x15, 0xa3, 0x10, 0x00, 0x00], "the call is there");

            let assembled =
                client.call("assemble", Assemble { binary_id: ID.into(), address, text: "mov eax, 3".into() }.arguments()).await.unwrap();
            assert!(matches!(Assembled::parse(&assembled), Assembled::Encoded { length: 5, .. }), "{assembled}");
            let set = "no-file";
            let request = Patch {
                binary_id: ID.into(),
                set: set.into(),
                ops: vec![Op::Assemble { address, text: "mov eax, 3".into() }],
                drop: false,
            };
            let applied = client.call("patch", request.arguments()).await.unwrap();
            let Patched::Applied { added, .. } = Patched::parse(&applied) else { panic!("not applied: {applied}") };
            assert_eq!((added[0].bytes.as_str(), added[0].padding, added[0].original.as_str()), ("b80300000090", 1, "ff15a3100000"));
            let (summary, changes) = parse_set(&client.call("patches", patches_arguments(ID, Some(set))).await.unwrap()).expect("the set");
            assert_eq!((summary.ops, changes.len()), (1, 1));
            let listed = parse_sets(&client.call("patches", patches_arguments(ID, None)).await.unwrap());
            assert!(listed.iter().any(|summary| summary.name == set && !summary.by_agent()), "yours: {listed:?}");
            let preview = parse_preview(&client.call("patch_preview", preview_arguments(ID, set)).await.unwrap());
            assert!(
                preview[0].assembly.iter().any(|line| matches!(line, DiffLine::Added(text) if text.contains("mov eax,3"))),
                "{preview:?}"
            );

            let out = saved.join("patch-call-no-file.exe");
            let written = Written::parse(&engine.write_patched_copy(Some(&project), ID, set, &out).await.expect("written"));
            let Written::Written { notes, .. } = &written else { panic!("{written:?}") };
            assert!(notes.iter().any(|note| note.contains("CheckSum field was 0")), "the linker set no checksum: {notes:?}");
            let copy = std::fs::read(&out).unwrap();
            assert_eq!(copy.len(), FIXTURE.len());
            assert_eq!(copy[offset..offset + 6], [0xb8, 0x03, 0x00, 0x00, 0x00, 0x90]);
            assert!(copy[..offset] == FIXTURE[..offset] && copy[offset + 6..] == FIXTURE[offset + 6..], "only the patched bytes differ");
            assert_eq!(std::fs::read(project.join("patch-call.exe")).unwrap(), FIXTURE, "the original never changes");
            let again = Written::parse(&engine.write_patched_copy(Some(&project), ID, set, &out).await.expect("an answer"));
            assert!(matches!(again, Written::Refused { ref reason, .. } if reason == "exists"), "{again:?}");
            assert_eq!(std::fs::read(&out).unwrap(), copy, "an existing file is never replaced");

            let request = Patch { binary_id: ID.into(), set: set.into(), ops: Vec::new(), drop: true };
            assert!(matches!(Patched::parse(&client.call("patch", request.arguments()).await.unwrap()), Patched::Applied { .. }));
            let sets = parse_sets(&client.call("patches", patches_arguments(ID, None)).await.unwrap());
            assert!(sets.iter().all(|summary| summary.name != set), "discarded");
        });
        drop(runtime);
        drop(engine);
        let _ = std::fs::remove_dir_all(&scratch);
    }

    #[test]
    fn a_written_copy_says_what_it_fixed_and_a_refusal_why() {
        let reply = json!({
            "binary_id": ID,
            "changes": [{"address": "0x14000102f", "file_offset": "0x42f", "kind": "patch", "length": 6, "op": 1,
                         "original": "ff15a3100000", "patched": "b80300000090"}],
            "format_fixes": [{"fix": "pe_checksum", "original": "0x0000a1b2", "written": "0x0000a3c4"}],
            "format_notes": ["the Authenticode signature (certificate table at file offset 0x600, 512 bytes) no longer matches the file"],
            "message": "the original input is unchanged; the patched copy is a new file (import it by path to analyse it)",
            "output": {"format": "pe", "path": "C:\\tmp\\patch-call-no-file.exe", "sha256": "a037", "size": 2048},
            "status": "written"
        });
        let Written::Written { path, fixes, notes, .. } = Written::parse(&reply) else { panic!("not written") };
        assert_eq!(path, "C:\\tmp\\patch-call-no-file.exe");
        assert_eq!(fixes, ["The PE checksum was recomputed: 0x0000a1b2 \u{2192} 0x0000a3c4"]);
        assert!(notes[0].starts_with("the Authenticode signature"));
        let exists = json!({"status": "rejected", "reason": "exists", "message": "C:\\tmp\\patch-call-no-file.exe exists; choose a new output path"});
        assert!(matches!(Written::parse(&exists), Written::Refused { reason, .. } if reason == "exists"));
    }
}
