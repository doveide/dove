//! The Firefox Profiler's processed format, as samply saves it
//! (`samply record --save-only -o profile.json.gz`), with samply's symbol
//! sidecar (`--unstable-presymbolicate`, `profile.json.syms.json`).
//!
//! A samply profile is unsymbolicated: its functions are addresses in a
//! library. The sidecar maps each library's addresses to symbols (and a
//! source file and line for the symbol); without one, frames keep their
//! addresses until [`crate::symbolize`] resolves them from the binaries.

use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::Value;

use crate::model::{Builder, Profile, Source, Thread};

#[derive(Deserialize)]
struct Raw {
    meta: Meta,
    #[serde(default)]
    libs: Vec<Lib>,
    threads: Vec<RawThread>,
    #[serde(default)]
    shared: Option<Shared>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Meta {
    /// Milliseconds between samples.
    interval: f64,
    #[serde(default)]
    product: Option<String>,
    #[serde(default)]
    profiling_start_time: Option<f64>,
    #[serde(default)]
    profiling_end_time: Option<f64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Lib {
    name: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    debug_name: Option<String>,
    #[serde(default)]
    debug_path: Option<String>,
    #[serde(default)]
    breakpad_id: Option<String>,
    #[serde(default)]
    code_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Shared {
    #[serde(default)]
    string_array: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawThread {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    process_name: Option<String>,
    #[serde(default)]
    pid: Value,
    #[serde(default)]
    tid: Value,
    #[serde(default)]
    string_array: Option<Vec<String>>,
    frame_table: FrameTable,
    func_table: FuncTable,
    #[serde(default)]
    resource_table: Option<ResourceTable>,
    stack_table: StackTable,
    samples: Samples,
    #[serde(default)]
    native_symbols: Option<NativeSymbols>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FrameTable {
    #[serde(default)]
    address: Vec<Option<i64>>,
    func: Vec<u32>,
    #[serde(default)]
    line: Vec<Option<u32>>,
    #[serde(default)]
    native_symbol: Vec<Option<u32>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FuncTable {
    name: Vec<u32>,
    #[serde(default)]
    resource: Vec<Option<i64>>,
    #[serde(default)]
    file_name: Vec<Option<u32>>,
    #[serde(default)]
    line_number: Vec<Option<u32>>,
}

#[derive(Deserialize)]
struct ResourceTable {
    #[serde(default)]
    lib: Vec<Option<i64>>,
}

#[derive(Deserialize)]
struct StackTable {
    prefix: Vec<Option<u32>>,
    frame: Vec<u32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Samples {
    stack: Vec<Option<u32>>,
    #[serde(default)]
    time: Option<Vec<f64>>,
    #[serde(default)]
    time_deltas: Option<Vec<f64>>,
    #[serde(default)]
    weight: Option<Vec<f64>>,
    #[serde(default)]
    weight_type: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NativeSymbols {
    name: Vec<u32>,
}

/// samply's `--unstable-presymbolicate` sidecar.
#[derive(Deserialize)]
struct Syms {
    string_table: Vec<String>,
    data: Vec<LibSyms>,
}

#[derive(Deserialize)]
struct LibSyms {
    debug_name: String,
    debug_id: String,
    #[serde(default)]
    code_id: Option<String>,
    symbol_table: Vec<SymEntry>,
    #[serde(default)]
    known_addresses: Vec<(u64, u32)>,
}

#[derive(Deserialize)]
struct SymEntry {
    rva: u64,
    size: u64,
    symbol: u32,
    #[serde(default)]
    frames: Option<Vec<SymFrame>>,
}

#[derive(Deserialize)]
struct SymFrame {
    #[serde(default)]
    function: Option<u32>,
    #[serde(default)]
    file: Option<u32>,
    #[serde(default)]
    line: Option<u32>,
}

/// What the sidecar says about an address.
struct Symbol<'a> {
    name: &'a str,
    file: Option<&'a str>,
    line: u32,
}

impl LibSyms {
    fn lookup<'a>(&self, strings: &'a [String], address: u64) -> Option<Symbol<'a>> {
        let entry = match self.known_addresses.binary_search_by_key(&address, |(at, _)| *at) {
            Ok(at) => self.symbol_table.get(self.known_addresses[at].1 as usize)?,
            Err(_) => {
                let at = self.symbol_table.partition_point(|entry| entry.rva <= address).checked_sub(1)?;
                let entry = &self.symbol_table[at];
                if address >= entry.rva + entry.size.max(1) {
                    return None;
                }
                entry
            }
        };
        let name = strings.get(entry.symbol as usize)?;
        // The symbol's own frame (the others are what was inlined at its start).
        let frame = entry.frames.as_ref().and_then(|frames| {
            frames
                .iter()
                .find(|frame| frame.function == Some(entry.symbol))
                .or(frames.last())
        });
        Some(Symbol {
            name,
            file: frame
                .and_then(|frame| frame.file)
                .and_then(|file| strings.get(file as usize))
                .map(String::as_str),
            line: frame.and_then(|frame| frame.line).unwrap_or(0),
        })
    }
}

/// A library's id as the sidecar spells it (`cfd9926a-f780-…`) or the
/// profile does (`CFD9926AF780…0`, with the age appended): 32 hex digits.
fn normalized_id(id: &str) -> String {
    id.chars().filter(char::is_ascii_hexdigit).take(32).collect::<String>().to_ascii_uppercase()
}

/// Where samply put the sidecar of `profile`: `x.json.gz` → `x.json.syms.json`.
pub fn sidecar_path(profile: &Path) -> PathBuf {
    let name = profile.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let stem = name.strip_suffix(".gz").unwrap_or(&name);
    profile.with_file_name(format!("{stem}.syms.json"))
}

/// Whether `bytes` (decompressed) look like a Firefox processed profile.
pub fn sniff(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(4096)];
    let head = String::from_utf8_lossy(head);
    head.trim_start().starts_with('{') && head.contains("\"meta\"")
}

/// Read a processed profile (already decompressed), symbolicated with the
/// sidecar's JSON when there is one.
pub fn parse(bytes: &[u8], sidecar: Option<&[u8]>, name: &str) -> Result<Profile, String> {
    let raw: Raw = serde_json::from_slice(bytes).map_err(|err| format!("Not a Firefox profile: {err}"))?;
    let syms: Option<Syms> = match sidecar {
        Some(bytes) => {
            Some(serde_json::from_slice(bytes).map_err(|err| format!("Unreadable samply symbol file: {err}"))?)
        }
        None => None,
    };
    let product = raw.meta.product.clone().filter(|product| !product.is_empty());
    let mut builder = Builder::new(product.unwrap_or_else(|| name.to_owned()), Source::Samply, "cpu");
    let interval_ns = raw.meta.interval * 1e6;
    builder.profile.interval = interval_ns;
    if let (Some(start), Some(end)) = (raw.meta.profiling_start_time, raw.meta.profiling_end_time) {
        builder.profile.duration = ((end - start) * 1e6).max(0.);
    }

    // Each library of the profile: its module and its sidecar symbols.
    let libs: Vec<(u32, Option<&LibSyms>)> = raw
        .libs
        .iter()
        .map(|lib| {
            let module = builder.module(
                &lib.name,
                lib.path.as_ref().map(PathBuf::from),
                lib.debug_path.as_ref().filter(|path| Some(*path) != lib.path.as_ref()).map(PathBuf::from),
            );
            let syms = syms.as_ref().and_then(|syms| {
                let debug_name = lib.debug_name.as_deref().unwrap_or(&lib.name);
                let id = lib.breakpad_id.as_deref().map(normalized_id);
                syms.data.iter().find(|data| {
                    data.debug_name == debug_name
                        && (id.as_deref() == Some(normalized_id(&data.debug_id).as_str())
                            || (data.code_id.is_some() && data.code_id == lib.code_id))
                })
            });
            (module, syms)
        })
        .collect();
    let empty = Vec::new();
    let sym_strings = syms.as_ref().map_or(&empty, |syms| &syms.string_table);

    // Sample times, made relative to the first sample of any thread.
    let first_time = raw
        .threads
        .iter()
        .filter_map(|thread| sample_times(&thread.samples).into_iter().reduce(f64::min))
        .reduce(f64::min)
        .unwrap_or(0.);

    let shared_strings = raw.shared.as_ref().and_then(|shared| shared.string_array.as_ref());
    for thread in &raw.threads {
        if thread.samples.stack.iter().all(Option::is_none) {
            continue;
        }
        let Some(strings) = thread.string_array.as_ref().or(shared_strings) else {
            return Err("The profile has no string table".into());
        };
        let string = |index: u32| strings.get(index as usize).map(String::as_str).unwrap_or("");
        let index = builder.thread(Thread {
            name: thread.name.clone().or_else(|| thread.process_name.clone()).unwrap_or_default(),
            pid: id_text(&thread.pid),
            tid: id_text(&thread.tid),
        });

        // Each frame of the thread as a frame of the model.
        let frames = &thread.frame_table;
        let funcs = &thread.func_table;
        let mut frame_map: Vec<Option<u32>> = vec![None; frames.func.len()];
        let mut global_frame = |builder: &mut Builder, local: u32| -> u32 {
            if let Some(global) = frame_map[local as usize] {
                return global;
            }
            let at = local as usize;
            let func = frames.func[at] as usize;
            let address = frames.address.get(at).copied().flatten().filter(|address| *address >= 0).map(|a| a as u64);
            let lib = funcs
                .resource
                .get(func)
                .copied()
                .flatten()
                .and_then(|resource| {
                    thread.resource_table.as_ref()?.lib.get(usize::try_from(resource).ok()?).copied().flatten()
                })
                .and_then(|lib| libs.get(usize::try_from(lib).ok()?));
            let module = lib.map(|(module, _)| *module);
            let symbol = lib
                .and_then(|(_, syms)| *syms)
                .zip(address)
                .and_then(|(syms, address)| syms.lookup(sym_strings, address));
            let native = frames
                .native_symbol
                .get(at)
                .copied()
                .flatten()
                .and_then(|symbol| thread.native_symbols.as_ref()?.name.get(symbol as usize).copied())
                .map(string);
            let line = frames.line.get(at).copied().flatten().unwrap_or(0);
            let global_func = match symbol {
                Some(symbol) => builder.func(symbol.name, symbol.file.map(PathBuf::from), symbol.line, module),
                None => {
                    let name = native.unwrap_or_else(|| string(funcs.name[func]));
                    let file = funcs.file_name.get(func).copied().flatten().map(|file| PathBuf::from(string(file)));
                    let start = funcs.line_number.get(func).copied().flatten().unwrap_or(0);
                    // An address for a name: say which library it is in.
                    let name = match (name.starts_with("0x"), module) {
                        (true, Some(module)) => format!("{}!{name}", builder.profile.modules[module as usize].name),
                        _ => name.to_owned(),
                    };
                    builder.func(&name, file, start, module)
                }
            };
            let global = builder.frame(global_func, line, address);
            frame_map[at] = Some(global);
            global
        };

        let stacks = &thread.stack_table;
        let mut stack_map: Vec<Option<u32>> = vec![None; stacks.frame.len()];
        for at in 0..stacks.frame.len() {
            let frame = global_frame(&mut builder, stacks.frame[at]);
            let parent = stacks.prefix[at].and_then(|prefix| stack_map.get(prefix as usize).copied().flatten());
            stack_map[at] = Some(builder.stack(parent, frame));
        }

        let times = sample_times(&thread.samples);
        // Samples count once each, or carry a count; tracing weights are ms.
        let tracing = thread.samples.weight_type.as_deref() == Some("tracing-ms");
        for (at, stack) in thread.samples.stack.iter().enumerate() {
            let Some(stack) = stack.and_then(|stack| stack_map.get(stack as usize).copied().flatten()) else {
                continue;
            };
            let count = thread.samples.weight.as_ref().and_then(|weights| weights.get(at)).copied().unwrap_or(1.);
            let weight = if tracing { count * 1e6 } else { count * interval_ns };
            let time = times.get(at).map_or(f64::NAN, |time| (time - first_time) * 1e6);
            builder.sample(stack, time, weight, index);
        }
    }
    if builder.profile.samples.is_empty() {
        return Err("The profile has no samples".into());
    }
    Ok(builder.finish())
}

fn sample_times(samples: &Samples) -> Vec<f64> {
    if let Some(times) = &samples.time {
        return times.clone();
    }
    let Some(deltas) = &samples.time_deltas else {
        return Vec::new();
    };
    let mut now = 0.;
    deltas
        .iter()
        .map(|delta| {
            now += delta;
            now
        })
        .collect()
}

fn id_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sidecar_sits_beside_the_profile() {
        assert_eq!(
            sidecar_path(Path::new("/t/prof.json.gz")),
            PathBuf::from("/t/prof.json.syms.json")
        );
        assert_eq!(sidecar_path(Path::new("/t/p.json")), PathBuf::from("/t/p.json.syms.json"));
    }

    #[test]
    fn ids_match_across_spellings() {
        assert_eq!(
            normalized_id("cfd9926a-f780-eaaa-5f29-719cda4a3767"),
            normalized_id("CFD9926AF780EAAA5F29719CDA4A37670")
        );
    }
}
