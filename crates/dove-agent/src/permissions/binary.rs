//! What a call of a Zword tool (dove's built-in binary analysis server,
//! `mcp__zword_<tool>`) does, by the tool's name. Zword marks most of its
//! tools as changing things because they save analysis in its store, so its
//! own hints can't tell reading a binary from renaming its functions or
//! starting a debugger: this table does. The compact catalog's gateways
//! (`invoke_tool`, `invoke_read_tool`) count as the tool they name.

use serde_json::Value;

use super::Category;

/// The server whose tools are judged here: dove's built-in one. No other
/// server can take a name whose tools would start `mcp__zword_`
/// ([`crate::mcp::reserves`]), so that prefix names its tools alone.
pub const SERVER: &str = "zword";

/// Tools that change what the store keeps of a binary: names, comments,
/// types, functions, patch sets, imported annotations.
const CHANGE: &[&str] = &[
    "annotate",
    "define_function",
    "define_types",
    "apply_type",
    "remove_types",
    "load_debug_info",
    "import_annotations",
    "interop_import",
    "patch",
];

/// Tools that run a binary's code in Zword's emulator.
const EMULATE: &[&str] = &["emulate_function", "emulate_until"];

/// Tools that read static libraries installed on this machine.
const LIBRARIES: &[&str] = &["apply_signatures"];

/// Tools that write a file or hand a binary's annotations out.
const WRITE: &[&str] = &["patch_write", "interop_export", "export_annotations"];

/// Tools that only read and analyse (their caches aside). Names starting
/// with `read_` or `search_` and the sweep tools count too ([`reads`]).
const READ: &[&str] = &[
    "analyze_function",
    "android_jni_binding",
    "android_resources",
    "annotations",
    "apple_firmware",
    "apple_platform",
    "assemble",
    "build_reference_index",
    "build_source_symbol_index",
    "build_string_index",
    "callees",
    "caller_args",
    "callers",
    "decode_img4_payload",
    "decode_ps_tim",
    "decode_ps_vag",
    "decode_xa_audio",
    "decompile",
    "decompile_at",
    "decompile_cil_method",
    "decompile_dex_method",
    "decompile_function",
    "decompile_jvm_method",
    "decompile_wasm_function",
    "diff_binaries",
    "discover_tools",
    "dyld_cache",
    "find_dex_methods",
    "find_function",
    "find_functions",
    "find_string",
    "find_string_references",
    "function_at",
    "function_coverage",
    "i64_inspect",
    "import_artifact",
    "index_source_directory",
    "inspect_artifact",
    "inspect_dyld_image",
    "inspect_fileset_image",
    "inspect_wasm_function",
    "inspect_xa_audio",
    "instructions_at",
    "kernelcache",
    "kernelcache_select_kext",
    "list_classes",
    "list_functions",
    "list_store",
    "materialize_apfs_file",
    "materialize_dmg_volume",
    "materialize_hfs_file",
    "materialize_img4_payload",
    "materialize_member",
    "materialize_slice",
    "metadata",
    "patch_preview",
    "patches",
    "persist_cil_control_flow",
    "persist_dex_method",
    "persist_wasm_function",
    "preparation_status",
    "prepare_binary",
    "preview_function_inventory",
    "preview_native_entry",
    "preview_native_function",
    "preview_native_functions",
    "render_android_jni",
    "resolve_data",
    "scan_ps_tim",
    "scan_ps_vag",
    "select_dyld_image",
    "select_fileset_image",
    "select_macho_slice",
    "session_info",
    "set_session_focus",
    "show_in_gui",
    "signature_matches",
    "types",
    "value_origin",
    "value_uses",
    "xrefs",
];

/// The compact catalog's gateways: `{ name, arguments }` runs `name`.
const GATEWAYS: &[&str] = &["invoke_tool", "invoke_read_tool"];

/// The Zword tool a call of the dove tool `tool` with `args` runs, when it
/// is one of Zword's: the gateways name theirs in `name` (`None` there when
/// they name none).
pub fn zword_tool<'a>(tool: &'a str, args: &'a Value) -> Option<Option<&'a str>> {
    let prefix = crate::mcp::mcp_tool_name(SERVER, "x");
    let own = tool.strip_prefix(prefix.strip_suffix('x').unwrap_or(&prefix))?;
    Some(if GATEWAYS.contains(&own) { args.get("name").and_then(Value::as_str).map(str::trim) } else { Some(own) })
}

