//! An Android package: what its members are (DEX files, native libraries
//! per ABI, the manifest, the resource table), its manifest read as an app
//! (components, who may start them), a native method's JNI binding
//! (`android_jni_binding`), and its resource table (`android_resources`).
//!
//! The manifest is decoded here ([`super::axml`]): the engine stores it but
//! does not read it.

use serde_json::{Value, json};

use super::axml::{self, Document, Element};
use super::common::{page_number, reply_message};
use super::container::Member;
use super::text;

// ---- members --------------------------------------------------------------

/// A native library of one ABI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Library {
    pub member: Member,
    /// `arm64-v8a`, `armeabi-v7a`, `x86_64`, `x86`.
    pub abi: String,
}

/// What an APK's members are.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Layout {
    pub manifest: Option<Member>,
    /// `classes.dex`, `classes2.dex`…, in their order.
    pub dex: Vec<Member>,
    pub libraries: Vec<Library>,
    pub resources: Option<Member>,
    /// Files under `res/`.
    pub res_files: usize,
    /// Files under `assets/`.
    pub asset_files: usize,
}

/// ABIs from the most capable down: the one whose library a binding reads.
const ABI_ORDER: [&str; 4] = ["arm64-v8a", "x86_64", "armeabi-v7a", "x86"];

/// The `N` of `classesN.dex` (`classes.dex` is 1), for the platform's own
/// DEX members only.
fn dex_number(name: &str) -> Option<u32> {
    let number = name.strip_prefix("classes")?.strip_suffix(".dex")?;
    if number.is_empty() {
        return Some(1);
    }
    (!number.starts_with('0')).then(|| number.parse().ok()).flatten().filter(|n| *n >= 2)
}

impl Layout {
    pub fn of(members: &[Member]) -> Layout {
        let mut layout = Layout::default();
        for member in members.iter().filter(|member| !member.is_directory) {
            let name = member.name.as_str();
            if name == "AndroidManifest.xml" {
                layout.manifest = Some(member.clone());
            } else if name == "resources.arsc" {
                layout.resources = Some(member.clone());
            } else if dex_number(name).is_some() {
                layout.dex.push(member.clone());
            } else if let Some(rest) = name.strip_prefix("lib/")
                && let Some((abi, file)) = rest.split_once('/')
                && file.ends_with(".so")
                && !file.contains('/')
            {
                layout.libraries.push(Library { member: member.clone(), abi: abi.to_owned() });
            } else if name.starts_with("res/") {
                layout.res_files += 1;
            } else if name.starts_with("assets/") {
                layout.asset_files += 1;
            }
        }
        layout.dex.sort_by_key(|member| dex_number(&member.name));
        layout
    }

    /// The library file names, each once (one per ABI in the package).
    pub fn library_names(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self.libraries.iter().map(|library| library.member.file_name()).collect();
        names.sort_unstable();
        names.dedup();
        names
    }

    /// The ABI the views show first: the most capable one present.
    pub fn primary_abi(&self) -> Option<&str> {
        ABI_ORDER
            .iter()
            .copied()
            .find(|abi| self.libraries.iter().any(|library| library.abi == *abi))
            .or_else(|| self.libraries.first().map(|library| library.abi.as_str()))
    }

    /// The library named `file` in the primary ABI.
    pub fn library(&self, file: &str) -> Option<&Library> {
        let abi = self.primary_abi()?;
        self.libraries.iter().find(|library| library.abi == abi && library.member.file_name() == file)
    }

    /// `2 DEX files and 1 native library`: the line under the picker.
    pub fn summary(&self) -> String {
        let dex = match self.dex.len() {
            1 => "1 DEX file".to_owned(),
            n => format!("{n} DEX files"),
        };
        match self.library_names().len() {
            0 => dex,
            1 => format!("{dex} and 1 native library"),
            n => format!("{dex} and {n} native libraries"),
        }
    }
}

