//! The Binary view: compiled programs, libraries and packages read with the
//! Zword engine (`dove-binary`). This module holds what the rest of dove
//! uses to reach it: the actions that open a binary or show a place in one,
//! and each project's [`session::BinarySession`].

pub mod agent;
pub mod analysis;
pub mod changed;
pub mod compare;
pub mod learn;
pub mod session;
pub mod summary;

pub use compare::CompareWith;

use std::path::PathBuf;

use gpui_kit::*;
use serde::Deserialize;

actions!(
    binary,
    [
        /// Ctrl K's Go to address… (G in the Binary view): a hex address,
        /// shown in its function (state 12).
        GoToAddress,
        /// Ctrl K's Go to function… (Ctrl P in the Binary view): the
        /// sidebar's function filter (state 14).
        GoToFunction,
        /// Ctrl K's Find a constant…: the sidebar's Search on constants.
        FindConstant,
        /// Ctrl K's Find bytes…: the sidebar's Search on bytes.
        FindBytes,
        /// Ctrl K's Compare with another build… (frame C1).
        CompareBuilds,
        /// Ctrl K's Name library functions (frame C5).
        NameLibraryFunctions,
        /// Ctrl K's Load debug info… (a PDB, DWARF).
        LoadDebugInfo,
        /// Ctrl K's Ask AI about this function, and the document's Ask
        /// chip: the agents panel's composer with the place as context.
        AskAboutFunction,
        /// Ctrl Shift D: every bookmark (state 23).
        ShowBookmarks,
        /// Tab in a function: its C, or its assembly (state 24).
        ToggleCodeAssembly,
        /// N: rename what is selected (state 24).
        Rename,
        /// ;: comment the selected line or instruction.
        Comment,
        /// Y: set the type of what is selected.
        SetType,
        /// X: the references to what is selected (`pages::binary::ShowReferences`
        /// only shows the bottom tab).
        FindReferences,
        /// Ctrl Shift C: copy the address of what is selected.
        CopyAddress,
        /// Enter: follow the call on the selected line into its function.
        FollowCall,
        /// F7: into the call on the line (its function at its entry), else
        /// as F8. Nothing runs: it only moves through the code.
        StepInto,
        /// F8: the next line or instruction. Nothing runs.
        StepOver,
    ]
);

/// Open a file in the Binary view: Files' card for a binary, the explorer's
/// menu, Ctrl Alt B on a file. Automation dispatches it by name with
/// `{"path":"…"}`.
#[derive(Action, Clone, PartialEq, Eq, Deserialize)]
#[action(namespace = dove)]
pub struct OpenInBinary {
    pub path: PathBuf,
}

impl gpui_kit::private::schemars::JsonSchema for OpenInBinary {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "OpenInBinary".into()
    }

    fn json_schema(_: &mut gpui_kit::private::schemars::SchemaGenerator) -> gpui_kit::private::schemars::Schema {
        gpui_kit::private::schemars::json_schema!({
            "type": "object",
            "required": ["path"],
            "properties": { "path": { "type": "string" } }
        })
    }
}

/// Show a place of a binary in the Binary view, opening the binary if it is
/// not open: an agent's step, a reference, a search hit. Automation
/// dispatches it by name with `{"binary":"…","function":"…","address":…}`.
#[derive(Action, Clone, PartialEq, Eq, Deserialize)]
#[action(namespace = dove)]
pub struct ShowInBinary {
    /// The binary: a path, or the Zword binary ID (SHA-256) of one already
    /// open.
    pub binary: String,
    /// A function's name, when the place is named.
    pub function: Option<String>,
    /// An address: the function's start or any address inside it.
    pub address: Option<u64>,
}

