//! A native binary: its format and architecture, its functions (from the
//! symbol table, exports and the PDB), and its source lines (DWARF in the
//! binary or a macOS `.dSYM` bundle, or the PDB next to a Windows binary).

use std::{
    borrow::Cow,
    collections::HashMap,
    ops::Range,
    path::{Component, Path, PathBuf},
    time::SystemTime,
};

use object::{Object as _, ObjectSection as _, ObjectSymbol as _, SymbolKind};

use crate::{
    Arch,
    process::{self, Cancel},
    tools::{self, Tool},
};

/// A binary's container format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Pe,
    Elf,
    MachO,
    /// A relocatable object file (a comparison build's `.o`/`.obj`).
    Object,
    Other,
}

/// Where a binary's source lines come from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DebugInfo {
    /// DWARF in this file (the binary, or its `.dSYM` companion).
    Dwarf(PathBuf),
    /// The PDB a Windows binary names.
    Pdb(PathBuf),
    None,
}

/// A function in a binary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Function {
    /// As people read it ("render::Queue::submit(render::Cmd)", without the
    /// Rust hash).
    pub name: String,
    /// The symbol's mangled name, when it came from a symbol table.
    pub symbol: Option<String>,
    pub addr: u64,
    pub size: u64,
}

impl Function {
    pub fn range(&self) -> Range<u64> {
        self.addr..self.addr + self.size
    }
}

/// A native binary, read once.
#[derive(Clone, Debug)]
pub struct Binary {
    pub path: PathBuf,
    pub modified: Option<SystemTime>,
    pub format: Format,
    pub arch: Arch,
    /// What relative addresses (the profiler's) are relative to.
    pub image_base: u64,
    /// Sorted by address, without overlaps.
    pub functions: Vec<Function>,
    pub debug: DebugInfo,
    /// Built for Windows (PE, or COFF objects): the calling convention.
    pub windows: bool,
}

/// Source lines for an address range.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LineMap {
    pub files: Vec<PathBuf>,
    /// (address, file index or `u32::MAX` for no line, line), sorted.
    rows: Vec<(u64, u32, u32)>,
}

impl LineMap {
    /// The file index and line of the code at `addr`.
    pub fn at(&self, addr: u64) -> Option<(u32, u32)> {
        let ix = self.rows.partition_point(|row| row.0 <= addr);
        let (_, file, line) = *self.rows.get(ix.checked_sub(1)?)?;
        (file != u32::MAX && line > 0).then_some((file, line))
    }

    pub fn is_empty(&self) -> bool {
        self.rows.iter().all(|row| row.1 == u32::MAX)
    }

    fn file_index(&mut self, path: PathBuf) -> u32 {
        // Debug info mixes separators ("C:/proj\src/a.cpp"): use the platform's.
        let path = if cfg!(windows) {
            PathBuf::from(path.to_string_lossy().replace('/', "\\"))
        } else {
            path
        };
        match self.files.iter().position(|file| *file == path) {
            Some(ix) => ix as u32,
            None => {
                self.files.push(path);
                (self.files.len() - 1) as u32
            }
        }
    }

    fn finish(&mut self) {
        self.rows.sort_by_key(|row| row.0);
    }

    #[cfg(test)]
    pub(crate) fn from_rows(files: Vec<PathBuf>, rows: Vec<(u64, u32, u32)>) -> Self {
        let mut map = Self { files, rows };
        map.finish();
        map
    }
}

fn arch_of(arch: object::Architecture) -> Arch {
    use object::Architecture as A;
    match arch {
        A::X86_64 | A::X86_64_X32 => Arch::X86_64,
        A::I386 => Arch::X86,
        A::Aarch64 | A::Aarch64_Ilp32 => Arch::Aarch64,
        A::Arm => Arch::Arm,
        A::Riscv64 | A::Riscv32 => Arch::RiscV,
        _ => Arch::Other,
    }
}