/// `ELF · AArch64`: what an ABI's library is.
pub fn abi_label(abi: &str) -> &'static str {
    match abi {
        "arm64-v8a" => "ELF · AArch64",
        "armeabi-v7a" | "armeabi" => "ELF · ARM",
        "x86_64" => "ELF · x86-64",
        "x86" => "ELF · x86",
        "riscv64" => "ELF · RISC-V 64",
        _ => "ELF",
    }
}

// ---- the manifest as an app ------------------------------------------------

/// A component the manifest declares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComponentKind {
    Activity,
    Service,
    Receiver,
    Provider,
}

impl ComponentKind {
    fn of(tag: &str) -> Option<ComponentKind> {
        Some(match tag {
            "activity" | "activity-alias" => ComponentKind::Activity,
            "service" => ComponentKind::Service,
            "receiver" => ComponentKind::Receiver,
            "provider" => ComponentKind::Provider,
            _ => return None,
        })
    }
}

/// An activity, service, receiver or provider.
#[derive(Debug, Clone, PartialEq)]
pub struct Component {
    pub kind: ComponentKind,
    /// The class, fully qualified (`.sync.SyncService` resolved against the
    /// package).
    pub class: String,
    /// Other apps can reach it: `android:exported`, else (before Android
    /// 12 made it required) whether it has an intent filter.
    pub exported: bool,
    /// The permission a caller needs, when it names one.
    pub permission: Option<String>,
    /// Every intent filter's actions.
    pub actions: Vec<String>,
    /// Its element in the manifest.
    pub element: usize,
}

impl Component {
    /// The warning the References pane gives an exported component no
    /// permission guards, in the design's words.
    pub fn exposure(&self) -> Option<String> {
        if !self.exported || self.permission.is_some() {
            return None;
        }
        Some(
            match self.kind {
                ComponentKind::Receiver if self.actions.len() == 1 => "exported: any app on the phone can send it this broadcast.",
                ComponentKind::Receiver => "exported: any app on the phone can send it broadcasts.",
                ComponentKind::Activity => "exported: any app on the phone can start it.",
                ComponentKind::Service => "exported: any app on the phone can start it or bind to it.",
                ComponentKind::Provider => "exported: any app on the phone can query it.",
            }
            .to_owned(),
        )
    }
}

/// A decoded `AndroidManifest.xml`, read as an app.
#[derive(Debug, Clone, PartialEq)]
pub struct Manifest {
    pub document: Document,
    pub package: String,
    pub version_name: Option<String>,
    pub version_code: Option<String>,
    pub min_sdk: Option<String>,
    pub target_sdk: Option<String>,
    pub permissions: Vec<String>,
    pub components: Vec<Component>,
}

fn string(value: Option<&axml::Value>) -> Option<String> {
    value.map(|value| text::label(&value.to_string()))
}

impl Manifest {
    pub fn parse(bytes: &[u8]) -> Result<Manifest, String> {
        let document = axml::parse(bytes).map_err(|error| format!("The manifest could not be read: {error}."))?;
        let root = document.root().filter(|root| root.name == "manifest").ok_or("The manifest has no <manifest> element.")?;
        let package = string(root.plain("package")).unwrap_or_default();
        let qualify = |name: String| match name.strip_prefix('.') {
            Some(_) => format!("{package}{name}"),
            None if !name.contains('.') && !package.is_empty() => format!("{package}.{name}"),
            None => name,
        };
        let target_sdk =
            document.elements.iter().find(|element| element.name == "uses-sdk").and_then(|sdk| string(sdk.android("targetSdkVersion")));
        let target: u32 = target_sdk.as_deref().and_then(|sdk| sdk.parse().ok()).unwrap_or(1);
        let mut components = Vec::new();
        let mut permissions = Vec::new();
        for (ix, element) in document.elements.iter().enumerate() {
            if element.name == "uses-permission" && element.depth == 1 {
                permissions.extend(string(element.android("name")));
                continue;
            }
            let Some(kind) = ComponentKind::of(&element.name) else {
                continue;
            };
            let Some(class) = string(element.android("name").or(element.android("targetActivity"))) else {
                continue;
            };
            let filters: Vec<usize> = document.children(ix).filter(|&child| document.elements[child].name == "intent-filter").collect();
            let actions: Vec<String> = filters
                .iter()
                .flat_map(|&filter| document.children(filter))
                .filter(|&child| document.elements[child].name == "action")
                .filter_map(|child| string(document.elements[child].android("name")))
                .collect();
            let exported = match element.android("exported") {
                Some(axml::Value::Boolean(on)) => *on,
                // Android 12 (API 31) made the attribute required.
                _ => target < 31 && !filters.is_empty(),
            };
            components.push(Component {
                kind,
                class: qualify(class),
                exported,
                permission: string(element.android("permission")),
                actions,
                element: ix,
            });
        }
        Ok(Manifest {
            package,
            version_name: string(root.android("versionName")),
            version_code: string(root.android("versionCode")),
            min_sdk: document
                .elements
                .iter()
                .find(|element| element.name == "uses-sdk")
                .and_then(|sdk| string(sdk.android("minSdkVersion"))),
            target_sdk,
            permissions,
            components,
            document,
        })
    }