/// What a session grant ("Allow … for the rest of this session") for a call
/// of `tool` with `args` is kept under, and checked by: a Zword gateway call
/// as the Zword tool it runs (`mcp__zword_emulate_function`), so allowing one
/// tool through `invoke_tool` never allows the others, and a direct call and
/// a gateway call of one tool share it; any other tool as itself. A debugger
/// tool's grant is for the program it names too (`mcp__zword_debug_open
/// bin/tar`): "Allow for tar" never starts another program.
pub fn grant_key(tool: &str, args: &Value) -> String {
    match zword_tool(tool, args) {
        Some(Some(inner)) if !inner.is_empty() => {
            let key = crate::mcp::mcp_tool_name(SERVER, inner);
            if of(inner) == Category::BinaryDebug {
                let prog = program(tool, args);
                let dbg_target = if inner == "debug_open" { debug_target(tool, args) } else { None };
                match (prog, dbg_target) {
                    (Some(prog), Some(tgt)) => format!("{key} {prog} @{tgt}"),
                    (Some(prog), None) => format!("{key} {prog}"),
                    (None, Some(tgt)) => format!("{key} @{tgt}"),
                    (None, None) => key,
                }
            } else {
                key
            }
        }
        _ => tool.to_owned(),
    }
}

/// The debugger target (`profile` or `socket`) a `debug_open` call names.
pub fn debug_target(tool: &str, args: &Value) -> Option<String> {
    let prefix = crate::mcp::mcp_tool_name(SERVER, "x");
    let own = tool.strip_prefix(prefix.strip_suffix('x').unwrap_or(&prefix))?;
    let (_, args) = target(own, args);
    ["profile", "socket"]
        .iter()
        .find_map(|key| args.get(*key).and_then(Value::as_str).map(str::trim).filter(|text| !text.is_empty()).map(str::to_owned))
}

/// The binary a call of the dove tool `tool` with `args` names (a gateway
/// call's: the one its tool's arguments name), as sent: a path or an ID.
pub fn program(tool: &str, args: &Value) -> Option<String> {
    let prefix = crate::mcp::mcp_tool_name(SERVER, "x");
    let own = tool.strip_prefix(prefix.strip_suffix('x').unwrap_or(&prefix))?;
    let (_, args) = target(own, args);
    ["path", "binary_id"]
        .iter()
        .find_map(|key| args.get(*key).and_then(Value::as_str).map(str::trim).filter(|text| !text.is_empty()).map(str::to_owned))
}

/// What a call of Zword's that asked was allowed as: the chat's record of
/// the answer ("You let AI run findstr.exe once").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Allowed {
    /// The Zword tool it ran (a gateway call's: the one it named).
    pub tool: String,
    /// The binary it named, as sent: a path or an ID.
    pub binary: Option<String>,
    /// For the rest of the task (a session grant), not once.
    pub for_task: bool,
}

const ALLOWED_ONCE: &str = "Allowed once: ";
const ALLOWED_FOR_TASK: &str = "Allowed for this task: ";

/// The runtime's record of allowing a binary call of the dove tool `tool`
/// with `args` (`for_task`: for the rest of the task), kept in the
/// transcript for the chat's card: "Allowed once: debug_open bin/tar".
/// `None` for a call that isn't a binary action that asks.
pub fn allowed_notice(tool: &str, args: &Value, for_task: bool) -> Option<String> {
    if !category(tool, args)?.is_binary() {
        return None;
    }
    let inner = zword_tool(tool, args)??;
    let lead = if for_task { ALLOWED_FOR_TASK } else { ALLOWED_ONCE };
    Some(match program(tool, args) {
        Some(binary) => format!("{lead}{inner} {binary}"),
        None => format!("{lead}{inner}"),
    })
}

/// [`allowed_notice`] read back.
pub fn allowed(text: &str) -> Option<Allowed> {
    let (rest, for_task) = match text.strip_prefix(ALLOWED_ONCE) {
        Some(rest) => (rest, false),
        None => (text.strip_prefix(ALLOWED_FOR_TASK)?, true),
    };
    let (tool, binary) = match rest.split_once(' ') {
        Some((tool, binary)) => (tool, Some(binary.to_owned())),
        None => (rest, None),
    };
    of(tool).is_binary().then(|| Allowed { tool: tool.to_owned(), binary, for_task })
}

