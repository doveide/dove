//! Library signature sets from the toolchains installed on this computer:
//! the static libraries of Visual Studio's C and C++ runtime and of the
//! Windows SDK (`.lib` archives of COFF objects), so `apply_signatures`
//! can name the runtime functions linked into a Windows program. The
//! engine's own search for system libraries knows only Linux and MinGW
//! paths, and nothing is downloaded.
//!
//! The sets are built here, in dove's own process, rather than by a
//! worker: the inputs are the user's own toolchain files (never a file of
//! the project or the binary being read), each is read once, and the
//! result is cached. Zword's builder parses archives with bounded readers
//! and skips members it can't read.
//!
//! The cache is a manifest in the engine's folder keyed by each `.lib`
//! file's path, size and modification time: a toolchain update (a new
//! folder, or a changed file) builds its sets again, and only the sets of
//! the files present now are used.

use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    time::UNIX_EPOCH,
};

use anyhow::{Context, Result};
use serde_json::{Value, json};
use zword::libsig::{
    generate::{self, BuildOptions},
    stored,
};

use crate::paths;

pub use zword::libsig::format::Arch;

/// The manifest's file name in the engine's folder.
const MANIFEST: &str = "libsets.json";
const MANIFEST_VERSION: u64 = 1;
/// Archives read at once.
const THREADS: usize = 4;

/// Where a toolchain's libraries come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Source {
    VisualStudio,
    WindowsSdk,
}

/// One installed toolchain's library folder for an architecture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Toolchain {
    pub source: Source,
    /// "Visual Studio 2022", "Windows SDK".
    pub label: String,
    /// The toolset's or SDK's version ("14.51.36231", "10.0.26100.0"): the
    /// sets' version.
    pub version: String,
    /// The static libraries read, release builds only.
    pub files: Vec<PathBuf>,
}

/// The toolchains of this computer with libraries for `arch`: the newest
/// MSVC toolset of each Visual Studio installation, and the newest
/// Windows SDK. Empty on other systems.
pub fn find(arch: Arch) -> Vec<Toolchain> {
    let folder = match arch {
        Arch::X86_64 => "x64",
        Arch::Aarch64 => "arm64",
    };
    let roots: Vec<PathBuf> = ["ProgramFiles", "ProgramFiles(x86)"].iter().filter_map(std::env::var_os).map(PathBuf::from).collect();
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for root in &roots {
        // <root>/Microsoft Visual Studio/<2022|17|18>/<edition>/VC/Tools/MSVC/<toolset>/lib/<arch>
        for release in listed(&root.join("Microsoft Visual Studio")) {
            let Some(label) = release.file_name().and_then(|name| name.to_str()).and_then(visual_studio_label) else { continue };
            for edition in listed(&release) {
                let Some(toolset) = newest_matching(&edition.join("VC").join("Tools").join("MSVC"), |toolset| {
                    !libraries(&toolset.join("lib").join(folder)).is_empty()
                }) else {
                    continue;
                };
                let lib = toolset.join("lib").join(folder);
                if !seen.insert(lib.clone()) {
                    continue;
                }
                let files = libraries(&lib);
                if !files.is_empty() {
                    out.push(Toolchain { source: Source::VisualStudio, label: label.clone(), version: file_name(&toolset), files });
                }
            }
        }
    }
    for root in &roots {
        // <root>/Windows Kits/10/Lib/<version>/{ucrt,um}/<arch>
        let Some(version) = newest_matching(&root.join("Windows Kits").join("10").join("Lib"), |ver| {
            !libraries(&ver.join("ucrt").join(folder)).is_empty() || !libraries(&ver.join("um").join(folder)).is_empty()
        }) else {
            continue;
        };
        if !seen.insert(version.clone()) {
            continue;
        }
        let mut files = libraries(&version.join("ucrt").join(folder));
        files.extend(libraries(&version.join("um").join(folder)));
        if !files.is_empty() {
            out.push(Toolchain { source: Source::WindowsSdk, label: "Windows SDK".into(), version: file_name(&version), files });
        }
    }
    out
}