    /// The component class `class` (`com.example.notes.sync.SyncService`)
    /// declares, when it is one.
    pub fn component(&self, class: &str) -> Option<&Component> {
        self.components.iter().find(|component| component.class == class)
    }

    /// The component's start tag as the manifest writes it, its name as
    /// written there (`.sync.SyncService` stays short).
    pub fn declaration(&self, component: &Component) -> String {
        let element: &Element = &self.document.elements[component.element];
        element.start_tag(&[], element.descendants == 0)
    }
}

// ---- JNI -------------------------------------------------------------------

/// The JNI export name of a native method: `Java_` and the class and
/// method, mangled as the JNI specification says (`_` → `_1`, `;` → `_2`,
/// `[` → `_3`, other non-ASCII → `_0xxxx`).
pub fn jni_export(class: &str, method: &str) -> String {
    fn mangle(out: &mut String, text: &str) {
        for unit in text.encode_utf16() {
            match unit {
                0x2e | 0x2f => out.push('_'),
                0x5f => out.push_str("_1"),
                0x3b => out.push_str("_2"),
                0x5b => out.push_str("_3"),
                unit if (unit as u8 as u16 == unit) && (unit as u8).is_ascii_alphanumeric() => out.push(unit as u8 as char),
                unit => out.push_str(&format!("_0{unit:04x}")),
            }
        }
    }
    let mut out = String::from("Java_");
    mangle(&mut out, class);
    out.push('_');
    mangle(&mut out, method);
    out
}

/// The arguments of `android_jni_binding`.
pub fn jni_arguments(apk: &str, dex_member: usize, library_member: usize, class_index: usize, method_index: u32) -> Value {
    json!({"binary_id": apk, "dex_member_index": dex_member, "elf_member_index": library_member, "class_index": class_index, "method_index": method_index})
}

/// How sure the engine is a native method's code is the export it found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindingState {
    /// The declaration, the library load and the export all agree.
    Complete,
    /// The engine could not prove the link (e.g. the library is loaded in a
    /// way it does not follow).
    Unsupported,
    Failed,
}

/// A native method's binding to its library.
#[derive(Debug, Clone, PartialEq)]
pub struct JniBinding {
    pub state: BindingState,
    /// Why it isn't complete.
    pub diagnostic: Option<String>,
    /// `jint (JNIEnv*, jclass)`.
    pub jni_signature: Option<String>,
    /// The export found, and its address in the library.
    pub symbol: Option<String>,
    pub address: Option<u64>,
    /// The library member: its index, path and binary ID.
    pub library: Option<(usize, String, String)>,
    /// The library `System.loadLibrary` names.
    pub loaded: Option<String>,
}