impl Binary {
    /// Read `path`'s format, functions and where its lines are. Runs
    /// llvm-cxxfilt to demangle symbol names when it is installed.
    pub fn open(path: &Path) -> Result<Binary, String> {
        let data = std::fs::read(path).map_err(|err| format!("Could not read {}: {err}", path.display()))?;
        let file = object::File::parse(&*data)
            .map_err(|err| format!("{} is not a native binary: {err}", path.display()))?;
        let arch = arch_of(file.architecture());
        let format = match file.format() {
            object::BinaryFormat::Pe => Format::Pe,
            object::BinaryFormat::Elf if file.kind() == object::ObjectKind::Relocatable => Format::Object,
            object::BinaryFormat::Elf => Format::Elf,
            object::BinaryFormat::MachO if file.kind() == object::ObjectKind::Relocatable => Format::Object,
            object::BinaryFormat::MachO => Format::MachO,
            object::BinaryFormat::Coff => Format::Object,
            _ => Format::Other,
        };
        let windows = matches!(file.format(), object::BinaryFormat::Pe | object::BinaryFormat::Coff);
        let image_base = file.relative_address_base();
        let mut functions = symbol_functions(&file);
        let pdb = match file.pdb_info() {
            Ok(Some(info)) => find_pdb(path, &String::from_utf8_lossy(info.path())),
            _ => None,
        };
        let has_dwarf = file
            .section_by_name(".debug_line")
            .is_some_and(|section| section.size() > 0);
        let debug = if has_dwarf {
            DebugInfo::Dwarf(path.to_path_buf())
        } else if let Some(pdb) = pdb {
            DebugInfo::Pdb(pdb)
        } else if let Some(dsym) = dsym_for(path) {
            DebugInfo::Dwarf(dsym)
        } else {
            DebugInfo::None
        };
        demangle(&mut functions, format == Format::MachO);
        if let DebugInfo::Pdb(pdb) = &debug
            && let Ok(procedures) = pdb_procedures(pdb, image_base)
        {
            merge_functions(&mut functions, procedures);
        }
        let text_end = text_ends(&file);
        finish_functions(&mut functions, &text_end);
        Ok(Binary {
            path: path.to_path_buf(),
            modified: std::fs::metadata(path).and_then(|meta| meta.modified()).ok(),
            format,
            arch,
            image_base,
            functions,
            debug,
            windows,
        })
    }

    /// The function `addr` is in.
    pub fn function_at(&self, addr: u64) -> Option<usize> {
        let ix = self.functions.partition_point(|function| function.addr <= addr).checked_sub(1)?;
        self.functions[ix].range().contains(&addr).then_some(ix)
    }

    /// The source lines of `range`.
    pub fn lines(&self, range: Range<u64>) -> LineMap {
        let result = match &self.debug {
            DebugInfo::Dwarf(path) => dwarf_lines(path, LineQuery::Range(range)),
            DebugInfo::Pdb(path) => pdb_lines(path, self.image_base, LineQuery::Range(range)),
            DebugInfo::None => Ok(LineMap::default()),
        };
        result.unwrap_or_else(|err| {
            log_debug(&err);
            LineMap::default()
        })
    }

    /// The function whose code is `line` of `file` (1-based): of the
    /// functions with code from that file, the one whose lines span `line`
    /// most tightly, else the nearest.
    pub fn function_for_line(&self, file: &Path, line: u32) -> Option<usize> {
        let query = LineQuery::File(normalize(file));
        let map = match &self.debug {
            DebugInfo::Dwarf(path) => dwarf_lines(path, query).ok()?,
            DebugInfo::Pdb(path) => pdb_lines(path, self.image_base, query).ok()?,
            DebugInfo::None => return None,
        };
        pick_function(&map, |addr| self.function_at(addr), line)
    }

    /// Whether the binary changed on disk since it was read.
    pub fn is_stale(&self) -> bool {
        std::fs::metadata(&self.path).and_then(|meta| meta.modified()).ok() != self.modified
    }
}

fn log_debug(err: &str) {
    if std::env::var_os("DOVE_DISASM_DEBUG").is_some() {
        eprintln!("dove-disasm: {err}");
    }
}