impl gpui_kit::private::schemars::JsonSchema for ShowInBinary {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "ShowInBinary".into()
    }

    fn json_schema(_: &mut gpui_kit::private::schemars::SchemaGenerator) -> gpui_kit::private::schemars::Schema {
        gpui_kit::private::schemars::json_schema!({
            "type": "object",
            "required": ["binary"],
            "properties": {
                "binary": { "type": "string" },
                "function": { "type": ["string", "null"] },
                "address": { "type": ["integer", "null"], "minimum": 0 }
            }
        })
    }
}

/// The binary a [`ShowInBinary`] names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resolved {
    /// One already open.
    Open(session::BinaryKey),
    /// A file to open: absolute, or the project's file the relative path
    /// names.
    Path(PathBuf),
}

/// Resolve `binary` (the Zword ID of an open binary, or a path relative to
/// `root` or absolute) among the `open` binaries.
pub fn resolve_binary(binary: &str, root: &std::path::Path, open: &[session::OpenBinary]) -> Result<Resolved, String> {
    resolve_among(binary, root, open.iter().map(|open| (open.key, open.binary_id.as_deref())))
}

fn resolve_among<'a>(
    binary: &str,
    root: &std::path::Path,
    mut open: impl Iterator<Item = (session::BinaryKey, Option<&'a str>)>,
) -> Result<Resolved, String> {
    let binary = binary.trim();
    if binary.is_empty() {
        return Err("Name the binary: a path or the binary_id of an open one".to_owned());
    }
    let id = binary.to_ascii_lowercase();
    if dove_binary::wire::common::valid_binary_id(&id) {
        return open
            .find(|(_, open)| *open == Some(id.as_str()))
            .map(|(key, _)| Resolved::Open(key))
            .ok_or_else(|| format!("No open binary has the ID {id}: give its path instead"));
    }
    let path = std::path::Path::new(binary);
    Ok(Resolved::Path(if path.is_absolute() { path.to_path_buf() } else { root.join(path) }))
}

/// The status bar's words in the Binary view (frames A2–A5): where the
/// document in front is ("Line 10 · 0x10001062", "Block 1 of 17 ·
/// 0x14000ca10", the binary's name for a page), the format and
/// architecture ("PE · x64"), the calling convention ("Microsoft x64") and
/// what the document shows ("C", "Assembly", "Overview"); while the binary
/// opens or after it failed, what happened.
pub fn status_words(session: &session::BinarySession) -> Vec<gpui_kit::SharedString> {
    use session::Load;
    let Some(binary) = session.active() else {
        return Vec::new();
    };
    match &binary.load {
        Load::Opening => vec![format!("Opening {}…", binary.name).into()],
        Load::Failed(message) => vec![format!("{} couldn't be opened: {message}", binary.name).into()],
        Load::Ready => {
            let shown = session.shown();
            let ours = shown.binary == Some(binary.key);
            if ours && shown.whole && session.status_words(binary.key).is_none() {
                return shown.status.clone();
            }
            let place = match (session.status_words(binary.key), ours && !shown.status.is_empty()) {
                (Some(words), _) => words.to_string(),
                (None, true) => shown.status.join(" · "),
                (None, false) => binary.name.to_string(),
            };
            let facts = binary.facts.as_ref();
            let convention =
                shown.convention.clone().filter(|_| ours).or_else(|| {
                    facts.and_then(|facts| default_convention(&facts.format, &facts.architecture)).map(SharedString::new_static)
                });
            let what = match (ours, shown.mode) {
                (true, Some(mode)) => Some(SharedString::new_static(mode)),
                (true, None) if !shown.title.is_empty() => Some(shown.title.clone()),
                _ => None,
            };
            status_line(place, facts.map(|facts| (&facts.format, &facts.architecture)), convention, what)
        }
    }
}

/// [`status_words`]' words from their parts.
fn status_line(
    place: String,
    machine: Option<(&SharedString, &SharedString)>,
    convention: Option<SharedString>,
    what: Option<SharedString>,
) -> Vec<SharedString> {
    let mut words: Vec<SharedString> = vec![place.into()];
    words.extend(machine.map(|(format, architecture)| match architecture.is_empty() {
        true => format.clone(),
        false => SharedString::from(format!("{format} · {architecture}")),
    }));
    words.extend(convention);
    words.extend(what);
    words
}