impl JniBinding {
    pub fn parse(reply: &Value) -> Result<JniBinding, String> {
        let evidence = &reply["evidence"];
        let state = match evidence["status"].as_str() {
            Some("complete") => BindingState::Complete,
            Some("unsupported") => BindingState::Unsupported,
            Some("failed") => BindingState::Failed,
            _ => return Err(reply_message(reply, "The engine could not link this method to native code.")),
        };
        let elf = &reply["elf_member"];
        let library = page_number(&elf["index"])
            .zip(elf["name"].as_str())
            .zip(elf["binary_id"].as_str())
            .map(|((index, name), id)| (index, text::label(name), id.to_owned()));
        Ok(JniBinding {
            state,
            diagnostic: evidence["diagnostic"].as_str().map(text::label),
            jni_signature: evidence["declaration"]["jni_signature"].as_str().map(text::label),
            symbol: evidence["candidate"]["symbol"].as_str().map(text::label),
            address: super::common::parse_address(&evidence["candidate"]["address"]),
            library,
            loaded: evidence["loader"]["library"].as_str().map(text::label),
        })
    }
}

// ---- resources ------------------------------------------------------------

/// Rows per `android_resources` page (the engine's most).
pub const RESOURCE_PAGE: usize = 64;

/// The arguments for the resource table's row page at `offset`.
pub fn resources_arguments(arsc: &str, offset: usize) -> Value {
    json!({"binary_id": arsc, "offset": offset, "limit": RESOURCE_PAGE, "max_reply_bytes": 262_144})
}

/// The arguments for the table's totals only.
pub fn resources_summary_arguments(arsc: &str) -> Value {
    json!({"binary_id": arsc, "summary_only": true})
}

/// The resource table's totals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ResourceSummary {
    pub entries: usize,
    pub rows: usize,
    pub packages: usize,
    pub configs: usize,
}

impl ResourceSummary {
    pub fn parse(reply: &Value) -> Result<ResourceSummary, String> {
        let summary = &reply["summary"];
        if !summary.is_object() {
            return Err(reply_message(reply, "The engine could not read the resource table."));
        }
        Ok(ResourceSummary {
            entries: page_number(&summary["entry_count"]).unwrap_or(0),
            rows: page_number(&reply["row_count"]).unwrap_or(0),
            packages: page_number(&summary["package_count"]).unwrap_or(0),
            configs: page_number(&summary["config_count"]).unwrap_or(0),
        })
    }
}

/// One resource entry, named.
#[derive(Debug, Clone, PartialEq)]
pub struct Resource {
    pub id: u32,
    /// `string`, `drawable`, `layout`…
    pub type_name: String,
    pub name: String,
    /// The configuration it is for: empty for the default one, else the
    /// qualifier the table encodes (its wire bytes, hex, when unknown).
    pub config: String,
    pub value: String,
}

/// The table read so far: the pools' strings, the configurations and the
/// entries named with them. The engine lists the table in file order
/// (pools before the entries that use them), so pages are added in order.
#[derive(Debug, Clone, Default)]
pub struct ResourceTable {
    strings: std::collections::HashMap<(u64, u64), String>,
    configs: std::collections::HashMap<u64, (u64, u64, String)>,
    pub resources: Vec<Resource>,
    pub next_offset: Option<usize>,
}

