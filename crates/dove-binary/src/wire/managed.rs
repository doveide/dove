//! Managed and bytecode methods as pseudocode (states 16, 17; D1): a .NET
//! (CIL) method, a Java class method, an Android (Dalvik) method or a
//! WebAssembly function. Each runtime has a pair of tools: one builds and
//! pins the pseudocode (`decompile_cil_method`, `decompile_jvm_method`,
//! `decompile_dex_method`, `decompile_wasm_function`) and answers its
//! artifact; the other reads it page by page by that pin
//! (`read_cil_decompilation`, …). Every line is one instruction with its
//! byte offset in the method body (the module, for WebAssembly), its
//! bytes and its text; the lines carry no token evidence.

use serde_json::{Value, json};

use super::common::{Status, page_number, reply_message};
use super::decompile::{PseudoLine, SourceSpan, instruction_bytes};
use super::text;

/// The rows asked per page (the tools allow 64, 128 for WebAssembly).
pub const PAGE: usize = 64;
/// JSON bytes per reply.
pub const REPLY_BYTES: usize = 256 * 1024;

/// What runs the method.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Runtime {
    Dex,
    Cil,
    Jvm,
    Wasm,
}

impl Runtime {
    /// The tool that builds and pins the pseudocode.
    pub fn build_tool(self) -> &'static str {
        match self {
            Runtime::Dex => "decompile_dex_method",
            Runtime::Cil => "decompile_cil_method",
            Runtime::Jvm => "decompile_jvm_method",
            Runtime::Wasm => "decompile_wasm_function",
        }
    }

    /// The tool that reads the pinned pseudocode.
    pub fn read_tool(self) -> &'static str {
        match self {
            Runtime::Dex => "read_dex_decompilation",
            Runtime::Cil => "read_cil_decompilation",
            Runtime::Jvm => "read_jvm_decompilation",
            Runtime::Wasm => "read_wasm_decompilation",
        }
    }
}

/// Which method of its binary.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MethodSelector {
    Dex {
        class_index: usize,
        method_index: u32,
    },
    /// A MethodDef token (`0x06000042`).
    Cil {
        token: u32,
    },
    Jvm {
        method_index: usize,
    },
    Wasm {
        index: u32,
    },
}

impl MethodSelector {
    pub fn runtime(&self) -> Runtime {
        match self {
            MethodSelector::Dex { .. } => Runtime::Dex,
            MethodSelector::Cil { .. } => Runtime::Cil,
            MethodSelector::Jvm { .. } => Runtime::Jvm,
            MethodSelector::Wasm { .. } => Runtime::Wasm,
        }
    }

    fn insert(&self, arguments: &mut Value) {
        match *self {
            MethodSelector::Dex { class_index, method_index } => {
                arguments["class_index"] = json!(class_index);
                arguments["method_index"] = json!(method_index);
            }
            MethodSelector::Cil { token } => arguments["token"] = json!(format!("0x{token:08x}")),
            MethodSelector::Jvm { method_index } => arguments["method_index"] = json!(method_index),
            MethodSelector::Wasm { index } => arguments["index"] = json!(index),
        }
    }
}

/// A method of a member binary (classes.dex, a .class, a module: its own
/// ID, not the container's).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Method {
    pub binary_id: String,
    pub selector: MethodSelector,
    pub name: String,
}

impl Method {
    /// The arguments that build and pin the pseudocode.
    pub fn build_arguments(&self) -> Value {
        let mut arguments = json!({ "binary_id": self.binary_id });
        self.selector.insert(&mut arguments);
        arguments
    }

    /// The arguments that read the page at `offset` of the pin.
    pub fn read_arguments(&self, artifact_id: &str, offset: usize) -> Value {
        let mut arguments = json!({
            "binary_id": self.binary_id,
            "artifact_id": artifact_id,
            "offset": offset,
            "limit": PAGE,
            "max_reply_bytes": REPLY_BYTES,
        });
        self.selector.insert(&mut arguments);
        arguments
    }
}

