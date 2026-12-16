//! The method lists of managed code (states 16, 17): a .NET assembly's
//! MethodDef tokens (`prepare_cil_sweep`, `run_cil_sweep_slice`,
//! `read_cil_sweep`), the methods of a Java class or archive (the JVM
//! sweep, each method in its own class's binary) and a WebAssembly
//! module's function bodies (the Wasm sweep). The engine lists methods only
//! through these sweeps; each row carries its own status and the pinned
//! pseudocode once decompiled.

use serde_json::{Value, json};

use super::common::{Status, page_number, reply_message};
use super::managed::{MethodSelector, Runtime};

/// Rows per page (the engine takes up to 128 for these sweeps).
pub const PAGE: usize = 128;

/// The sweep tools of `runtime` (prepare, run a slice, read a page).
pub fn tools(runtime: Runtime) -> Option<(&'static str, &'static str, &'static str)> {
    Some(match runtime {
        Runtime::Cil => ("prepare_cil_sweep", "run_cil_sweep_slice", "read_cil_sweep"),
        Runtime::Jvm => ("prepare_jvm_sweep", "run_jvm_sweep_slice", "read_jvm_sweep"),
        Runtime::Wasm => ("prepare_wasm_sweep", "run_wasm_sweep_slice", "read_wasm_sweep"),
        // DEX has its own reader (`super::dex`).
        Runtime::Dex => return None,
    })
}

pub fn prepare_arguments(binary_id: &str) -> Value {
    json!({"binary_id": binary_id})
}

/// One slice: up to 32 methods decompiled.
pub fn run_arguments(runtime: Runtime, binary_id: &str, sweep_id: &str) -> Value {
    let key = if runtime == Runtime::Wasm { "max_functions" } else { "max_methods" };
    json!({"binary_id": binary_id, "sweep_id": sweep_id, key: 32})
}

pub fn page_arguments(binary_id: &str, sweep_id: &str, offset: usize) -> Value {
    json!({"binary_id": binary_id, "sweep_id": sweep_id, "offset": offset, "limit": PAGE, "max_reply_bytes": 262_144})
}

/// Where a sweep stands.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Progress {
    pub sweep_id: String,
    /// Methods (functions with bodies, for WebAssembly).
    pub total: usize,
    pub pending: usize,
    pub complete: usize,
    pub partial: usize,
}

impl Progress {
    pub fn parse(reply: &Value) -> Result<Progress, String> {
        let sweep_id = reply["sweep_id"].as_str().ok_or_else(|| reply_message(reply, "The engine could not list this file's methods."))?;
        let count = |key: &str| page_number(&reply[key]).unwrap_or(0);
        let total =
            page_number(&reply["method_count"]).unwrap_or_else(|| count("function_count").saturating_sub(count("imported_function_count")));
        Ok(Progress {
            sweep_id: sweep_id.to_owned(),
            total,
            pending: count("pending"),
            complete: count("complete"),
            partial: count("partial"),
        })
    }

    pub fn finished(&self) -> bool {
        self.pending == 0
    }
}

/// One method of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// The binary the method is decompiled in: the assembly or module, or
    /// a JAR's class.
    pub binary_id: String,
    pub selector: MethodSelector,
    /// `complete`, `partial`…; `Missing` while it waits.
    pub status: Status,
}

impl Row {
    /// `method 0x06000042`, `func 12`, `method 3`: how the list names it
    /// until its pseudocode says more.
    pub fn label(&self) -> String {
        match self.selector {
            MethodSelector::Cil { token } => format!("method 0x{token:08x}"),
            MethodSelector::Wasm { index } => format!("func {index}"),
            MethodSelector::Jvm { method_index } => format!("method {method_index}"),
            MethodSelector::Dex { method_index, .. } => format!("method {method_index}"),
        }
    }
}

/// A page of rows of `binary_id`'s sweep, and the next offset.
pub fn parse_page(runtime: Runtime, binary_id: &str, reply: &Value) -> Result<(Vec<Row>, Option<usize>), String> {
    let entries = reply["entries"].as_array().ok_or_else(|| reply_message(reply, "The engine could not list this file's methods."))?;
    let rows = entries
        .iter()
        .filter_map(|entry| {
            let (binary, selector) = match runtime {
                Runtime::Cil => (binary_id.to_owned(), MethodSelector::Cil { token: u32::try_from(entry["token"].as_u64()?).ok()? }),
                Runtime::Jvm => (
                    entry["class_binary_id"].as_str()?.to_owned(),
                    MethodSelector::Jvm { method_index: page_number(&entry["method_index"])? },
                ),
                Runtime::Wasm if entry["imported"] == true => return None,
                Runtime::Wasm => {
                    (binary_id.to_owned(), MethodSelector::Wasm { index: u32::try_from(entry["function_index"].as_u64()?).ok()? })
                }
                Runtime::Dex => return None,
            };
            Some(Row { binary_id: binary, selector, status: Status::parse(&entry["result"]["status"]) })
        })
        .collect();
    Ok((rows, page_number(&reply["next_offset"])))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Hand-written replies in the engine's shapes (`cil_sweep::Page`,
    // `jvm_sweep::Page`, `wasm_sweep::Page`).
    #[test]
    fn each_runtimes_rows_name_their_method() {
        let cil = json!({"entries": [{"token": 0x0600_0042u32, "result": {"status": "complete", "artifact_id": "a", "error": null}},
            {"token": 0x0600_0043u32, "result": null}], "next_offset": 2});
        let (rows, next) = parse_page(Runtime::Cil, "asm", &cil).unwrap();
        assert_eq!(next, Some(2));
        assert_eq!(rows[0].selector, MethodSelector::Cil { token: 0x0600_0042 });
        assert_eq!(rows[0].label(), "method 0x06000042");
        assert_eq!((rows[0].status.clone(), rows[1].status.clone()), (Status::Complete, Status::Missing));

        let jvm = json!({"entries": [{"class_ordinal": 0, "class_binary_id": "main-class", "method_index": 1, "result": {"status": "partial"}}], "next_offset": null});
        let (rows, _) = parse_page(Runtime::Jvm, "jar", &jvm).unwrap();
        assert_eq!((rows[0].binary_id.as_str(), rows[0].selector), ("main-class", MethodSelector::Jvm { method_index: 1 }));

        let wasm = json!({"entries": [{"function_index": 0, "imported": true, "result": null}, {"function_index": 12, "imported": false, "result": {"status": "partial"}}]});
        let (rows, _) = parse_page(Runtime::Wasm, "module", &wasm).unwrap();
        assert_eq!(rows.len(), 1, "imports have no body");
        assert_eq!(rows[0].label(), "func 12");
        assert!(parse_page(Runtime::Cil, "x", &json!({"status": "failed", "message": "not managed"})).is_err());
    }

    #[test]
    fn progress_counts_methods_or_function_bodies() {
        let cil = Progress::parse(&json!({"sweep_id": "s", "method_count": 40, "pending": 8, "complete": 30, "partial": 2})).unwrap();
        assert_eq!((cil.total, cil.finished()), (40, false));
        let wasm = Progress::parse(&json!({"sweep_id": "s", "function_count": 20, "imported_function_count": 5, "pending": 0})).unwrap();
        assert_eq!((wasm.total, wasm.finished()), (15, true));
        assert!(Progress::parse(&json!({"status": "failed", "message": "no CLR header"})).is_err());
        assert_eq!(run_arguments(Runtime::Wasm, "m", "s")["max_functions"], 32);
        assert_eq!(tools(Runtime::Dex), None);
    }
}