/// "Visual Studio 2022" for its installation folder (`2022`, or the
/// release number `17`, `18` newer installers use).
pub fn visual_studio_label(folder: &str) -> Option<String> {
    let year = match folder {
        "15" => "2017",
        "16" => "2019",
        "17" => "2022",
        "18" => "2026",
        year if year.len() == 4 && year.starts_with("20") && year.bytes().all(|byte| byte.is_ascii_digit()) => year,
        _ => return None,
    };
    Some(format!("Visual Studio {year}"))
}

fn listed(directory: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(directory) else { return Vec::new() };
    let mut out: Vec<PathBuf> = entries.filter_map(|entry| entry.ok().map(|entry| entry.path())).filter(|path| path.is_dir()).collect();
    out.sort();
    out
}

fn file_name(path: &Path) -> String {
    path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()
}

/// The subfolder with the highest dotted version number that satisfies `pred`.
fn newest_matching(directory: &Path, mut pred: impl FnMut(&Path) -> bool) -> Option<PathBuf> {
    listed(directory)
        .into_iter()
        .filter(|path| pred(path))
        .filter_map(|path| Some((version_key(&file_name(&path))?, path)))
        .max()
        .map(|(_, path)| path)
}

#[cfg(test)]
fn newest(directory: &Path) -> Option<PathBuf> {
    newest_matching(directory, |_| true)
}

fn version_key(name: &str) -> Option<Vec<u64>> {
    name.split('.').map(|part| part.parse().ok()).collect()
}

/// The release static libraries of a folder: `.lib` files, without the
/// sanitizer and fuzzer runtimes, the variants (`ucrt.osmode.lib`) and the
/// debug builds (`libcmtd.lib` beside `libcmt.lib`).
fn libraries(directory: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(directory) else { return Vec::new() };
    let paths: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.is_file() && path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("lib")))
        .collect();
    let stems: HashSet<String> =
        paths.iter().filter_map(|path| path.file_stem()).map(|stem| stem.to_string_lossy().to_lowercase()).collect();
    let mut out: Vec<PathBuf> = paths
        .into_iter()
        .filter(|path| path.file_stem().is_some_and(|stem| release_library(&stem.to_string_lossy().to_lowercase(), &stems)))
        .collect();
    out.sort();
    out
}

fn release_library(stem: &str, stems: &HashSet<String>) -> bool {
    if stem.contains('.') || stem.starts_with("clang_rt") {
        return false;
    }
    let debug =
        ["d", "d0", "d1"].iter().any(|suffix| stem.strip_suffix(suffix).is_some_and(|base| !base.is_empty() && stems.contains(base)));
    !debug
}

/// A set built from one library.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuiltSet {
    pub id: String,
    pub name: String,
    pub functions: usize,
    pub source: Source,
}

/// The sets of the toolchains, built or from the cache.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Built {
    /// The sets with functions, to match with.
    pub sets: Vec<BuiltSet>,
    /// Library files read for them.
    pub files: usize,
    /// Files that could not be read, with why.
    pub failed: Vec<(PathBuf, String)>,
}

/// One file's record in the manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Record {
    size: u64,
    modified_ms: u64,
    sets: Vec<(String, String, usize)>,
}

fn stamp(path: &Path) -> Option<(u64, u64)> {
    let metadata = fs::metadata(path).ok()?;
    let modified = metadata.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_millis() as u64;
    Some((metadata.len(), modified))
}

fn read_manifest(path: &Path) -> BTreeMap<PathBuf, Record> {
    let Ok(text) = fs::read_to_string(path) else { return BTreeMap::new() };
    let Ok(manifest) = serde_json::from_str::<Value>(&text) else { return BTreeMap::new() };
    if manifest["version"].as_u64() != Some(MANIFEST_VERSION) {
        return BTreeMap::new();
    }
    let mut out = BTreeMap::new();
    for row in manifest["files"].as_array().into_iter().flatten() {
        let (Some(path), Some(size), Some(modified_ms)) = (row["path"].as_str(), row["size"].as_u64(), row["modified_ms"].as_u64()) else {
            continue;
        };
        let sets = row["sets"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|set| Some((set["id"].as_str()?.to_owned(), set["name"].as_str()?.to_owned(), set["functions"].as_u64()? as usize)))
            .collect();
        out.insert(PathBuf::from(path), Record { size, modified_ms, sets });
    }
    out
}