/// The action a call of the dove tool `tool` with `args` is judged as, when
/// it is Zword's ([`zword_tool`]): `McpRead` for reading and analysis, a
/// binary category for the rest, `McpChange` for a tool this table doesn't
/// know (or a gateway call naming none).
pub fn category(tool: &str, args: &Value) -> Option<Category> {
    Some(match zword_tool(tool, args)? {
        Some(name) => of(name),
        None => Category::McpChange,
    })
}

/// Zword's tool `mcp_name` called with `args`, as the tool it runs and
/// that tool's arguments: a gateway call as the tool it names (its
/// `arguments` may come as a JSON string), one naming none as itself.
pub fn target(mcp_name: &str, args: &Value) -> (String, Value) {
    match args.get("name").and_then(Value::as_str).map(str::trim) {
        Some(name) if GATEWAYS.contains(&mcp_name) && !name.is_empty() => {
            let inner = match args.get("arguments") {
                Some(Value::String(text)) => serde_json::from_str(text).unwrap_or(Value::Null),
                Some(value) => value.clone(),
                None => Value::Null,
            };
            (name.to_owned(), inner)
        }
        _ => (mcp_name.to_owned(), args.clone()),
    }
}

/// The action Zword's tool `name` is (a gateway naming no tool changes
/// things).
pub fn of(name: &str) -> Category {
    if CHANGE.contains(&name) {
        Category::BinaryChange
    } else if EMULATE.contains(&name) {
        Category::BinaryEmulate
    } else if name.starts_with("debug_") {
        Category::BinaryDebug
    } else if LIBRARIES.contains(&name) {
        Category::BinaryLibraries
    } else if WRITE.contains(&name) {
        Category::BinaryWrite
    } else if reads(name) {
        Category::McpRead
    } else {
        Category::McpChange
    }
}