/// The calling convention Zword reads a binary's functions with when
/// nothing says otherwise (its `AbiId::default_for`), in the user's words,
/// from the format and architecture as the session labels them.
pub fn default_convention(format: &str, architecture: &str) -> Option<&'static str> {
    Some(match (format, architecture) {
        ("PE", "x64") => "Microsoft x64",
        ("ELF" | "Mach-O", "x64") => "System V x64",
        ("ELF", "ARM64") => "AAPCS64",
        ("Mach-O", "ARM64") => "Apple ARM64",
        ("PE", "ARM64") => "Windows ARM64",
        ("PE" | "ELF" | "Mach-O", "x86") => "cdecl",
        ("PE", "ARM") => "AAPCS VFP",
        ("ELF" | "Mach-O", "ARM") => "AAPCS",
        ("ELF", "RISC-V 64") => "RISC-V LP64D",
        _ => return None,
    })
}

/// A calling convention Zword names (`microsoft_x64` in a decompilation's
/// `// assumes:` line) in the user's words.
pub fn convention_label(name: &str) -> SharedString {
    let known = match name {
        "microsoft_x64" => "Microsoft x64",
        "sysv_amd64" | "sysv_x86_64" => "System V x64",
        "aapcs64" => "AAPCS64",
        "aapcs64_darwin" => "Apple ARM64",
        "aapcs64_windows" => "Windows ARM64",
        "i386_cdecl" | "cdecl" => "cdecl",
        "i386_stdcall" | "stdcall" => "stdcall",
        "i386_fastcall" | "fastcall" => "fastcall",
        "i386_thiscall" | "thiscall" => "thiscall",
        "aapcs32" => "AAPCS",
        "aapcs32_vfp" => "AAPCS VFP",
        "riscv_lp64d" => "RISC-V LP64D",
        other => return dove_binary::wire::text::label(&other.replace('_', " ")).into(),
    };
    SharedString::new_static(known)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{path::Path, prelude::rust_2024::test};

    const ID: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn the_status_bar_reads_as_the_design_does() {
        let (format, architecture) = (SharedString::from("PE"), SharedString::from("x64"));
        let words = status_line(
            "Line 10 · 0x10001062".into(),
            Some((&format, &architecture)),
            default_convention("PE", "x64").map(SharedString::new_static),
            Some("C".into()),
        );
        assert_eq!(words, ["Line 10 · 0x10001062", "PE · x64", "Microsoft x64", "C"]);
        assert_eq!(convention_label("microsoft_x64"), "Microsoft x64");
        assert_eq!(convention_label("go_internal_amd64"), "go internal amd64", "an unknown one reads as Zword names it");
        assert_eq!(default_convention("WebAssembly", "Wasm"), None);
    }

    #[test]
    fn show_in_binary_names_an_open_binary_or_a_file() {
        let root = Path::new("/work/app");
        let open = || [(1, None), (2, Some(ID))].into_iter();
        assert_eq!(resolve_among(ID, root, open()), Ok(Resolved::Open(2)));
        assert_eq!(resolve_among(&ID.to_ascii_uppercase(), root, open()), Ok(Resolved::Open(2)), "IDs ignore case");
        assert!(resolve_among(&ID.replace('8', "9"), root, open()).unwrap_err().contains("No open binary"), "an ID that isn't open");
        assert_eq!(resolve_among("bin/app.exe", root, open()), Ok(Resolved::Path(root.join("bin/app.exe"))), "relative to the project");
        let absolute = std::env::temp_dir().join("tool.dll");
        assert_eq!(resolve_among(absolute.to_str().unwrap(), root, open()), Ok(Resolved::Path(absolute.clone())));
        assert!(resolve_among("  ", root, open()).is_err());
    }
}