fn write_manifest(path: &Path, records: &BTreeMap<PathBuf, Record>) -> Result<()> {
    let files: Vec<Value> = records
        .iter()
        .map(|(file, record)| {
            json!({
                "path": file.to_string_lossy(),
                "size": record.size,
                "modified_ms": record.modified_ms,
                "sets": record.sets.iter().map(|(id, name, functions)| json!({"id": id, "name": name, "functions": functions})).collect::<Vec<_>>(),
            })
        })
        .collect();
    static NEXT_TMP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let text = serde_json::to_string(&json!({"version": MANIFEST_VERSION, "files": files}))?;
    let seq = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
    let staged = path.with_extension(format!("json.{}.{seq}.tmp", std::process::id()));
    fs::write(&staged, text).with_context(|| format!("writing {}", staged.display()))?;
    fs::rename(&staged, path).with_context(|| format!("writing {}", path.display()))
}

fn sets_present(store: &Path, sets: &[(String, String, usize)]) -> bool {
    let dir = store.join("libsig-sets").join("v1");
    sets.iter().all(|(id, _, _)| dir.join(format!("{id}.zls")).is_file())
}

/// The sets of `toolchains`' libraries in the store of the engine folder
/// `folder` (`Engine::folder`): files the manifest knows unchanged are
/// not read again; the others are built and saved. `progress` hears
/// (files done, files in all). Blocking and slow the first time (a minute
/// for a full Visual Studio and SDK): call it off the UI thread, after a
/// server of the engine started (the store's trust is the server's).
pub fn build(folder: &Path, toolchains: &[Toolchain], progress: &(dyn Fn(usize, usize) + Sync)) -> Result<Built> {
    let manifest_path = folder.join(MANIFEST);
    let store = paths::store(folder);
    let known = read_manifest(&manifest_path);
    let files: Vec<(PathBuf, Source, String)> = toolchains
        .iter()
        .flat_map(|toolchain| toolchain.files.iter().map(|file| (file.clone(), toolchain.source, toolchain.version.clone())))
        .collect();
    let total = files.len();
    let done = AtomicUsize::new(0);
    let next = AtomicUsize::new(0);
    let records: Mutex<BTreeMap<PathBuf, Record>> = Mutex::default();
    let failed: Mutex<Vec<(PathBuf, String)>> = Mutex::default();
    progress(0, total);
    let work = || {
        loop {
            let at = next.fetch_add(1, Ordering::Relaxed);
            let Some((file, _, version)) = files.get(at) else { break };
            let Some((size, modified_ms)) = stamp(file) else {
                failed.lock().unwrap_or_else(PoisonError::into_inner).push((file.clone(), "the file can't be read".into()));
                progress(done.fetch_add(1, Ordering::Relaxed) + 1, total);
                continue;
            };
            let record = match known.get(file) {
                Some(record) if record.size == size && record.modified_ms == modified_ms && sets_present(&store, &record.sets) => {
                    Ok(record.clone())
                }
                _ => build_one(&store, file, version).map(|sets| Record { size, modified_ms, sets }),
            };
            match record {
                Ok(record) => {
                    records.lock().unwrap_or_else(PoisonError::into_inner).insert(file.clone(), record);
                }
                Err(error) => failed.lock().unwrap_or_else(PoisonError::into_inner).push((file.clone(), format!("{error:#}"))),
            }
            progress(done.fetch_add(1, Ordering::Relaxed) + 1, total);
        }
    };
    std::thread::scope(|scope| {
        for _ in 0..THREADS.min(total.max(1)) {
            scope.spawn(work);
        }
    });
    let records = records.into_inner().unwrap_or_else(PoisonError::into_inner);
    let mut merged = known.clone();
    for (file, record) in &records {
        merged.insert(file.clone(), record.clone());
    }
    if merged != known {
        write_manifest(&manifest_path, &merged)?;
    }
    let sources: BTreeMap<&PathBuf, Source> = files.iter().map(|(file, source, _)| (file, *source)).collect();
    let mut sets = Vec::new();
    let mut ids = HashSet::new();
    for (file, record) in &records {
        for (id, name, functions) in &record.sets {
            if *functions > 0 && ids.insert(id.clone()) {
                sets.push(BuiltSet { id: id.clone(), name: name.clone(), functions: *functions, source: sources[file] });
            }
        }
    }
    Ok(Built { sets, files: records.len(), failed: failed.into_inner().unwrap_or_else(PoisonError::into_inner) })
}

