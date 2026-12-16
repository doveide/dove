//! Android DEX: its classes (`inspect_artifact`), a class's methods
//! (`read_dex_class_methods`), a method by name across an APK
//! (`find_dex_methods`), a method's code item and Dalvik instructions
//! (`read_dex_method_instructions`), and the whole-file sweep that
//! decompiles every method (`prepare_dex_sweep`, `run_dex_sweep_slice`,
//! `dex_sweep_progress`, `read_dex_sweep`).
//!
//! Class and method names are the file's own strings (observed); the
//! sweep's per-method states are the engine's.

use serde_json::{Value, json};

use super::common::{Status, page_number, reply_message};
use super::text;

/// Classes per `inspect_artifact` page (the engine's most).
pub const CLASS_PAGE: usize = 64;
/// Methods per `read_dex_class_methods` page.
pub const METHOD_PAGE: usize = 64;
/// Rows per `read_dex_sweep` page (the engine takes up to 512).
pub const SWEEP_PAGE: usize = 256;
/// Dalvik instructions per page (the engine's most).
pub const INSTRUCTION_PAGE: usize = 64;

const ACC_NATIVE: u64 = 0x100;
const ACC_ABSTRACT: u64 = 0x400;

/// `Lcom/example/notes/sync/SyncService;` → `com.example.notes.sync.SyncService`;
/// `[B` → `byte[]`; `I` → `int`.
pub fn java_type(descriptor: &str) -> String {
    let dims = descriptor.bytes().take_while(|byte| *byte == b'[').count();
    let base = &descriptor[dims..];
    let name = match base {
        "V" => "void".to_owned(),
        "Z" => "boolean".to_owned(),
        "B" => "byte".to_owned(),
        "S" => "short".to_owned(),
        "C" => "char".to_owned(),
        "I" => "int".to_owned(),
        "J" => "long".to_owned(),
        "F" => "float".to_owned(),
        "D" => "double".to_owned(),
        other => other.strip_prefix('L').and_then(|name| name.strip_suffix(';')).unwrap_or(other).replace('/', "."),
    };
    format!("{name}{}", "[]".repeat(dims))
}

/// A Java type's last part: `java.lang.String` → `String`.
pub fn simple_type(java: &str) -> &str {
    java.rsplit('.').next().unwrap_or(java)
}

/// A class's package and its name in it: `com.example.notes.sync`, `SyncService`.
pub fn split_class(java: &str) -> (&str, &str) {
    match java.rfind('.') {
        Some(at) => (&java[..at], &java[at + 1..]),
        None => ("", java),
    }
}

/// A string the engine reports with its offsets: its `value`.
fn dex_string(value: &Value) -> Option<String> {
    value["value"].as_str().or(value.as_str()).map(text::label)
}

// ---- classes ------------------------------------------------------------

/// The arguments for the class page at `offset`.
pub fn classes_arguments(binary_id: &str, offset: usize) -> Value {
    json!({"binary_id": binary_id, "offset": offset, "limit": CLASS_PAGE})
}

/// One class definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Class {
    /// The index `read_dex_class_methods` and the decompiler take.
    pub index: usize,
    /// `com.example.notes.sync.SyncService`.
    pub name: String,
    pub descriptor: String,
    pub access_flags: u64,
    /// Whether it defines methods (it has class data).
    pub has_methods: bool,
}

/// One page of a DEX's classes, and its header's counts.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ClassPage {
    pub classes: Vec<Class>,
    pub total: usize,
    pub next: Option<usize>,
    /// Method IDs in the file (defined and referenced).
    pub method_ids: Option<usize>,
    pub version: Option<String>,
}

