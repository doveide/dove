//! What `search` and `files` share: the walk over the files a call covers,
//! gitignore-style path patterns, the order results are listed in, the
//! cursor that continues a paged result, and the footer's number style.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU8, Ordering},
    },
    time::{Duration, Instant},
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use dove_llm::{AbortSignal, Json};
use ignore::{
    WalkBuilder, WalkState,
    gitignore::{Gitignore, GitignoreBuilder},
};

use super::{numbered::thousands, util};

// ------------------------------------------------------------- arguments

/// A list argument: an array of strings, or one string (weaker models send
/// a bare string). Blank entries are dropped; `None` when absent or empty.
pub fn list_arg(args: &Json, key: &str) -> Option<Vec<String>> {
    let items: Vec<String> = match args.get(key)? {
        Json::String(one) => vec![one.trim().to_owned()],
        Json::Array(many) => many.iter().filter_map(Json::as_str).map(|item| item.trim().to_owned()).collect(),
        _ => return None,
    };
    let items: Vec<String> = items.into_iter().filter(|item| !item.is_empty()).collect();
    (!items.is_empty()).then_some(items)
}

/// A whole-number argument clamped to `min..=max`; `default` when absent.
pub fn count_arg(args: &Json, key: &str, default: usize, min: usize, max: usize) -> usize {
    util::num_arg(args, key).map_or(default, |n| if n <= 0.0 { 0 } else { n as usize }).clamp(min, max)
}

/// The places a call covers: its `paths` resolved against the working
/// directory (the working directory itself when there are none), split into
/// those that exist and those that don't (as the model wrote them).
pub struct Roots {
    pub found: Vec<PathBuf>,
    pub missing: Vec<String>,
}

pub fn roots(args: &Json, cwd: &Path) -> Roots {
    let Some(paths) = list_arg(args, "paths") else {
        return Roots { found: vec![cwd.to_path_buf()], missing: Vec::new() };
    };
    let mut roots = Roots { found: Vec::new(), missing: Vec::new() };
    for raw in paths {
        let path = util::resolve_path(cwd, &raw);
        if path.exists() {
            if !roots.found.contains(&path) {
                roots.found.push(path);
            }
        } else {
            roots.missing.push(raw);
        }
    }
    roots
}

/// The scope a call covered, for "nothing found" messages.
pub fn describe_scope(args: &Json) -> String {
    match list_arg(args, "paths") {
        Some(paths) => paths.join(", "),
        None => "the project".to_owned(),
    }
}

// ----------------------------------------------------------------- names

/// How a found file is named: `shown` to the model (relative to the
/// project inside it, absolute outside) and `matched` against patterns
/// (project-relative; outside the project, relative to the `paths` entry
/// it was found under, so `*.rs` works there too).
pub struct Names {
    pub shown: String,
    pub matched: String,
}

pub fn names(cwd: &Path, roots: &[PathBuf], path: &Path) -> Names {
    let shown = util::display_path(cwd, path);
    let inside = !Path::new(&shown).is_absolute() && !shown.starts_with("../");
    let matched = if inside {
        shown.clone()
    } else {
        roots
            .iter()
            .filter_map(|root| path.strip_prefix(root).ok())
            .map(util::slash)
            .find(|rest| !rest.is_empty())
            .or_else(|| path.file_name().map(|name| name.to_string_lossy().into_owned()))
            .unwrap_or_else(|| shown.clone())
    };
    Names { shown, matched }
}

/// The order results are listed in: directory by directory, each name
/// compared case-insensitively on Windows (its file system ignores case)
/// and exactly elsewhere. Sort by `(order_key(path), path)`.
pub fn order_key(shown: &str) -> String {
    // `/` becomes the lowest character, so comparing whole strings compares
    // component by component: `a/z` sorts before `a.rs` and `a-b`.
    let folded = dove_os::paths::fold_case(shown);
    folded.replace('/', "\0")
}

// -------------------------------------------------------------- patterns

/// Gitignore-style globs over project-relative paths, as `.gitignore`
/// files write them: `*.rs` matches at any depth, a pattern with a `/` in
/// it (`src/**/*.ts`) starts at the project root, `docs/` is a directory
/// and everything in it, a leading `!` takes a match back. Case-insensitive
/// on Windows, like its file system.
pub struct Patterns(Gitignore);