/// Of the functions with rows in `map`, the one whose lines span `line`
/// most tightly, else the one with a line nearest to it.
fn pick_function(map: &LineMap, function_at: impl Fn(u64) -> Option<usize>, line: u32) -> Option<usize> {
    let mut spans: HashMap<usize, (u32, u32)> = HashMap::new();
    for &(addr, file, row_line) in &map.rows {
        if file == u32::MAX || row_line == 0 {
            continue;
        }
        let Some(function) = function_at(addr) else {
            continue;
        };
        let span = spans.entry(function).or_insert((row_line, row_line));
        span.0 = span.0.min(row_line);
        span.1 = span.1.max(row_line);
    }
    let containing = spans
        .iter()
        .filter(|(_, (first, last))| (*first..=*last).contains(&line))
        .min_by_key(|(function, (first, last))| (last - first, **function))
        .map(|(function, _)| *function);
    containing.or_else(|| {
        spans
            .iter()
            .min_by_key(|(function, (first, last))| {
                let distance = if line < *first { first - line } else { line.saturating_sub(*last) };
                (distance, **function)
            })
            .map(|(function, _)| *function)
    })
}

/// Functions from the symbol table (the dynamic symbols when it was
/// stripped), sizes still unknown where the format has none.
fn symbol_functions(file: &object::File) -> Vec<Function> {
    let function_of = |symbol: object::Symbol| -> Option<Function> {
        if symbol.kind() != SymbolKind::Text || symbol.is_undefined() || symbol.address() == 0 {
            return None;
        }
        let name = symbol.name().ok().filter(|name| !name.is_empty())?;
        Some(Function {
            name: name.to_owned(),
            symbol: Some(name.to_owned()),
            addr: symbol.address(),
            size: symbol.size(),
        })
    };
    let mut functions: Vec<Function> = file.symbols().filter_map(function_of).collect();
    if functions.is_empty() {
        functions = file.dynamic_symbols().filter_map(function_of).collect();
    }
    if functions.is_empty()
        && let Ok(exports) = file.exports()
    {
        for export in exports {
            let name = String::from_utf8_lossy(export.name()).into_owned();
            functions.push(Function {
                name: name.clone(),
                symbol: Some(name),
                addr: export.address(),
                size: 0,
            });
        }
    }
    functions
}

/// Where each executable section ends, to bound the last function in it.
fn text_ends(file: &object::File) -> Vec<Range<u64>> {
    file.sections()
        .filter(|section| section.kind() == object::SectionKind::Text)
        .map(|section| section.address()..section.address() + section.size())
        .collect()
}

/// Sort, drop aliases (the first name at an address stays) and give each
/// function without a size the room up to the next one (or its section's end).
fn finish_functions(functions: &mut Vec<Function>, sections: &[Range<u64>]) {
    functions.sort_by(|a, b| a.addr.cmp(&b.addr).then(b.size.cmp(&a.size)));
    functions.dedup_by_key(|function| function.addr);
    let starts: Vec<u64> = functions.iter().map(|function| function.addr).collect();
    for (ix, function) in functions.iter_mut().enumerate() {
        let next = starts.get(ix + 1).copied();
        let section_end = sections
            .iter()
            .find(|section| section.contains(&function.addr))
            .map(|section| section.end);
        let limit = match (next, section_end) {
            (Some(next), Some(end)) => next.min(end),
            (Some(next), None) => next,
            (None, Some(end)) => end,
            (None, None) => function.addr + function.size.max(1),
        };
        if function.size == 0 || function.addr + function.size > limit {
            function.size = limit.saturating_sub(function.addr).max(1);
        }
    }
}

/// Add the PDB's procedures: their names (already readable) replace the
/// symbol table's at the same address, keeping the mangled symbol.
fn merge_functions(functions: &mut Vec<Function>, procedures: Vec<Function>) {
    let mut by_addr: HashMap<u64, usize> = functions
        .iter()
        .enumerate()
        .map(|(ix, function)| (function.addr, ix))
        .collect();
    for procedure in procedures {
        match by_addr.get(&procedure.addr) {
            Some(&ix) => {
                let function = &mut functions[ix];
                function.name = procedure.name;
                if procedure.size > 0 {
                    function.size = procedure.size;
                }
            }
            None => {
                by_addr.insert(procedure.addr, functions.len());
                functions.push(procedure);
            }
        }
    }
}