impl ClassPage {
    pub fn parse(reply: &Value) -> Result<ClassPage, String> {
        let dex = &reply["observed"]["dex"];
        if !dex.is_object() {
            return Err(reply_message(reply, "The engine did not read this file as DEX."));
        }
        let classes = dex["classes"]["items"]
            .as_array()
            .map(|rows| {
                rows.iter()
                    .filter_map(|row| {
                        let descriptor = dex_string(&row["descriptor"])?;
                        Some(Class {
                            index: page_number(&row["index"])?,
                            name: java_type(&descriptor),
                            descriptor,
                            access_flags: row["access_flags"].as_u64().unwrap_or(0),
                            has_methods: row["class_data_offset"].as_u64().is_some_and(|offset| offset != 0),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(ClassPage {
            classes,
            total: page_number(&dex["classes"]["total"]).unwrap_or(0),
            next: page_number(&dex["classes"]["next_start"]),
            method_ids: page_number(&dex["header"]["method_ids"]["count"]),
            version: dex["header"]["version"].as_str().map(text::label),
        })
    }
}

// ---- methods ------------------------------------------------------------

/// The arguments for the methods of class `class_index` from `offset`.
pub fn methods_arguments(binary_id: &str, class_index: usize, offset: usize) -> Value {
    json!({"binary_id": binary_id, "class_index": class_index, "offset": offset, "limit": METHOD_PAGE})
}

/// A method a class defines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Method {
    pub class_index: usize,
    /// The global method ID index the decompiler takes.
    pub method_index: u32,
    pub name: String,
    /// `com.example.notes.sync.SyncService`.
    pub class: String,
    /// Parameter types, as Java writes them.
    pub parameters: Vec<String>,
    pub returns: String,
    pub access_flags: u64,
    /// The code item's offset; 0 for native and abstract methods.
    pub code_offset: u64,
}

impl Method {
    fn parse(row: &Value, class_index: Option<usize>) -> Option<Method> {
        let method = &row["method"];
        let class = method["class_descriptor"].get("value").and_then(Value::as_str).map(java_type).unwrap_or_default();
        Some(Method {
            class_index: class_index.or_else(|| page_number(&row["class_index"]))?,
            method_index: u32::try_from(method["index"].as_u64()?).ok()?,
            name: dex_string(&method["name"])?,
            class: text::label(&class),
            parameters: method["parameter_types"]
                .as_array()
                .map(|types| types.iter().filter_map(|ty| dex_string(&ty["descriptor"]).map(|d| java_type(&d))).collect())
                .unwrap_or_default(),
            returns: dex_string(&method["return_descriptor"]).map(|d| java_type(&d)).unwrap_or_default(),
            access_flags: row["access_flags"].as_u64().unwrap_or(0),
            code_offset: row["code_item_offset"].as_u64().unwrap_or(0),
        })
    }

    /// Declared `native`: its body is in a library (JNI).
    pub fn is_native(&self) -> bool {
        self.access_flags & ACC_NATIVE != 0
    }

    /// It has Dalvik code to decompile.
    pub fn has_code(&self) -> bool {
        self.code_offset != 0 && self.access_flags & (ACC_NATIVE | ACC_ABSTRACT) == 0
    }

    /// `SyncService.onReceive`: the tab's title.
    pub fn title(&self) -> String {
        format!("{}.{}", simple_type(split_class(&self.class).1), self.name)
    }

    /// `(byte[], String) → byte[]`, Java's simple names.
    pub fn signature(&self) -> String {
        let parameters: Vec<&str> = self.parameters.iter().map(|ty| simple_type(ty)).collect();
        format!("({}) → {}", parameters.join(", "), simple_type(&self.returns))
    }
}

/// One page of a class's methods.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MethodPage {
    pub methods: Vec<Method>,
    pub total: usize,
    pub next: Option<usize>,
}

impl MethodPage {
    pub fn parse(reply: &Value) -> Result<MethodPage, String> {
        let list = &reply["methods"];
        if !list.is_object() {
            return Err(reply_message(reply, "The engine did not list this class's methods."));
        }
        let class_index = page_number(&reply["class"]["index"]);
        let methods = list["items"]
            .as_array()
            .map(|rows| rows.iter().filter_map(|row| Method::parse(row, class_index)).collect())
            .unwrap_or_default();
        Ok(MethodPage { methods, total: page_number(&list["total"]).unwrap_or(0), next: page_number(&list["next_start"]) })
    }
}

// ---- find_dex_methods --------------------------------------------------

/// The arguments to find methods named `name` in a DEX or an APK
/// (`container`), optionally of one class (`Lcom/…;`).
pub fn find_arguments(container: &str, name: &str, class_descriptor: Option<&str>) -> Value {
    let mut arguments = json!({"binary_id": container, "name": name, "limit": 64});
    if let Some(class) = class_descriptor {
        arguments["class_descriptor"] = json!(class);
    }
    arguments
}

/// A method found, and the DEX member it is in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// The DEX's own binary ID.
    pub dex_binary_id: String,
    /// The member's index and name in the APK.
    pub member: Option<(usize, String)>,
    pub method: Method,
}

pub fn parse_found(reply: &Value) -> Result<Vec<Found>, String> {
    let rows = reply["methods"].as_array().ok_or_else(|| reply_message(reply, "The engine found no methods."))?;
    Ok(rows
        .iter()
        .filter_map(|row| {
            let member = page_number(&row["member"]["index"]).zip(row["member"]["name"].as_str().map(text::label));
            Some(Found { dex_binary_id: row["binary_id"].as_str()?.to_owned(), member, method: Method::parse(row, None)? })
        })
        .collect())
}

// ---- code item and instructions -----------------------------------------

/// The arguments for the instruction page at code unit `offset`.
pub fn instructions_arguments(binary_id: &str, class_index: usize, method_index: u32, offset: usize) -> Value {
    json!({"binary_id": binary_id, "class_index": class_index, "method_index": method_index, "offset": offset, "limit": INSTRUCTION_PAGE})
}

/// What a method's code item says: the header's "20 code units · 4 registers".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CodeItem {
    pub code_units: usize,
    pub registers: usize,
    pub ins: usize,
    pub tries: usize,
}

impl CodeItem {
    pub fn parse(value: &Value) -> Option<CodeItem> {
        Some(CodeItem {
            code_units: page_number(&value["instruction_code_units"])?,
            registers: page_number(&value["registers_size"])?,
            ins: page_number(&value["ins_size"]).unwrap_or(0),
            tries: page_number(&value["tries_size"]).unwrap_or(0),
        })
    }

    /// `20 code units · 4 registers`.
    pub fn label(&self) -> String {
        let plural = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
        format!("{} · {}", plural(self.code_units, "code unit", "code units"), plural(self.registers, "register", "registers"))
    }
}

/// One Dalvik instruction (or an inline payload).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instruction {
    /// Its offset in 16-bit code units from the method's start.
    pub unit: usize,
    pub file_offset: u64,
    pub code_units: usize,
    pub mnemonic: String,
    /// `string@579`, `method@47`, `+0x0b`: its operand reference, when any.
    pub operand: Option<String>,
}

/// A page of instructions and the code item.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct InstructionPage {
    pub code: Option<CodeItem>,
    pub instructions: Vec<Instruction>,
    pub next: Option<usize>,
    pub status: Status,
}