/// The pinned pseudocode, as the build tool and each page describe it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Artifact {
    pub artifact_id: Option<String>,
    /// The method as its metadata names it: `DetectEncoding`,
    /// `main(String[])`. WebAssembly names functions only by their exports
    /// ([`export_name`]).
    pub name: Option<String>,
    pub status: Status,
    pub line_count: Option<usize>,
    pub diagnostics: Vec<String>,
    /// Instructions (operators) the pseudocode does not model.
    pub unmodeled: usize,
}

impl Artifact {
    /// An artifact object: the build tool's reply, or a page's `artifact`.
    pub fn parse(value: &Value) -> Artifact {
        let status = match &value["status"] {
            // WebAssembly writes its status as an object.
            Value::Object(fields) => Status::parse(fields.get("status").or_else(|| fields.get("kind")).unwrap_or(&Value::Null)),
            other => Status::parse(other),
        };
        let mut diagnostics: Vec<String> =
            value["diagnostics"].as_array().into_iter().flatten().filter_map(Value::as_str).map(text::label).collect();
        if let Some(message) = value["diagnostic"]["message"].as_str().or_else(|| value["diagnostic"].as_str()) {
            diagnostics.push(text::label(message));
        }
        // CIL names the method in `source`; Java in `method`, with its
        // descriptor.
        let method = &value["method"];
        let name = value["source"]["method_name"].as_str().map(text::label).or_else(|| {
            let name = method["name"]["value"].as_str()?;
            Some(text::label(&jvm_signature(name, method["descriptor"]["value"].as_str().unwrap_or_default())))
        });
        Artifact {
            artifact_id: value["artifact_id"].as_str().map(text::raw),
            name: name.filter(|name| !name.is_empty()),
            status,
            line_count: page_number(&value["line_count"]).or_else(|| page_number(&value["operator_count"])),
            diagnostics,
            unmodeled: page_number(&value["unmodeled_operator_count"]).unwrap_or(0),
        }
    }

    /// The build tool's reply, or why it has none.
    pub fn from_build(reply: &Value) -> Result<Artifact, String> {
        let artifact = Artifact::parse(reply);
        match artifact.artifact_id {
            Some(_) => Ok(artifact),
            None => Err(reply_message(reply, "The method was not decompiled.")),
        }
    }
}

/// A Java method as the code reads it: `main` with `([Ljava/lang/String;)V`
/// is `main(String[])`. A descriptor it can't read leaves the name alone.
pub fn jvm_signature(name: &str, descriptor: &str) -> String {
    let Some(parameters) = descriptor.strip_prefix('(').and_then(|rest| rest.split_once(')')).map(|(parameters, _)| parameters) else {
        return name.to_owned();
    };
    let mut types = Vec::new();
    let mut rest = parameters;
    while !rest.is_empty() {
        let dimensions = rest.len() - rest.trim_start_matches('[').len();
        rest = &rest[dimensions..];
        let (base, after) = match rest.chars().next() {
            Some('L') => match rest[1..].split_once(';') {
                // The class's own name: `java/lang/String` is `String`,
                // `Outer$Inner` is `Outer.Inner`.
                Some((class, after)) => (class.rsplit('/').next().unwrap_or(class).replace('$', "."), after),
                None => return name.to_owned(),
            },
            Some(code) => {
                let base = match code {
                    'B' => "byte",
                    'C' => "char",
                    'D' => "double",
                    'F' => "float",
                    'I' => "int",
                    'J' => "long",
                    'S' => "short",
                    'Z' => "boolean",
                    _ => return name.to_owned(),
                };
                (base.to_owned(), &rest[1..])
            }
            None => return name.to_owned(),
        };
        types.push(format!("{base}{}", "[]".repeat(dimensions)));
        rest = after;
    }
    format!("{name}({})", types.join(", "))
}

/// The arguments that list a module's exports (`inspect_artifact`).
pub fn exports_arguments(binary_id: &str) -> Value {
    json!({ "binary_id": binary_id, "limit": 64 })
}

/// The name a WebAssembly module exports function `index` under, from an
/// `inspect_artifact` reply.
pub fn export_name(reply: &Value, index: u32) -> Option<String> {
    reply["observed"]["wasm"]["exports"]
        .as_array()?
        .iter()
        .find(|export| export["kind"] == "func" && export["index"].as_u64() == Some(u64::from(index)))
        .and_then(|export| export["name"].as_str())
        .map(text::label)
        .filter(|name| !name.is_empty())
}