/// Demangle the symbol names in one llvm-cxxfilt run (C++, Rust, Swift and
/// MSVC names); Rust's trailing `::h0123456789abcdef` hash is dropped.
fn demangle(functions: &mut [Function], strip_underscore: bool) {
    if functions.is_empty() {
        return;
    }
    let names: Vec<&str> = functions
        .iter()
        .map(|function| {
            let name = function.name.as_str();
            if strip_underscore { name.strip_prefix('_').unwrap_or(name) } else { name }
        })
        .collect();
    let demangled: Vec<String> = match tools::find(Tool::Cxxfilt) {
        Some(cxxfilt) => {
            let input = names.join("\n").into_bytes();
            match process::run(&mut process::hidden(cxxfilt), Some(input), &Cancel::new()) {
                Ok(output) if output.success => output.stdout.lines().map(str::to_owned).collect(),
                _ => names.iter().map(|name| (*name).to_owned()).collect(),
            }
        }
        None => names.iter().map(|name| (*name).to_owned()).collect(),
    };
    if demangled.len() != functions.len() {
        return;
    }
    for (function, name) in functions.iter_mut().zip(demangled) {
        function.name = strip_rust_hash(&name).to_owned();
    }
}

/// `disasm_rust::total_weight::h1a2b3c4d5e6f7a8b` without the hash.
pub fn strip_rust_hash(name: &str) -> &str {
    match name.rsplit_once("::h") {
        Some((head, hash)) if hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()) => head,
        _ => name,
    }
}

/// The PDB a binary names: at that path if it exists (a local build), else
/// beside the binary.
fn find_pdb(binary: &Path, named: &str) -> Option<PathBuf> {
    let named = PathBuf::from(named);
    if named.is_file() {
        return Some(named);
    }
    let file_name = named
        .file_name()
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(binary.file_stem()?).with_extension("pdb")))?;
    let beside = binary.parent()?.join(file_name);
    beside.is_file().then_some(beside)
}

/// `<binary>.dSYM/Contents/Resources/DWARF/<name>`, for macOS binaries.
fn dsym_for(binary: &Path) -> Option<PathBuf> {
    let name = binary.file_name()?;
    let mut bundle = binary.as_os_str().to_owned();
    bundle.push(".dSYM");
    let dwarf = PathBuf::from(bundle).join("Contents").join("Resources").join("DWARF").join(name);
    dwarf.is_file().then_some(dwarf)
}

/// A path compared the way the file system does: separators unified,
/// `.`/`..` folded and, on Windows, case folded.
pub fn normalize(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    let text = text.strip_prefix("//?/").unwrap_or(&text).to_owned();
    let mut parts: Vec<String> = Vec::new();
    for component in Path::new(&text).components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if parts.last().is_some_and(|last| last != "..") {
                    parts.pop();
                } else {
                    parts.push("..".into());
                }
            }
            Component::RootDir => parts.push(String::new()),
            other => parts.push(other.as_os_str().to_string_lossy().into_owned()),
        }
    }
    let joined = parts.join("/");
    let joined = if joined.is_empty() && text.starts_with('/') { "/".to_owned() } else { joined };
    let joined = joined.replace("//", "/");
    if cfg!(windows) { joined.to_lowercase() } else { joined }
}

/// Whether a debug-info path (perhaps relative) names `wanted` (normalized).
fn same_file(candidate: &str, wanted: &str) -> bool {
    if candidate == wanted {
        return true;
    }
    // A relative path without its compilation directory: match the tail.
    !candidate.starts_with('/') && !candidate.contains(':') && wanted.ends_with(&format!("/{candidate}"))
}

enum LineQuery {
    Range(Range<u64>),
    /// Every row of a file (normalized path).
    File(String),
}

type Sections<'data> = gimli::DwarfSections<Cow<'data, [u8]>>;