impl Patterns {
    /// `what` names the argument in an error (`include`).
    pub fn new(cwd: &Path, patterns: &[String], what: &str) -> Result<Self, String> {
        let mut builder = GitignoreBuilder::new(cwd);
        builder.case_insensitive(dove_os::paths::CASE_INSENSITIVE).map_err(|error| error.to_string())?;
        for pattern in patterns {
            let line = pattern.strip_prefix("./").unwrap_or(pattern);
            builder
                .add_line(None, line)
                .map_err(|error| format!("`{pattern}` in `{what}` is not a usable glob: {error}"))?;
        }
        builder.build().map(Self).map_err(|error| format!("`{what}`: {error}"))
    }

    /// Whether `matched` (a [`Names::matched`] path) or a directory above
    /// it is selected by a pattern, and not taken back by a later `!`.
    pub fn selects(&self, matched: &str, is_dir: bool) -> bool {
        self.0.matched_path_or_any_parents(matched, is_dir).is_ignore()
    }
}

// ------------------------------------------------------------------ walk

/// How a walk ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended {
    Complete,
    /// The time budget ran out; files not reached are missing.
    OutOfTime,
    Aborted,
}

pub struct Walk<'a> {
    pub cwd: &'a Path,
    pub roots: &'a [PathBuf],
    /// Include dot files and folders (`.git` never).
    pub hidden: bool,
    /// Include what `.gitignore`/`.ignore` files exclude.
    pub ignored: bool,
    /// Folders and files left out before they are opened.
    pub exclude: Option<Arc<Patterns>>,
    pub budget: Duration,
    pub abort: &'a AbortSignal,
}

impl Walk<'_> {
    /// Call `visit` with every file in scope, on several threads, once each,
    /// in no particular order.
    pub fn run(&self, visit: &(dyn Fn(&Path) + Sync)) -> Ended {
        // A place to look that is never sent isn't looked in, as what is in one isn't.
        let roots: Vec<&PathBuf> = self.roots.iter().filter(|root| !crate::privacy::blocked(self.cwd, root, root.is_dir())).collect();
        let (first, rest) = match roots.split_first() {
            Some(split) => split,
            None => return Ended::Complete,
        };
        let mut builder = WalkBuilder::new(first);
        for root in rest {
            builder.add(root);
        }
        let respect = !self.ignored;
        builder
            .hidden(!self.hidden)
            .ignore(respect)
            .git_ignore(respect)
            .git_global(respect)
            .git_exclude(respect)
            .parents(respect)
            // Projects that are not (yet) git repositories still mean their
            // `.gitignore`.
            .require_git(false)
            .follow_links(false);
        let (cwd, roots, exclude) = (self.cwd.to_path_buf(), self.roots.to_vec(), self.exclude.clone());
        builder.filter_entry(move |entry| {
            if entry.depth() == 0 {
                return true;
            }
            let is_dir = entry.file_type().is_some_and(|kind| kind.is_dir());
            // Only a link can lead elsewhere than its name says.
            let blocked = if entry.path_is_symlink() { crate::privacy::blocked } else { crate::privacy::named_blocked };
            if blocked(&cwd, entry.path(), is_dir) {
                return false;
            }
            // Git's own store is never project content.
            if is_dir && entry.file_name() == ".git" {
                return false;
            }
            exclude.as_ref().is_none_or(|exclude| !exclude.selects(&names(&cwd, &roots, entry.path()).matched, is_dir))
        });

        // Overlapping roots (`src` and `src/a`) reach some files twice.
        let seen = (self.roots.len() > 1).then(|| Mutex::new(HashSet::new()));
        let deadline = Instant::now() + self.budget;
        // 0: running, 1: out of time, 2: aborted.
        let stop = AtomicU8::new(0);
        builder.build_parallel().run(|| {
            let (seen, stop) = (&seen, &stop);
            Box::new(move |entry| {
                if stop.load(Ordering::Relaxed) != 0 {
                    return WalkState::Quit;
                }
                if self.abort.is_aborted() {
                    stop.store(2, Ordering::Relaxed);
                    return WalkState::Quit;
                }
                if Instant::now() >= deadline {
                    let _ = stop.compare_exchange(0, 1, Ordering::Relaxed, Ordering::Relaxed);
                    return WalkState::Quit;
                }
                let Ok(entry) = entry else { return WalkState::Continue };
                if !entry.file_type().is_some_and(|kind| kind.is_file()) {
                    return WalkState::Continue;
                }
                if let Some(seen) = seen
                    && !seen.lock().unwrap_or_else(PoisonError::into_inner).insert(entry.path().to_path_buf())
                {
                    return WalkState::Continue;
                }
                visit(entry.path());
                WalkState::Continue
            })
        });
        match stop.into_inner() {
            0 => Ended::Complete,
            1 => Ended::OutOfTime,
            _ => Ended::Aborted,
        }
    }
}