/// Build and save the sets of one library; an import library gives none.
fn build_one(store: &Path, file: &Path, version: &str) -> Result<Vec<(String, String, usize)>> {
    let options = BuildOptions { name: None, version: Some(version.to_owned()), generator: zword::libsig::generator() };
    let (built, _) = generate::build_file(file, &options)?;
    let mut out = Vec::new();
    for set in built.into_iter().filter(|set| !set.signatures.is_empty()) {
        let (id, _) = stored::save_set(store, &set)?;
        out.push((id, set.header.name.clone(), set.signatures.len()));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_libraries_leave_out_debug_builds_and_variants() {
        let stems: HashSet<String> = [
            "libcmt",
            "libcmtd",
            "libcpmt",
            "libcpmtd0",
            "msvcrt",
            "msvcrtd",
            "ucrt",
            "ucrtd",
            "delayimp",
            "ucrt.osmode",
            "clang_rt.builtins-x86_64",
            "d",
        ]
        .iter()
        .map(|stem| (*stem).to_owned())
        .collect();
        let kept: Vec<&str> = {
            let mut kept: Vec<&str> = stems.iter().map(String::as_str).filter(|stem| release_library(stem, &stems)).collect();
            kept.sort();
            kept
        };
        assert_eq!(kept, ["d", "delayimp", "libcmt", "libcpmt", "msvcrt", "ucrt"]);
    }

    #[test]
    fn visual_studio_folders_name_their_release() {
        assert_eq!(visual_studio_label("2022").as_deref(), Some("Visual Studio 2022"));
        assert_eq!(visual_studio_label("17").as_deref(), Some("Visual Studio 2022"));
        assert_eq!(visual_studio_label("18").as_deref(), Some("Visual Studio 2026"));
        assert_eq!(visual_studio_label("Installer"), None);
        assert_eq!(visual_studio_label("Shared"), None);
    }

    #[test]
    fn the_newest_version_folder_wins_by_number() {
        let scratch = std::env::temp_dir().join(format!("dove-libsets-newest-{}", std::process::id()));
        for version in ["14.9.1", "14.51.36231", "14.44.35207", "notes"] {
            fs::create_dir_all(scratch.join(version)).unwrap();
        }
        assert_eq!(newest(&scratch), Some(scratch.join("14.51.36231")));
        let _ = fs::remove_dir_all(&scratch);
    }

    #[test]
    fn the_manifest_reads_back_what_it_wrote() {
        let scratch = std::env::temp_dir().join(format!("dove-libsets-manifest-{}", std::process::id()));
        fs::create_dir_all(&scratch).unwrap();
        let path = scratch.join(MANIFEST);
        let mut records = BTreeMap::new();
        records.insert(
            PathBuf::from("C:/vs/lib/x64/msvcrt.lib"),
            Record { size: 10, modified_ms: 20, sets: vec![("ab12".into(), "msvcrt".into(), 1175)] },
        );
        records.insert(PathBuf::from("C:/sdk/um/x64/kernel32.lib"), Record { size: 30, modified_ms: 40, sets: Vec::new() });
        write_manifest(&path, &records).unwrap();
        assert_eq!(read_manifest(&path), records);
        fs::write(&path, r#"{"version": 99, "files": []}"#).unwrap();
        assert!(read_manifest(&path).is_empty(), "another version is rebuilt");
        let _ = fs::remove_dir_all(&scratch);
    }
}