impl ResourceTable {
    /// Add one page of rows; returns how many resources it added.
    pub fn add_page(&mut self, reply: &Value) -> Result<usize, String> {
        let rows = reply["rows"].as_array().ok_or_else(|| reply_message(reply, "The engine could not read the resource table."))?;
        let before = self.resources.len();
        for row in rows {
            match row["kind"].as_str() {
                Some("string") => {
                    if let (Some(pool), Some(index), Some(text)) =
                        (row["pool_offset"].as_u64(), row["index"].as_u64(), row["text"].as_str())
                    {
                        self.strings.insert((pool, index), text::label(text));
                    }
                }
                Some("type_configuration") => {
                    if let (Some(at), Some(name), Some(pool)) =
                        (row["offset"].as_u64(), row["type_name_index"].as_u64(), row["type_pool_offset"].as_u64())
                    {
                        self.configs.insert(at, (pool, name, config_label(row["config_wire"].as_str().unwrap_or_default())));
                    }
                }
                Some("entry") => {
                    let Some(id) = row["resource_id"].as_u64().and_then(|id| u32::try_from(id).ok()) else {
                        continue;
                    };
                    let (type_name, config) = match row["config_offset"].as_u64().and_then(|at| self.configs.get(&at)) {
                        Some((pool, name, config)) => (self.strings.get(&(*pool, *name)).cloned().unwrap_or_default(), config.clone()),
                        None => (String::new(), String::new()),
                    };
                    let name = row["key_pool_offset"]
                        .as_u64()
                        .zip(row["key_index"].as_u64())
                        .and_then(|key| self.strings.get(&key))
                        .cloned()
                        .unwrap_or_default();
                    let value = match row["entry_kind"].as_str() {
                        Some("bag") => format!("{} items", row["item_count"].as_u64().unwrap_or(0)),
                        _ => self.value(&row["value"]),
                    };
                    self.resources.push(Resource { id, type_name, name, config, value });
                }
                _ => {}
            }
        }
        self.next_offset = page_number(&reply["next_offset"]);
        Ok(self.resources.len() - before)
    }

    fn value(&self, value: &Value) -> String {
        let kind = value["value_type"].as_u64().unwrap_or(0) as u8;
        let data = value["value_data"].as_u64().unwrap_or(0) as u32;
        if kind == 0x03 {
            return value["string_pool_offset"]
                .as_u64()
                .and_then(|pool| self.strings.get(&(pool, u64::from(data))))
                .cloned()
                .unwrap_or_default();
        }
        typed(kind, data).to_string()
    }
}

/// A `Res_value` that is not a string, as aapt prints it.
fn typed(kind: u8, data: u32) -> axml::Value {
    match kind {
        0x00 => axml::Value::Null,
        0x01 | 0x07 => axml::Value::Reference(data),
        0x02 | 0x08 => axml::Value::Attribute(data),
        0x04 => axml::Value::Float(f32::from_bits(data)),
        0x10 => axml::Value::Int(data as i32),
        0x11 => axml::Value::Hex(data),
        0x12 => axml::Value::Boolean(data != 0),
        0x1c..=0x1f => axml::Value::Color(data, kind),
        other => axml::Value::Other(other, data),
    }
}

/// A configuration as a qualifier: empty for the default one (every field
/// after the size is zero); otherwise its bytes, which the table encodes
/// field by field.
fn config_label(wire: &str) -> String {
    let fields = wire.get(8..).unwrap_or_default();
    if fields.bytes().all(|byte| byte == b'0') { String::new() } else { text::label(wire) }
}

#[cfg(test)]
mod tests {
    use super::super::axml::build::{Attr, Data, Node};
    use super::*;

    fn member(index: usize, name: &str) -> Member {
        Member { index, name: name.into(), size: 1, compressed_size: None, is_directory: name.ends_with('/') }
    }

    #[test]
    fn an_apks_members_sort_into_dex_libraries_and_resources() {
        let members = [
            member(0, "AndroidManifest.xml"),
            member(1, "classes2.dex"),
            member(2, "classes.dex"),
            member(3, "classes02.dex"),
            member(4, "lib/x86_64/libnotes.so"),
            member(5, "lib/arm64-v8a/libnotes.so"),
            member(6, "resources.arsc"),
            member(7, "res/"),
            member(8, "res/a.png"),
            member(9, "res/b.xml"),
            member(10, "assets/x.bin"),
            member(11, "lib/arm64-v8a/sub/libno.so"),
        ];
        let layout = Layout::of(&members);
        assert_eq!(layout.manifest.as_ref().map(|m| m.index), Some(0));
        assert_eq!(
            layout.dex.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(),
            ["classes.dex", "classes2.dex"],
            "classes02.dex is not the platform's"
        );
        assert_eq!(layout.library_names(), ["libnotes.so"]);
        assert_eq!(layout.primary_abi(), Some("arm64-v8a"));
        assert_eq!(layout.library("libnotes.so").map(|l| l.member.index), Some(5));
        assert_eq!((layout.res_files, layout.asset_files), (2, 1));
        assert_eq!(layout.summary(), "2 DEX files and 1 native library");
        assert_eq!(Layout::of(&members[1..2]).summary(), "1 DEX file");
        assert_eq!(abi_label("arm64-v8a"), "ELF · AArch64");
    }