/// `5 s`, `0.5 s`.
pub fn seconds(budget: Duration) -> String {
    let secs = budget.as_secs_f64();
    if secs.fract() == 0.0 { format!("{} s", secs as u64) } else { format!("{secs:.1} s") }
}

// ---------------------------------------------------------------- cursor

/// Where the next page starts: the first entry at or after `path` in list
/// order, `skip` matches into it when it is that very file (a file too big
/// for one page).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cursor {
    pub path: String,
    pub skip: usize,
}

/// What makes two calls the same listing: the arguments that choose the
/// results (not the page size). A cursor only continues its own listing.
pub fn fingerprint(choice: &Json) -> u64 {
    xxhash_rust::xxh64::xxh64(choice.to_string().as_bytes(), 0)
}

pub fn encode_cursor(fingerprint: u64, cursor: &Cursor) -> String {
    URL_SAFE_NO_PAD.encode(format!("{fingerprint:016x}\n{}\n{}", cursor.skip, cursor.path))
}

pub fn decode_cursor(text: &str, fingerprint: u64, tool: &str) -> Result<Cursor, String> {
    let unreadable = || format!("`cursor` is not one `{tool}` returned; call again without it to start from the top.");
    let bytes = URL_SAFE_NO_PAD.decode(text.trim().trim_matches('"')).map_err(|_| unreadable())?;
    let text = String::from_utf8(bytes).map_err(|_| unreadable())?;
    let mut parts = text.splitn(3, '\n');
    let (Some(stamp), Some(skip), Some(path)) = (parts.next(), parts.next(), parts.next()) else { return Err(unreadable()) };
    let stamp = u64::from_str_radix(stamp, 16).map_err(|_| unreadable())?;
    let skip = skip.parse().map_err(|_| unreadable())?;
    if stamp != fingerprint {
        return Err(format!(
            "This `cursor` continues a different `{tool}` call. Repeat that call's arguments with it, or call without `cursor` to start over."
        ));
    }
    Ok(Cursor { path: path.to_owned(), skip })
}

/// Where a page starts in `keys` (sorted [`order_key`]s, with the shown
/// paths): the entry index and the matches to skip in it.
pub fn resume_at(keys: &[(String, &str)], cursor: Option<&Cursor>) -> (usize, usize) {
    let Some(cursor) = cursor else { return (0, 0) };
    let key = order_key(&cursor.path);
    let at = keys.partition_point(|(other, shown)| (other.as_str(), *shown) < (key.as_str(), cursor.path.as_str()));
    let skip = if keys.get(at).is_some_and(|(_, shown)| *shown == cursor.path) { cursor.skip } else { 0 };
    (at, skip)
}

// ---------------------------------------------------------------- footer

/// `1 match`, `2 files`.
pub fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{} {}", thousands(n), if n == 1 { one } else { many })
}

/// The `showing a–b` and `more: cursor "…"` segments of a paged footer.
pub fn page_segments(first: usize, last: usize, total: usize, next: Option<String>) -> Vec<String> {
    let mut segments = Vec::new();
    if first > 1 || last < total {
        segments.push(format!("showing {}–{}", thousands(first), thousands(last)));
    }
    if let Some(next) = next {
        segments.push(format!("more: cursor \"{next}\""));
    }
    segments
}