fn dwarf_lines(path: &Path, query: LineQuery) -> Result<LineMap, String> {
    let data = std::fs::read(path).map_err(|err| err.to_string())?;
    let file = object::File::parse(&*data).map_err(|err| err.to_string())?;
    let endian = if file.is_little_endian() {
        gimli::RunTimeEndian::Little
    } else {
        gimli::RunTimeEndian::Big
    };
    let sections: Sections = gimli::DwarfSections::load(|id| -> Result<Cow<[u8]>, gimli::Error> {
        Ok(match file.section_by_name(id.name()) {
            Some(section) => section.uncompressed_data().unwrap_or(Cow::Borrowed(&[][..])),
            None => Cow::Borrowed(&[][..]),
        })
    })
    .map_err(|err| err.to_string())?;
    let dwarf = sections.borrow(|section| gimli::EndianSlice::new(section, endian));
    let mut map = LineMap::default();
    let mut units = dwarf.units();
    while let Some(header) = units.next().map_err(|err| err.to_string())? {
        let Ok(unit) = dwarf.unit(header) else {
            continue;
        };
        if let LineQuery::Range(range) = &query
            && !unit_overlaps(&dwarf, &unit, range)
        {
            continue;
        }
        let Some(program) = unit.line_program.clone() else {
            continue;
        };
        // Our index for each of the program's files: `None` not yet seen,
        // `Some(None)` not wanted.
        let mut file_ids: HashMap<u64, Option<u32>> = HashMap::new();
        if let LineQuery::File(wanted) = &query {
            // Skip programs that don't name the file at all.
            let header = program.header();
            let mentions = header.file_names().iter().any(|entry| {
                file_entry_path(&dwarf, &unit, header, entry).is_some_and(|path| same_file(&normalize(&path), wanted))
            });
            if !mentions {
                continue;
            }
        }
        let mut rows = program.rows();
        let mut before: Option<(u32, u32)> = None;
        let mut pushed_start = false;
        while let Ok(Some((header, row))) = rows.next_row() {
            let addr = row.address();
            if row.end_sequence() {
                if let LineQuery::Range(range) = &query {
                    if !pushed_start && addr > range.start && let Some((file, line)) = before {
                        map.rows.push((range.start, file, line));
                    }
                    if range.contains(&addr) {
                        map.rows.push((addr, u32::MAX, 0));
                    }
                }
                before = None;
                pushed_start = false;
                continue;
            }
            let index = row.file_index();
            let file = match file_ids.get(&index) {
                Some(id) => *id,
                None => {
                    let path = header
                        .file(index)
                        .and_then(|entry| file_entry_path(&dwarf, &unit, header, entry));
                    let id = match (path, &query) {
                        (Some(path), LineQuery::File(wanted)) => {
                            same_file(&normalize(&path), wanted).then(|| map.file_index(path))
                        }
                        (Some(path), LineQuery::Range(_)) => Some(map.file_index(path)),
                        (None, _) => None,
                    };
                    file_ids.insert(index, id);
                    id
                }
            };
            let line = row.line().map_or(0, |line| line.get() as u32);
            match &query {
                LineQuery::Range(range) => {
                    let entry = (file.unwrap_or(u32::MAX), line);
                    if addr < range.start {
                        before = Some(entry);
                    } else if addr < range.end {
                        if !pushed_start {
                            if addr > range.start && let Some((file, line)) = before {
                                map.rows.push((range.start, file, line));
                            }
                            pushed_start = true;
                        }
                        map.rows.push((addr, entry.0, entry.1));
                    }
                }
                LineQuery::File(_) => {
                    if let Some(file) = file
                        && line > 0
                    {
                        map.rows.push((addr, file, line));
                    }
                }
            }
        }
    }
    map.finish();
    Ok(map)
}

type Reader<'a> = gimli::EndianSlice<'a, gimli::RunTimeEndian>;

/// Whether `unit`'s code overlaps `range` (true when it doesn't say).
fn unit_overlaps(dwarf: &gimli::Dwarf<Reader>, unit: &gimli::Unit<Reader>, range: &Range<u64>) -> bool {
    let Ok(mut ranges) = dwarf.unit_ranges(unit) else {
        return true;
    };
    let mut any = false;
    while let Ok(Some(unit_range)) = ranges.next() {
        any = true;
        if unit_range.begin < range.end && range.start < unit_range.end {
            return true;
        }
    }
    !any
}

fn file_entry_path(
    dwarf: &gimli::Dwarf<Reader>,
    unit: &gimli::Unit<Reader>,
    header: &gimli::LineProgramHeader<Reader>,
    entry: &gimli::FileEntry<Reader>,
) -> Option<PathBuf> {
    let name = dwarf.attr_string(unit, entry.path_name()).ok()?;
    let name = PathBuf::from(name.to_string_lossy().into_owned());
    if name.is_absolute() || looks_absolute(&name) {
        return Some(name);
    }
    let mut path = PathBuf::new();
    if let Some(dir) = entry.directory(header)
        && let Ok(dir) = dwarf.attr_string(unit, dir)
    {
        path.push(dir.to_string_lossy().into_owned());
    }
    if !(path.is_absolute() || looks_absolute(&path))
        && let Some(comp_dir) = &unit.comp_dir
    {
        path = PathBuf::from(comp_dir.to_string_lossy().into_owned()).join(path);
    }
    Some(path.join(name))
}