    fn manifest(target: u32, exported: Option<bool>, permission: Option<&'static str>) -> Vec<u8> {
        let android = |name, resource, data| Attr { android: true, name, resource: Some(resource), data };
        let mut receiver = vec![android("name", 0x0101_0003, Data::Str(".sync.SyncService"))];
        if let Some(on) = exported {
            receiver.push(android("exported", 0x0101_0010, Data::Typed(0x12, if on { u32::MAX } else { 0 })));
        }
        if let Some(permission) = permission {
            receiver.push(android("permission", 0x0101_0006, Data::Str(permission)));
        }
        axml::build::document(
            &[
                Node::Start(
                    "manifest",
                    vec![Attr { android: false, name: "package", resource: None, data: Data::Str("com.example.notes") }],
                ),
                Node::Start("uses-sdk", vec![android("targetSdkVersion", 0x0101_0270, Data::Typed(0x10, target))]),
                Node::End("uses-sdk"),
                Node::Start("uses-permission", vec![android("name", 0x0101_0003, Data::Str("android.permission.INTERNET"))]),
                Node::End("uses-permission"),
                Node::Start("application", vec![]),
                Node::Start("receiver", receiver),
                Node::Start("intent-filter", vec![]),
                Node::Start("action", vec![android("name", 0x0101_0003, Data::Str("com.example.notes.SYNC"))]),
                Node::End("action"),
                Node::End("intent-filter"),
                Node::End("receiver"),
                Node::Start("activity", vec![android("name", 0x0101_0003, Data::Str("com.example.notes.Main"))]),
                Node::End("activity"),
                Node::End("application"),
                Node::End("manifest"),
            ],
            false,
            false,
        )
    }

    #[test]
    fn the_manifest_names_components_and_who_can_reach_them() {
        let app = Manifest::parse(&manifest(34, Some(true), None)).unwrap();
        assert_eq!(app.package, "com.example.notes");
        assert_eq!(app.target_sdk.as_deref(), Some("34"));
        assert_eq!(app.permissions, ["android.permission.INTERNET"]);
        let receiver = app.component("com.example.notes.sync.SyncService").unwrap();
        assert_eq!(receiver.kind, ComponentKind::Receiver);
        assert_eq!(receiver.actions, ["com.example.notes.SYNC"]);
        assert_eq!(receiver.exposure().as_deref(), Some("exported: any app on the phone can send it this broadcast."));
        assert_eq!(app.declaration(receiver), "<receiver android:name=\".sync.SyncService\" android:exported=\"true\">");
        let activity = app.component("com.example.notes.Main").unwrap();
        assert!(!activity.exported, "no filter, no attribute: private");
        assert_eq!(activity.exposure(), None);
    }

    #[test]
    fn exported_follows_the_platform_rule_and_a_permission_guards_it() {
        // Before Android 12 an intent filter alone exports a component.
        let old = Manifest::parse(&manifest(30, None, None)).unwrap();
        assert!(old.component("com.example.notes.sync.SyncService").unwrap().exported);
        let new = Manifest::parse(&manifest(33, None, None)).unwrap();
        assert!(!new.component("com.example.notes.sync.SyncService").unwrap().exported);
        let guarded = Manifest::parse(&manifest(34, Some(true), Some("com.example.SEND"))).unwrap();
        assert_eq!(guarded.component("com.example.notes.sync.SyncService").unwrap().exposure(), None);
        assert!(Manifest::parse(b"<manifest/>").is_err());
    }

    #[test]
    fn jni_names_are_mangled_as_the_specification_says() {
        assert_eq!(jni_export("com.example.notes.sync.NativeBridge", "decrypt"), "Java_com_example_notes_sync_NativeBridge_decrypt");
        assert_eq!(jni_export("org.a_b.C$D", "get_x"), "Java_org_a_1b_C_00024D_get_1x");
    }