impl InstructionPage {
    pub fn parse(reply: &Value) -> Result<InstructionPage, String> {
        let list = &reply["instructions"];
        if !list.is_object() {
            return Err(reply_message(reply, "The engine could not read this method's instructions."));
        }
        let instructions = list["items"]
            .as_array()
            .map(|rows| {
                rows.iter()
                    .filter_map(|row| {
                        let operand = match (&row["index"], &row["target"]) {
                            (index, _) if index.is_object() => {
                                Some(format!("{}@{}", text::label(index["kind"].as_str()?), index["value"].as_u64()?))
                            }
                            (_, target) if target.is_i64() => Some(format!("{:+#x}", target.as_i64()?)),
                            _ => None,
                        };
                        Some(Instruction {
                            unit: page_number(&row["unit_offset"])?,
                            file_offset: row["file_offset"].as_u64().unwrap_or(0),
                            code_units: page_number(&row["code_units"]).unwrap_or(1),
                            mnemonic: text::label(row["mnemonic"].as_str().unwrap_or("payload")),
                            operand,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(InstructionPage {
            code: CodeItem::parse(&reply["code_item"]),
            instructions,
            next: page_number(&list["next_unit_start"]),
            status: Status::parse(&reply["status"]),
        })
    }
}

/// A code unit offset as the C view's address column writes it: `0x001c`.
pub fn unit_label(unit: usize) -> String {
    format!("0x{unit:04x}")
}

// ---- the sweep ------------------------------------------------------------

/// Where a DEX's sweep stands (`prepare_dex_sweep`, `run_dex_sweep_slice`,
/// `dex_sweep_progress`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SweepProgress {
    pub sweep_id: String,
    pub methods: usize,
    pub complete: usize,
    pub partial: usize,
    pub failed: usize,
    pub unsupported: usize,
    pub pending: usize,
}

impl SweepProgress {
    pub fn parse(reply: &Value) -> Result<SweepProgress, String> {
        let sweep_id =
            reply["sweep_id"].as_str().ok_or_else(|| reply_message(reply, "The engine did not start reading this file's methods."))?;
        let count = |key: &str| page_number(&reply[key]).unwrap_or(0);
        Ok(SweepProgress {
            sweep_id: sweep_id.to_owned(),
            methods: count("method_count"),
            complete: count("complete"),
            partial: count("partial"),
            failed: count("failed"),
            unsupported: count("unsupported"),
            pending: count("pending"),
        })
    }

    pub fn finished(&self) -> bool {
        self.pending == 0
    }
}

/// The arguments for a sweep tool on `binary_id`'s sweep `sweep_id`.
pub fn sweep_arguments(binary_id: &str, sweep_id: &str) -> Value {
    json!({"binary_id": binary_id, "sweep_id": sweep_id})
}

/// The arguments for the sweep's row page at `offset`.
pub fn sweep_page_arguments(binary_id: &str, sweep_id: &str, offset: usize) -> Value {
    json!({"binary_id": binary_id, "sweep_id": sweep_id, "offset": offset, "limit": SWEEP_PAGE, "max_reply_bytes": 262_144})
}

/// One method's state in the sweep.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SweepRow {
    pub class_index: usize,
    pub method_index: u32,
    pub status: Status,
    /// The saved pseudocode, once decompiled.
    pub artifact_id: Option<String>,
}

/// A page of sweep rows.
pub fn parse_sweep_page(reply: &Value) -> Result<(Vec<SweepRow>, Option<usize>), String> {
    let rows = reply["entries"].as_array().ok_or_else(|| reply_message(reply, "The engine did not list the methods read."))?;
    let rows = rows
        .iter()
        .filter_map(|row| {
            Some(SweepRow {
                class_index: page_number(&row["class_index"])?,
                method_index: u32::try_from(row["method_index"].as_u64()?).ok()?,
                status: Status::parse(&row["result"]["status"]),
                artifact_id: row["result"]["artifact_id"].as_str().map(str::to_owned),
            })
        })
        .collect();
    Ok((rows, page_number(&reply["next_offset"])))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(value: &str) -> Value {
        json!({"value": value, "lossy": false, "truncated": false})
    }

    #[test]
    fn descriptors_read_as_java() {
        assert_eq!(java_type("Lcom/example/notes/sync/SyncService;"), "com.example.notes.sync.SyncService");
        assert_eq!(java_type("[B"), "byte[]");
        assert_eq!(java_type("[[Ljava/lang/String;"), "java.lang.String[][]");
        assert_eq!(java_type("V"), "void");
        assert_eq!(split_class("com.example.notes.sync.SyncService"), ("com.example.notes.sync", "SyncService"));
        assert_eq!(split_class("Top"), ("", "Top"));
        assert_eq!(simple_type("java.lang.String[]"), "String[]");
    }

    #[test]
    fn classes_and_methods_read_from_real_replies() {
        // `inspect_artifact` of org.xapek.andiodine's classes.dex, cut.
        let reply = json!({"observed": {"dex": {"classes": {"items": [
            {"access_flags": 0, "class_data_offset": 43743, "descriptor": s("Lorg/xapek/andiodine/FragmentList$1;"), "index": 0},
            {"access_flags": 1537, "class_data_offset": 0, "descriptor": s("Lorg/xapek/andiodine/Marker;"), "index": 1},
        ], "next_start": 8, "start": 0, "total": 42}, "header": {"method_ids": {"count": 455}, "version": "038"}}, "kind": "dex"}, "status": "partial"});
        let page = ClassPage::parse(&reply).unwrap();
        assert_eq!((page.total, page.next, page.method_ids), (42, Some(8), Some(455)));
        assert_eq!(page.classes[0].name, "org.xapek.andiodine.FragmentList$1");
        assert!(page.classes[0].has_methods && !page.classes[1].has_methods);

        // `read_dex_class_methods` of class 0.
        let reply = json!({"class": {"index": 0}, "methods": {"items": [{
            "access_flags": 1, "code_item_offset": 12564, "kind": "virtual",
            "method": {"class_descriptor": s("Lorg/xapek/andiodine/FragmentList$1;"), "index": 185, "name": s("onReceive"),
                "parameter_types": [{"descriptor": s("Landroid/content/Context;")}, {"descriptor": s("Landroid/content/Intent;")}],
                "return_descriptor": s("V")}}, {
            "access_flags": 0x109, "code_item_offset": 0, "kind": "direct",
            "method": {"class_descriptor": s("Lcom/example/notes/sync/NativeBridge;"), "index": 7, "name": s("decrypt"),
                "parameter_types": [{"descriptor": s("[B")}, {"descriptor": s("Ljava/lang/String;")}], "return_descriptor": s("[B")}}],
            "next_start": null, "start": 0, "total": 2}, "status": "partial"});
        let page = MethodPage::parse(&reply).unwrap();
        let on_receive = &page.methods[0];
        assert_eq!((on_receive.class_index, on_receive.method_index, on_receive.name.as_str()), (0, 185, "onReceive"));
        assert_eq!(on_receive.parameters, ["android.content.Context", "android.content.Intent"]);
        assert_eq!(on_receive.title(), "FragmentList$1.onReceive");
        assert!(on_receive.has_code() && !on_receive.is_native());
        let decrypt = &page.methods[1];
        assert!(decrypt.is_native() && !decrypt.has_code());
        assert_eq!(decrypt.signature(), "(byte[], String) → byte[]");
        assert_eq!(decrypt.title(), "NativeBridge.decrypt");
    }

    #[test]
    fn a_found_method_names_its_dex_member() {
        let reply = json!({"methods": [{"access_flags": 1, "binary_id": "5787d472b339515b6623f4572e8c697849babe056c151e4f1fb7597f427b581a",
            "class_index": 0, "code_item_offset": 12564, "member": {"index": 2, "name": "classes.dex"},
            "method": {"class_descriptor": s("Lorg/xapek/andiodine/FragmentList$1;"), "index": 185, "name": s("onReceive"), "parameter_types": [], "return_descriptor": s("V")}}],
            "apk_search": {"scan_complete": true}});
        let found = parse_found(&reply).unwrap();
        assert_eq!(found[0].member, Some((2, "classes.dex".to_owned())));
        assert_eq!(found[0].method.class_index, 0);
    }

    #[test]
    fn instructions_and_the_code_item_read_from_a_real_reply() {
        let reply = json!({"code_item": {"ins_size": 3, "instruction_code_units": 22, "registers_size": 3, "tries_size": 0},
            "instructions": {"items": [
                {"code_units": 2, "file_offset": 12580, "format": "21c", "index": {"kind": "string", "value": 579}, "mnemonic": "const-string", "target": null, "unit_offset": 0},
                {"code_units": 1, "file_offset": 12590, "format": "11x", "index": null, "mnemonic": "move-result-object", "target": null, "unit_offset": 5},
                {"code_units": 2, "file_offset": 12600, "format": "21t", "index": null, "mnemonic": "if-eqz", "target": 11, "unit_offset": 10}],
            "next_unit_start": null, "total_code_units": 22, "unit_start": 0}, "status": "partial"});
        let page = InstructionPage::parse(&reply).unwrap();
        assert_eq!(page.code.unwrap().label(), "22 code units · 3 registers");
        assert_eq!(page.instructions[0].operand.as_deref(), Some("string@579"));
        assert_eq!(page.instructions[1].operand, None);
        assert_eq!(page.instructions[2].operand.as_deref(), Some("+0xb"));
        assert_eq!(unit_label(0x1c), "0x001c");
        assert_eq!(CodeItem { code_units: 1, registers: 1, ins: 0, tries: 0 }.label(), "1 code unit · 1 register");
    }

    #[test]
    fn the_sweep_reports_counts_and_rows() {
        let progress = SweepProgress::parse(&json!({"complete": 8, "failed": 0, "method_count": 219, "partial": 0, "pending": 211,
            "status": "in_progress", "sweep_id": "b8b8", "unsupported": 0}))
        .unwrap();
        assert_eq!((progress.methods, progress.complete, progress.finished()), (219, 8, false));
        let (rows, next) = parse_sweep_page(&json!({"entries": [
            {"class_index": 0, "method_index": 184, "result": {"artifact_id": "d953", "error": null, "status": "complete"}},
            {"class_index": 0, "method_index": 186, "result": {"artifact_id": null, "error": null, "status": "pending"}}], "next_offset": 16})).unwrap();
        assert_eq!(next, Some(16));
        assert_eq!(rows[0].status, Status::Complete);
        assert_eq!(rows[0].artifact_id.as_deref(), Some("d953"));
        assert_eq!(rows[1].artifact_id, None);
    }
}