/// One page of the pinned pseudocode.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ManagedPage {
    pub artifact: Artifact,
    /// Each line's source is its instruction: the offset in the method
    /// body (the module, for WebAssembly), its size and bytes.
    pub lines: Vec<PseudoLine>,
    /// Lines whose instruction the pseudocode does not model, by index in
    /// `lines`.
    pub unmodeled: Vec<usize>,
    pub next_offset: Option<usize>,
}

impl ManagedPage {
    pub fn parse(runtime: Runtime, reply: &Value) -> ManagedPage {
        let mut unmodeled = Vec::new();
        let lines: Vec<PseudoLine> = reply["lines"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
            .map(|(index, row)| {
                let (line, modeled) = managed_line(runtime, row);
                if !modeled {
                    unmodeled.push(index);
                }
                line
            })
            .collect();
        ManagedPage { artifact: Artifact::parse(&reply["artifact"]), lines, unmodeled, next_offset: page_number(&reply["next_offset"]) }
    }
}

/// A row as a line: its text with WebAssembly's indent, and its
/// instruction; whether the pseudocode models it.
fn managed_line(runtime: Runtime, row: &Value) -> (PseudoLine, bool) {
    let raw = row["text"].as_str().unwrap_or_default();
    let indent = match runtime {
        Runtime::Wasm => row["indent"].as_u64().unwrap_or(0) as usize,
        _ => 0,
    };
    let mut line = PseudoLine::plain(&format!("{}{raw}", "    ".repeat(indent.min(32))));
    let (offset, size) = match runtime {
        Runtime::Cil => (row["il_offset"].as_u64(), row["size"].as_u64()),
        Runtime::Jvm => (row["offset"].as_u64(), row["byte_length"].as_u64()),
        // Code units are two bytes.
        Runtime::Dex => (row["unit_offset"].as_u64().map(|units| units * 2), row["code_units"].as_u64().map(|units| units * 2)),
        Runtime::Wasm => (row["source"]["byte_offset"].as_u64(), row["source"]["byte_size"].as_u64()),
    };
    let bytes = match runtime {
        Runtime::Wasm => instruction_bytes(&json!({ "bytes": row["bytes"].as_str().unwrap_or_default() })),
        _ => instruction_bytes(&json!({ "bytes": row["bytes_hex"].as_str().unwrap_or_default() })),
    }
    .unwrap_or_default();
    if let Some(address) = offset {
        line.source = Some(SourceSpan { address, size: size.unwrap_or(0), bytes, indirect: false, tail: false });
    }
    let modeled = match runtime {
        Runtime::Wasm => row["modeled"].as_bool().unwrap_or(true),
        // Code the method cannot reach is not modelled either.
        Runtime::Jvm | Runtime::Dex => row["reachable"].as_bool().unwrap_or(true),
        Runtime::Cil => true,
    };
    (line, modeled)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cil() -> Method {
        Method { binary_id: "ab".repeat(32), selector: MethodSelector::Cil { token: 0x0600_0042 }, name: "DetectEncoding".into() }
    }

    #[test]
    fn each_runtime_names_its_method_its_own_way() {
        assert_eq!(cil().build_arguments(), json!({"binary_id": "ab".repeat(32), "token": "0x06000042"}));
        let dex = Method { selector: MethodSelector::Dex { class_index: 3, method_index: 7 }, ..cil() };
        assert_eq!(dex.selector.runtime().build_tool(), "decompile_dex_method");
        let read = dex.read_arguments("pin", 64);
        assert_eq!((read["class_index"].clone(), read["method_index"].clone(), read["offset"].clone()), (json!(3), json!(7), json!(64)));
        assert_eq!(read["artifact_id"], "pin");
        let wasm = Method { selector: MethodSelector::Wasm { index: 12 }, ..cil() };
        assert_eq!(wasm.build_arguments()["index"], 12);
        assert_eq!(wasm.selector.runtime().read_tool(), "read_wasm_decompilation");
    }

    #[test]
    fn a_page_keeps_each_instructions_offset_and_what_is_not_modelled() {
        let page = ManagedPage::parse(
            Runtime::Cil,
            &json!({
                "artifact": {"artifact_id": "cd".repeat(32), "status": "complete", "line_count": 2, "diagnostics": []},
                "lines": [
                    {"il_offset": 0, "file_offset": 600, "size": 6, "opcode": 111, "mnemonic": "callvirt", "bytes_hex": "6f1200000a", "text": "s0 = a0.ReadByte();"},
                    {"il_offset": 6, "file_offset": 606, "size": 1, "opcode": 42, "mnemonic": "ret", "bytes_hex": "2a", "text": "return s0;"}
                ],
                "offset": 0, "limit": 64, "next_offset": null
            }),
        );
        assert_eq!(page.artifact.status, Status::Complete);
        assert_eq!(page.artifact.line_count, Some(2));
        assert_eq!(page.lines[1].source.as_ref().map(|source| (source.address, source.size)), Some((6, 1)));
        assert_eq!(page.lines[0].shown(), "s0 = a0.ReadByte();");
        assert_eq!(page.next_offset, None);
        assert!(page.unmodeled.is_empty());

        let wasm = ManagedPage::parse(
            Runtime::Wasm,
            &json!({
                "artifact": {"artifact_id": "ef".repeat(32), "status": {"status": "partial"}, "unmodeled_operator_count": 1},
                "lines": [
                    {"operator_index": 0, "source": {"byte_offset": 812, "byte_size": 2}, "bytes": "2000", "indent": 1, "text": "if (load8_u(p0) == 0xef) {", "modeled": true},
                    {"operator_index": 1, "source": {"byte_offset": 814, "byte_size": 3}, "indent": 2, "text": "v128.any_true", "modeled": false}
                ],
                "next_offset": 2
            }),
        );
        assert_eq!(wasm.artifact.status, Status::Partial);
        assert_eq!(wasm.artifact.unmodeled, 1);
        assert_eq!(wasm.lines[0].shown(), "    if (load8_u(p0) == 0xef) {");
        assert_eq!(wasm.unmodeled, [1]);
        assert_eq!(wasm.next_offset, Some(2));

        let dex = ManagedPage::parse(
            Runtime::Dex,
            &json!({"lines": [{"unit_offset": 3, "code_units": 2, "bytes_hex": "6e10", "text": "v0.close();", "reachable": true}]}),
        );
        assert_eq!(dex.lines[0].source.as_ref().map(|source| (source.address, source.size)), Some((6, 4)), "code units are two bytes");
    }

    #[test]
    fn a_method_is_named_as_its_runtime_names_it() {
        let cil =
            Artifact::parse(&json!({"artifact_id": "ab".repeat(32), "status": "complete", "source": {"method_name": "DetectEncoding"}}));
        assert_eq!(cil.name.as_deref(), Some("DetectEncoding"));
        let jvm = Artifact::parse(&json!({
            "artifact_id": "cd".repeat(32), "status": "complete",
            "method": {"name": {"value": "main"}, "descriptor": {"value": "([Ljava/lang/String;)V"}}
        }));
        assert_eq!(jvm.name.as_deref(), Some("main(String[])"));
        assert_eq!(Artifact::parse(&json!({"artifact_id": "ef".repeat(32), "function": {"index": 0}})).name, None);

        assert_eq!(jvm_signature("put", "(ILjava/util/Map$Entry;[[J)Z"), "put(int, Map.Entry, long[][])");
        assert_eq!(jvm_signature("<init>", "()V"), "<init>()");
        assert_eq!(jvm_signature("odd", "(Q)V"), "odd", "a descriptor it can't read leaves the name");

        let inspected = json!({"observed": {"wasm": {"exports": [
            {"name": "memory", "kind": "memory", "index": 0},
            {"name": "detect", "kind": "func", "index": 0}
        ]}}});
        assert_eq!(export_name(&inspected, 0).as_deref(), Some("detect"));
        assert_eq!(export_name(&inspected, 1), None);
    }

    #[test]
    fn a_build_without_a_pin_says_why() {
        assert!(Artifact::from_build(&json!({"artifact_id": "ab".repeat(32), "status": "complete"})).is_ok());
        assert_eq!(Artifact::from_build(&json!({"message": "no method body"})), Err("no method body".to_owned()));
    }
}