    #[test]
    fn a_binding_reads_from_a_real_reply() {
        // `android_jni_binding` for IodineClient.getMtu (org.xapek.andiodine), cut.
        let reply = json!({"class_index": 11, "method_index": 249,
            "elf_member": {"binary_id": "ee76d6c517cb0dc51cd0fd951d3625d7ba799f01b60fe77a436c594b80acce8e", "index": 3, "name": "lib/arm64-v8a/libiodine-client.so"},
            "evidence": {"candidate": null, "declaration": {"jni_signature": "jint (JNIEnv*, jclass)", "prototype": "()I", "return_type": "jint"},
                "diagnostic": "class initializer is outside the literal-load proof", "loader": null, "runtime_resolution": "unknown", "status": "unsupported"}});
        let binding = JniBinding::parse(&reply).unwrap();
        assert_eq!(binding.state, BindingState::Unsupported);
        assert_eq!(binding.jni_signature.as_deref(), Some("jint (JNIEnv*, jclass)"));
        assert_eq!(
            binding.library.as_ref().map(|(index, name, _)| (*index, name.as_str())),
            Some((3, "lib/arm64-v8a/libiodine-client.so"))
        );
        assert_eq!(binding.symbol, None);
        let complete = json!({"evidence": {"status": "complete", "candidate": {"symbol": "Java_x_Y_z", "address": "0x1a2c0", "abi": "arm64-v8a"},
            "loader": {"library": "notes"}}});
        let binding = JniBinding::parse(&complete).unwrap();
        assert_eq!(
            (binding.symbol.as_deref(), binding.address, binding.loaded.as_deref()),
            (Some("Java_x_Y_z"), Some(0x1a2c0), Some("notes"))
        );
        assert!(JniBinding::parse(&json!({"status": "failed", "message": "x"})).is_err());
    }

    #[test]
    fn resource_entries_are_named_from_the_pools_before_them() {
        let mut table = ResourceTable::default();
        let page = json!({"rows": [
            {"kind": "string", "pool_offset": 12, "index": 19, "text": "res/-K.png"},
            {"kind": "string", "pool_offset": 11360, "index": 0, "text": "drawable"},
            {"kind": "string", "pool_offset": 11528, "index": 0, "text": "ic_launcher"},
            {"kind": "type_configuration", "offset": 14168, "type_name_index": 0, "type_pool_offset": 11360, "config_wire": format!("40{}", "0".repeat(126))},
            {"kind": "entry", "config_offset": 14168, "resource_id": 2130771968u64, "key_index": 0, "key_pool_offset": 11528, "entry_kind": "simple",
                "value": {"string_pool_offset": 12, "value_data": 19, "value_type": 3}},
            {"kind": "entry", "config_offset": 14168, "resource_id": 2130771969u64, "key_index": 0, "key_pool_offset": 11528, "entry_kind": "simple",
                "value": {"value_data": 0xff112233u32, "value_type": 0x1c}},
            {"kind": "entry", "config_offset": 14168, "resource_id": 2130771970u64, "key_index": 0, "key_pool_offset": 11528, "entry_kind": "bag", "item_count": 4},
        ], "next_offset": 320});
        assert_eq!(table.add_page(&page).unwrap(), 3);
        assert_eq!(table.next_offset, Some(320));
        let first = &table.resources[0];
        assert_eq!(
            (first.id, first.type_name.as_str(), first.name.as_str(), first.config.as_str(), first.value.as_str()),
            (0x7f01_0000, "drawable", "ic_launcher", "", "res/-K.png")
        );
        assert_eq!(table.resources[1].value, "#ff112233");
        assert_eq!(table.resources[2].value, "4 items");
        let summary =
            ResourceSummary::parse(&json!({"row_count": 571, "summary": {"entry_count": 215, "package_count": 1, "config_count": 12}}))
                .unwrap();
        assert_eq!((summary.entries, summary.rows), (215, 571));
    }
}