fn reads(name: &str) -> bool {
    READ.contains(&name) || name.starts_with("read_") || name.starts_with("search_") || name.contains("sweep")
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use serde_json::json;

    use super::*;

    fn judged(tool: &str, args: Value) -> Option<Category> {
        category(tool, &args)
    }

    #[test]
    fn zword_tools_are_judged_by_what_they_do() {
        use Category::*;
        for (tool, want) in [
            ("decompile", McpRead),
            ("list_functions", McpRead),
            ("find_string", McpRead),
            ("read_native_bytes", McpRead),
            ("search_bytes", McpRead),
            ("start_sweep", McpRead),
            ("sweep_job_status", McpRead),
            ("import_artifact", McpRead),
            ("discover_tools", McpRead),
            ("annotate", BinaryChange),
            ("define_types", BinaryChange),
            ("load_debug_info", BinaryChange),
            ("emulate_function", BinaryEmulate),
            ("emulate_until", BinaryEmulate),
            ("debug_open", BinaryDebug),
            ("debug_read", BinaryDebug),
            ("debug_run", BinaryDebug),
            ("debug_breakpoint", BinaryDebug),
            ("debug_close", BinaryDebug),
            ("debug_write", BinaryDebug),
            ("debug_call", BinaryDebug),
            ("apply_signatures", BinaryLibraries),
            ("patch_write", BinaryWrite),
            ("export_annotations", BinaryWrite),
            ("interop_export", BinaryWrite),
            ("frobnicate_binary", McpChange),
        ] {
            assert_eq!(judged(&format!("mcp__zword_{tool}"), json!({})), Some(want), "{tool}");
        }
    }

    #[test]
    fn a_gateway_call_is_judged_as_the_tool_it_names() {
        let invoke = |name: Value| judged("mcp__zword_invoke_tool", json!({ "name": name, "arguments": { "path": "a.dll" } }));
        assert_eq!(invoke(json!("patch_write")), Some(Category::BinaryWrite));
        assert_eq!(invoke(json!("search_strings")), Some(Category::McpRead));
        assert_eq!(invoke(json!("debug_call")), Some(Category::BinaryDebug));
        assert_eq!(invoke(json!("debug_run")), Some(Category::BinaryDebug), "all debug_* tools respect approvals.binary.debug");
        assert_eq!(invoke(json!(7)), Some(Category::McpChange), "a gateway call naming no tool asks");
        assert_eq!(
            judged("mcp__zword_invoke_read_tool", json!({ "name": "emulate_function" })),
            Some(Category::BinaryEmulate),
            "the read gateway doesn't make a tool read"
        );
    }

    #[test]
    fn a_gateway_grant_covers_only_the_tool_it_ran() {
        let via = |name: &str| grant_key("mcp__zword_invoke_tool", &json!({ "name": name, "arguments": {} }));
        assert_eq!(via("emulate_function"), "mcp__zword_emulate_function");
        assert_ne!(via("emulate_function"), via("debug_call"));
        assert_ne!(via("emulate_function"), via("patch_write"));
        assert_eq!(grant_key("mcp__zword_invoke_read_tool", &json!({ "name": "list_store" })), "mcp__zword_list_store");
        assert_eq!(grant_key("mcp__zword_emulate_function", &json!({})), via("emulate_function"), "direct and gateway calls share one");
        assert_eq!(grant_key("mcp__github_create_issue", &json!({ "name": "x" })), "mcp__github_create_issue");
        assert_eq!(grant_key("bash", &json!({ "command": "ls" })), "bash");
    }

    #[test]
    fn a_debugger_grant_covers_only_the_program_it_named() {
        let open = |path: &str| grant_key("mcp__zword_invoke_tool", &json!({ "name": "debug_open", "arguments": { "path": path } }));
        assert_eq!(open("bin/tar"), "mcp__zword_debug_open bin/tar");
        assert_eq!(
            grant_key("mcp__zword_debug_open", &json!({ "path": "bin/tar", "profile": "wsl" })),
            grant_key("mcp__zword_invoke_tool", &json!({ "name": "debug_open", "arguments": { "path": "bin/tar", "profile": "wsl" } })),
            "direct or not"
        );
        assert_ne!(
            grant_key("mcp__zword_debug_open", &json!({ "path": "bin/tar", "profile": "wsl" })),
            grant_key("mcp__zword_debug_open", &json!({ "path": "bin/tar", "profile": "other" })),
            "a different profile asks again"
        );
        assert_ne!(
            grant_key("mcp__zword_debug_open", &json!({ "path": "bin/tar", "socket": "127.0.0.1:1234" })),
            grant_key("mcp__zword_debug_open", &json!({ "path": "bin/tar", "socket": "127.0.0.1:9999" })),
            "a different socket asks again"
        );
        assert_ne!(open("bin/tar"), open("bin/sh"), "another program asks again");
        let as_text = json!({ "name": "debug_call", "arguments": "{\"path\":\"bin/tar\",\"function\":\"0x412cf0\"}" });
        assert_eq!(grant_key("mcp__zword_invoke_tool", &as_text), "mcp__zword_debug_call bin/tar");
        assert_ne!(grant_key("mcp__zword_invoke_tool", &as_text), open("bin/tar"), "each debugger tool asks on its own");
        assert_eq!(grant_key("mcp__zword_emulate_function", &json!({ "path": "bin/tar" })), "mcp__zword_emulate_function");
    }

    #[test]
    fn an_allowed_binary_call_is_recorded_and_read_back() {
        let open = json!({ "name": "debug_open", "arguments": { "path": "bin/tar", "profile": "WSL-gdbserver" } });
        let once = allowed_notice("mcp__zword_invoke_tool", &open, false).unwrap();
        assert_eq!(once, "Allowed once: debug_open bin/tar");
        assert_eq!(allowed(&once), Some(Allowed { tool: "debug_open".into(), binary: Some("bin/tar".into()), for_task: false }));
        let emulate = allowed_notice("mcp__zword_emulate_function", &json!({ "path": "dir with space/a.dll" }), true).unwrap();
        assert_eq!(
            allowed(&emulate),
            Some(Allowed { tool: "emulate_function".into(), binary: Some("dir with space/a.dll".into()), for_task: true })
        );
        assert_eq!(allowed_notice("mcp__zword_decompile", &json!({ "path": "a.dll" }), false), None, "reading never asks");
        assert_eq!(allowed_notice("bash", &json!({ "command": "ls" }), false), None);
        assert_eq!(allowed("Allowed once: rm -rf /"), None, "only a binary action's tool leads it");
        assert_eq!(allowed("The provider refused the request."), None);
    }

    #[test]
    fn other_servers_tools_are_not_zwords() {
        assert_eq!(judged("mcp__github_decompile", json!({})), None);
        assert_eq!(judged("mcp__zwordy_decompile", json!({})), None);
        assert_eq!(judged("decompile", json!({})), None);
    }
}
