//! Reading a directory: its entries and theirs (two levels), folders first.
//! Version-control, dependency, build-output and cache folders are one line
//! with their entry count; gitignored entries are left out unless asked.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

use super::Request;
use crate::tools::{ToolOutput, numbered::thousands, util};

/// Rows one listing shows: the same order as a page of a file, and a folder
/// with more direct entries than this wants a narrower path or glob.
const MAX_ROWS: usize = 400;
/// Entries counted in a summarised folder before saying "at least": counting
/// a huge `node_modules` must not stall the read.
const MAX_COUNTED: usize = 100_000;

/// Folders shown as one line, and what they hold.
const SUMMARISED: &[(&str, &str)] = &[
    (".git", "version control"),
    (".hg", "version control"),
    (".svn", "version control"),
    (".jj", "version control"),
    ("node_modules", "dependencies"),
    ("bower_components", "dependencies"),
    ("vendor", "dependencies"),
    (".venv", "dependencies"),
    ("venv", "dependencies"),
    ("Pods", "dependencies"),
    ("target", "build output"),
    ("dist", "build output"),
    ("build", "build output"),
    ("out", "build output"),
    ("obj", "build output"),
    (".next", "build output"),
    (".nuxt", "build output"),
    (".turbo", "cache"),
    (".cache", "cache"),
    (".gradle", "cache"),
    ("__pycache__", "cache"),
    (".pytest_cache", "cache"),
    (".mypy_cache", "cache"),
    ("coverage", "test coverage"),
];

/// What a dependency, build-output, cache or version-control folder holds;
/// `None` for any other.
pub(crate) fn summarised(name: &str) -> Option<&'static str> {
    SUMMARISED.iter().find(|(folder, _)| *folder == name).map(|(_, what)| *what)
}

struct Entry {
    name: String,
    path: PathBuf,
    dir: bool,
    size: u64,
}

fn entries(dir: &Path) -> Vec<Entry> {
    let Ok(read) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<Entry> = read
        .flatten()
        .map(|entry| {
            let path = entry.path();
            let meta = std::fs::metadata(&path).ok();
            Entry {
                name: entry.file_name().to_string_lossy().into_owned(),
                dir: meta.as_ref().is_some_and(|meta| meta.is_dir()),
                size: meta.map_or(0, |meta| meta.len()),
                path,
            }
        })
        .collect();
    out.sort_by(|a, b| b.dir.cmp(&a.dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    out
}

fn count_entries(dir: &Path) -> String {
    let count = std::fs::read_dir(dir).map_or(0, |read| read.take(MAX_COUNTED + 1).count());
    let word = if count == 1 { "entry" } else { "entries" };
    if count > MAX_COUNTED { format!("over {} entries", thousands(MAX_COUNTED)) } else { format!("{} {word}", thousands(count)) }
}

/// The paths two levels down that no ignore file excludes.
fn not_ignored(root: &Path) -> HashSet<PathBuf> {
    let walk = ignore::WalkBuilder::new(root)
        .max_depth(Some(2))
        .hidden(false)
        .parents(true)
        .require_git(false)
        .filter_entry(|entry| entry.depth() == 0 || entry.file_name().to_str().is_none_or(|name| summarised(name).is_none()))
        .build();
    walk.flatten().map(|entry| entry.into_path()).collect()
}

pub(super) fn list(abs: &Path, display: &str, request: &Request) -> ToolOutput {
    let kept = (!request.hidden).then(|| not_ignored(abs));
    let shown = |entry: &Entry| kept.as_ref().is_none_or(|kept| kept.contains(&entry.path));
    let mut rows: Vec<String> = Vec::new();
    let (mut folders, mut files, mut hidden, mut more) = (0usize, 0usize, 0usize, 0usize);
    let mut add = |rows: &mut Vec<String>, row: String| {
        if rows.len() < MAX_ROWS {
            rows.push(row);
        } else {
            more += 1;
        }
    };
    for entry in entries(abs) {
        if entry.dir
            && let Some(what) = summarised(&entry.name)
        {
            folders += 1;
            add(&mut rows, format!("  {}/  {what}, {}, not listed", entry.name, count_entries(&entry.path)));
            continue;
        }
        if !shown(&entry) {
            hidden += 1;
            continue;
        }
        if !entry.dir {
            files += 1;
            add(&mut rows, format!("  {}  {}", entry.name, util::format_bytes(entry.size as usize)));
            continue;
        }
        folders += 1;
        let children = entries(&entry.path);
        if children.is_empty() {
            add(&mut rows, format!("  {}/  empty", entry.name));
            continue;
        }
        add(&mut rows, format!("  {}/", entry.name));
        for child in children {
            if child.dir
                && let Some(what) = summarised(&child.name)
            {
                folders += 1;
                add(&mut rows, format!("    {}/  {what}, {}, not listed", child.name, count_entries(&child.path)));
            } else if !shown(&child) {
                hidden += 1;
            } else if child.dir {
                folders += 1;
                add(&mut rows, format!("    {}/  {}", child.name, count_entries(&child.path)));
            } else {
                files += 1;
                add(&mut rows, format!("    {}  {}", child.name, util::format_bytes(child.size as usize)));
            }
        }
    }
    let name = if display.ends_with('/') { display.to_owned() } else { format!("{display}/") };
    let mut footer = vec![format!(
        "{} {}, {} {}",
        thousands(folders),
        if folders == 1 { "folder" } else { "folders" },
        thousands(files),
        if files == 1 { "file" } else { "files" }
    )];
    if more > 0 {
        footer.push(format!("{} more rows not shown: read a subfolder", thousands(more)));
    }
    if hidden > 0 {
        footer.push(format!(
            "{} gitignored {} not listed (hidden: true lists them)",
            thousands(hidden),
            if hidden == 1 { "entry" } else { "entries" }
        ));
    }
    let body = if rows.is_empty() { "  (empty)".to_owned() } else { rows.join("\n") };
    util::ok(format!("{name}\n{body}\n{}", footer.join(" · ")))
}