/// `C:/x` or `/x` whichever platform built it (DWARF from a Linux build
/// read on Windows keeps its `/` paths).
fn looks_absolute(path: &Path) -> bool {
    let text = path.to_string_lossy();
    text.starts_with('/') || text.as_bytes().get(1) == Some(&b':')
}

fn pdb_procedures(path: &Path, image_base: u64) -> Result<Vec<Function>, String> {
    use pdb::FallibleIterator as _;
    let file = std::fs::File::open(path).map_err(|err| err.to_string())?;
    let mut pdb = pdb::PDB::open(file).map_err(|err| err.to_string())?;
    let address_map = pdb.address_map().map_err(|err| err.to_string())?;
    let mut procedures = Vec::new();
    let dbi = pdb.debug_information().map_err(|err| err.to_string())?;
    let mut modules = dbi.modules().map_err(|err| err.to_string())?;
    while let Ok(Some(module)) = modules.next() {
        let Ok(Some(info)) = pdb.module_info(&module) else {
            continue;
        };
        let Ok(mut symbols) = info.symbols() else {
            continue;
        };
        while let Ok(Some(symbol)) = symbols.next() {
            if let Ok(pdb::SymbolData::Procedure(procedure)) = symbol.parse()
                && let Some(rva) = procedure.offset.to_rva(&address_map)
            {
                procedures.push(Function {
                    name: procedure.name.to_string().into_owned(),
                    symbol: None,
                    addr: image_base + u64::from(rva.0),
                    size: u64::from(procedure.len),
                });
            }
        }
    }
    // Public symbols cover code without module debug info (libraries).
    if let Ok(globals) = pdb.global_symbols() {
        let mut iter = globals.iter();
        while let Ok(Some(symbol)) = iter.next() {
            if let Ok(pdb::SymbolData::Public(public)) = symbol.parse()
                && public.function
                && let Some(rva) = public.offset.to_rva(&address_map)
            {
                let addr = image_base + u64::from(rva.0);
                if !procedures.iter().any(|procedure| procedure.addr == addr) {
                    let mangled = public.name.to_string().into_owned();
                    procedures.push(Function {
                        name: mangled.clone(),
                        symbol: Some(mangled),
                        addr,
                        size: 0,
                    });
                }
            }
        }
    }
    let mut publics: Vec<&mut Function> = procedures.iter_mut().filter(|function| function.symbol.is_some()).collect();
    if !publics.is_empty() {
        let mut names: Vec<Function> = publics.iter().map(|function| (**function).clone()).collect();
        demangle(&mut names, false);
        for (function, named) in publics.iter_mut().zip(names) {
            function.name = named.name;
        }
    }
    Ok(procedures)
}

fn pdb_lines(path: &Path, image_base: u64, query: LineQuery) -> Result<LineMap, String> {
    use pdb::FallibleIterator as _;
    let file = std::fs::File::open(path).map_err(|err| err.to_string())?;
    let mut pdb = pdb::PDB::open(file).map_err(|err| err.to_string())?;
    let address_map = pdb.address_map().map_err(|err| err.to_string())?;
    let strings = pdb.string_table().map_err(|err| err.to_string())?;
    let dbi = pdb.debug_information().map_err(|err| err.to_string())?;
    let mut modules = dbi.modules().map_err(|err| err.to_string())?;
    let mut map = LineMap::default();
    while let Ok(Some(module)) = modules.next() {
        let Ok(Some(info)) = pdb.module_info(&module) else {
            continue;
        };
        let Ok(program) = info.line_program() else {
            continue;
        };
        let mut file_ids: HashMap<u32, Option<u32>> = HashMap::new();
        if let LineQuery::File(wanted) = &query {
            let mut files = program.files();
            let mut mentions = false;
            while let Ok(Some(entry)) = files.next() {
                if let Ok(name) = entry.name.to_string_lossy(&strings)
                    && same_file(&normalize(Path::new(name.as_ref())), wanted)
                {
                    mentions = true;
                    break;
                }
            }
            if !mentions {
                continue;
            }
        }
        let mut lines = program.lines();
        while let Ok(Some(line)) = lines.next() {
            let Some(rva) = line.offset.to_rva(&address_map) else {
                continue;
            };
            let addr = image_base + u64::from(rva.0);
            if let LineQuery::Range(range) = &query {
                let end = addr + u64::from(line.length.unwrap_or(1));
                if end <= range.start || addr >= range.end {
                    continue;
                }
            }
            let key = line.file_index.0;
            let file = match file_ids.get(&key) {
                Some(id) => *id,
                None => {
                    let name = program
                        .get_file_info(line.file_index)
                        .ok()
                        .and_then(|info| info.name.to_string_lossy(&strings).ok().map(|name| name.into_owned()));
                    let id = match (name, &query) {
                        (Some(name), LineQuery::File(wanted)) => {
                            same_file(&normalize(Path::new(&name)), wanted).then(|| map.file_index(PathBuf::from(name)))
                        }
                        (Some(name), LineQuery::Range(_)) => Some(map.file_index(PathBuf::from(name))),
                        (None, _) => None,
                    };
                    file_ids.insert(key, id);
                    id
                }
            };
            let Some(file) = file else {
                continue;
            };
            // Hidden lines (0xfeefee) are compiler-generated.
            let number = if line.line_start >= 0xf00000 { 0 } else { line.line_start };
            match &query {
                LineQuery::Range(range) => map.rows.push((addr.max(range.start), file, number)),
                LineQuery::File(_) if number > 0 => map.rows.push((addr, file, number)),
                LineQuery::File(_) => {}
            }
        }
    }
    map.finish();
    Ok(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_lookup_takes_the_row_at_or_before() {
        let map = LineMap::from_rows(
            vec![PathBuf::from("/src/a.c")],
            vec![(0x10, 0, 3), (0x18, 0, 4), (0x20, u32::MAX, 0), (0x30, 0, 9)],
        );
        assert_eq!(map.at(0x0f), None);
        assert_eq!(map.at(0x10), Some((0, 3)));
        assert_eq!(map.at(0x1f), Some((0, 4)));
        assert_eq!(map.at(0x25), None);
        assert_eq!(map.at(0x31), Some((0, 9)));
    }

    #[test]
    fn picks_the_tightest_function_around_a_line() {
        // Function 0 spans lines 1..=40 (it inlines from far away), function
        // 1 spans 10..=15.
        let map = LineMap::from_rows(
            vec![PathBuf::from("/src/a.c")],
            vec![(0x100, 0, 1), (0x110, 0, 40), (0x200, 0, 10), (0x210, 0, 15)],
        );
        let function_at = |addr: u64| Some(if addr < 0x200 { 0 } else { 1 });
        assert_eq!(pick_function(&map, function_at, 12), Some(1));
        assert_eq!(pick_function(&map, function_at, 30), Some(0));
        // Below every function: the nearest.
        assert_eq!(pick_function(&map, function_at, 45), Some(0));
    }

    #[test]
    fn paths_compare_like_the_file_system() {
        assert_eq!(normalize(Path::new("/a/b/../c/./d.c")), normalize(Path::new("/a/c/d.c")));
        assert!(same_file("src/d.c", &normalize(Path::new("/home/me/proj/src/d.c"))));
        assert!(!same_file("/other/src/d.c", &normalize(Path::new("/home/me/proj/src/d.c"))));
        if cfg!(windows) {
            assert_eq!(normalize(Path::new(r"C:\Src\A.cpp")), normalize(Path::new("c:/src/a.cpp")));
        }
    }

    #[test]
    fn functions_get_sizes_from_their_neighbours() {
        let mut functions = vec![
            Function { name: "b".into(), symbol: None, addr: 0x20, size: 0 },
            Function { name: "a".into(), symbol: None, addr: 0x10, size: 0 },
            Function { name: "a_alias".into(), symbol: None, addr: 0x10, size: 0 },
        ];
        finish_functions(&mut functions, std::slice::from_ref(&(0x0..0x40)));
        assert_eq!(functions.len(), 2);
        assert_eq!((functions[0].addr, functions[0].size), (0x10, 0x10));
        assert_eq!((functions[1].addr, functions[1].size), (0x20, 0x20));
        assert_eq!(strip_rust_hash("app::main::h0123456789abcdef"), "app::main");
        assert_eq!(strip_rust_hash("app::hash"), "app::hash");
    }
}
