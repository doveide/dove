//! In-memory trigram inverted index for instant project-wide text search.
//!
//! Each indexed text file is mapped to a `u32` file ID matching its position in
//! `Project::files`. Every unique 3-byte ASCII-lowercased sequence (trigram)
//! occurring in the file is recorded in a sorted posting list (`trigram ->
//! Box<[u32]>`). At query time, required trigrams are intersected rarest-first
//! to narrow tens of thousands of files down to the few candidates that can
//! possibly match before running the parallel byte/regex scanner.
//!
//! Freshness is preserved via [`TrigramTracker`]: the filesystem watcher marks
//! modified paths as dirty so they are always included as candidates, and
//! triggers a background rebuild once enough files have changed or the watcher
//! overflows.

use std::{
    collections::{HashMap, HashSet},
    fs::{File, OpenOptions},
    io::{self, Read as _},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

/// Files larger than this aren't searched or indexed (logs, dumps, bundles).
pub(crate) const MAX_SEARCH_FILE_BYTES: u64 = 4 << 20;
/// Prefix scanned for NUL bytes to classify a file as binary.
pub(crate) const BINARY_CHECK_BYTES: usize = 8192;
/// Maximum unique trigrams accepted from a single file before treating it as
/// unindexed (protects RAM against giant minified bundles or generated tables).
const MAX_TRIGRAMS_PER_FILE: usize = 40_000;
/// Cap on total `(trigram, file_id)` entries across the whole project (~100 MB
/// at 4 bytes per entry); files past the cap stay in `unindexed` so recall
/// remains 100%.
const MAX_TOTAL_POSTINGS: usize = 25_000_000;
/// Number of distinct modified files before scheduling a background rebuild.
pub(crate) const REBUILD_DIRTY_THRESHOLD: usize = 128;
/// Files grabbed per worker batch during parallel indexing.
const INDEX_CHUNK: usize = 32;

/// Open `path` for a single sequential read, hinting the OS cache manager on
/// Windows so scanning thousands of files doesn't thrash the cache.
pub(crate) fn open_sequential(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        // FILE_FLAG_SEQUENTIAL_SCAN (0x0800_0000).
        opts.custom_flags(0x0800_0000);
    }
    opts.open(path)
}

/// Outcome of reading a file into a reusable buffer with a size ceiling.
pub(crate) enum ReadOutcome {
    /// File bytes are now in `buf`.
    Ok,
    /// File is larger than `max_bytes` or missing: skip permanently.
    Skip,
    /// Temporary read error (e.g. sharing violation on Windows).
    Error,
}

/// Read `path` into `buf` using a single open handle if it is at most
/// `max_bytes` long. Reuses `buf`'s allocation across calls.
pub(crate) fn read_bytes_into(path: &Path, max_bytes: u64, buf: &mut Vec<u8>) -> ReadOutcome {
    let file = match open_sequential(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return ReadOutcome::Skip,
        Err(_) => return ReadOutcome::Error,
    };
    let Ok(meta) = file.metadata() else {
        return ReadOutcome::Error;
    };
    if !meta.is_file() || meta.len() > max_bytes {
        return ReadOutcome::Skip;
    }
    buf.clear();
    let expected = meta.len() as usize;
    buf.reserve(expected);
    // Bound the read in case the file grew past `max_bytes` after `metadata()`.
    match file.take(max_bytes + 1).read_to_end(buf) {
        Ok(read) if read as u64 <= max_bytes => ReadOutcome::Ok,
        Ok(_) => {
            buf.clear();
            ReadOutcome::Skip
        }
        Err(_) => {
            buf.clear();
            ReadOutcome::Error
        }
    }
}

/// Whether `bytes` looks like binary data (contains a NUL byte in its prefix).
#[inline]
pub(crate) fn is_binary(bytes: &[u8]) -> bool {
    bytes[..bytes.len().min(BINARY_CHECK_BYTES)].contains(&0)
}

/// Join a `/`-separated project-relative path onto `root` inside a reusable
/// `PathBuf`, avoiding intermediate `String` allocations.
#[inline]
pub(crate) fn push_relative(out: &mut PathBuf, root: &Path, relative: &str) {
    out.clear();
    out.push(root);
    for part in relative.split('/') {
        out.push(part);
    }
}

/// Pack 3 bytes into the lower 24 bits of a `u32`.
#[inline]
fn pack(a: u8, b: u8, c: u8) -> u32 {
    ((a as u32) << 16) | ((b as u32) << 8) | (c as u32)
}

/// Pack 3 bytes after ASCII-lowercasing each byte.
#[inline]
fn pack_folded(a: u8, b: u8, c: u8) -> u32 {
    pack(a.to_ascii_lowercase(), b.to_ascii_lowercase(), c.to_ascii_lowercase())
}

/// A trigram filter derived from a search query.
///
/// Every file that can match the original query is guaranteed to satisfy this
/// filter (zero false negatives).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrigramQuery {
    /// Every trigram in the list must appear in a candidate file.
    All(Vec<u32>),
    /// At least one branch's required trigrams must all appear in a candidate
    /// file (used for multi-pattern `By meaning` searches).
    Any(Vec<Vec<u32>>),
}

impl TrigramQuery {
    /// Extract required trigrams for a literal (non-regex) query.
    ///
    /// Returns `None` when no 3-byte literal run can be safely required (e.g.
    /// queries shorter than 3 bytes, or case-insensitive non-ASCII queries
    /// without a 3-byte ASCII run).
    pub fn from_literal(query: &str, case_sensitive: bool) -> Option<Self> {
        let mut trigrams = Vec::new();
        if case_sensitive {
            push_run_trigrams(query.as_bytes(), &mut trigrams);
        } else {
            push_ascii_runs_trigrams(query.as_bytes(), &mut trigrams);
        }
        dedup_trigrams(&mut trigrams);
        (!trigrams.is_empty()).then_some(Self::All(trigrams))
    }

    /// Conservatively extract required trigrams from a Rust regular expression.
    ///
    /// Only collects literal runs at top-level (depth 0) that are not optional
    /// and not part of an alternation. Returns `None` on any complex construct
    /// so the caller safely falls back to a full parallel scan.
    pub fn from_regex(pattern: &str, case_sensitive: bool) -> Option<Self> {
        let runs = required_regex_literals(pattern)?;
        let mut trigrams = Vec::new();
        for run in runs {
            if case_sensitive {
                push_run_trigrams(&run, &mut trigrams);
            } else {
                push_ascii_runs_trigrams(&run, &mut trigrams);
            }
        }
        dedup_trigrams(&mut trigrams);
        (!trigrams.is_empty()).then_some(Self::All(trigrams))
    }

    /// Extract a disjunctive trigram query for `find::any_of(patterns)` (always
    /// case-insensitive). Returns `None` if any branch lacks required trigrams.
    pub fn from_any_of(patterns: &[String]) -> Option<Self> {
        if patterns.is_empty() {
            return None;
        }
        let mut branches = Vec::with_capacity(patterns.len());
        for pattern in patterns {
            match Self::from_regex(pattern, false)? {
                Self::All(tris) => branches.push(tris),
                Self::Any(_) => return None,
            }
        }
        if branches.len() == 1 { Some(Self::All(branches.pop().unwrap())) } else { Some(Self::Any(branches)) }
    }
}

fn push_run_trigrams(bytes: &[u8], out: &mut Vec<u32>) {
    for window in bytes.windows(3) {
        out.push(pack_folded(window[0], window[1], window[2]));
    }
}

fn push_ascii_runs_trigrams(bytes: &[u8], out: &mut Vec<u32>) {
    let mut start = 0;
    for (ix, &b) in bytes.iter().enumerate() {
        if !b.is_ascii() {
            if ix - start >= 3 {
                push_run_trigrams(&bytes[start..ix], out);
            }
            start = ix + 1;
        }
    }
    if bytes.len() - start >= 3 {
        push_run_trigrams(&bytes[start..], out);
    }
}

fn dedup_trigrams(trigrams: &mut Vec<u32>) {
    trigrams.sort_unstable();
    trigrams.dedup();
}

/// Extract guaranteed-required literal byte runs from a Rust regex pattern.
///
/// Bails out (`None`) on top-level alternation `|` or inline flags `(?...)`
/// (which could enable `(?x)` ignore-whitespace mode). Any literal immediately
/// followed by `?`, `*`, or `{0` is excluded because it may match zero times.
fn required_regex_literals(pattern: &str) -> Option<Vec<Vec<u8>>> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut runs: Vec<Vec<u8>> = Vec::new();
    let mut current: Vec<u8> = Vec::new();
    let mut paren_depth = 0usize;
    let mut in_class = false;
    let mut ix = 0;

    let flush = |current: &mut Vec<u8>, runs: &mut Vec<Vec<u8>>| {
        if current.len() >= 3 {
            runs.push(std::mem::take(current));
        } else {
            current.clear();
        }
    };

    while ix < chars.len() {
        let ch = chars[ix];
        if in_class {
            if ch == '\\' {
                if ix + 1 >= chars.len() {
                    return None;
                }
                // `\Q...\E` inside a character class can contain unescaped `]`.
                if chars[ix + 1] == 'Q' {
                    return None;
                }
                ix += 2;
                continue;
            }
            // Nested or POSIX character classes (`[[:alpha:]]`, `[a-z&&[^b]]`)
            // have inner `]` delimiters: fall back safely to full scan.
            if ch == '[' {
                return None;
            }
            if ch == ']' {
                in_class = false;
            }
            ix += 1;
            continue;
        }
        match ch {
            '\\' => {
                if ix + 1 >= chars.len() {
                    return None;
                }
                let next = chars[ix + 1];
                // Multi-char escapes (`\xNN`, `\uNNNN`, `\p{...}`, `\Q...\E`) carry
                // payload characters that aren't literals: fall back safely.
                if matches!(next, 'x' | 'u' | 'U' | 'p' | 'P' | 'Q') {
                    return None;
                }
                // Extended word-boundary assertions (`\b{start}`, `\b{end}`, `\b{start-half}`, `\b{end-half}`).
                if next == 'b' && chars.get(ix + 2) == Some(&'{') {
                    if paren_depth == 0 {
                        flush(&mut current, &mut runs);
                    }
                    ix += 3;
                    while ix < chars.len() && (chars[ix].is_ascii_alphabetic() || chars[ix] == '-') {
                        ix += 1;
                    }
                    if chars.get(ix) != Some(&'}') {
                        return None;
                    }
                    ix += 1;
                    continue;
                }
                if paren_depth == 0 && is_escaped_literal_punct(next) {
                    let after = ix + 2;
                    if is_zero_quantifier(&chars, after) {
                        flush(&mut current, &mut runs);
                    } else {
                        let mut enc = [0u8; 4];
                        current.extend_from_slice(next.encode_utf8(&mut enc).as_bytes());
                    }
                } else if paren_depth == 0 {
                    flush(&mut current, &mut runs);
                }
                ix += 2;
                continue;
            }
            '[' => {
                if paren_depth == 0 {
                    flush(&mut current, &mut runs);
                }
                in_class = true;
                // A literal `]` immediately after `[` or `[^` does not close the class.
                if ix + 1 < chars.len() && chars[ix + 1] == '^' {
                    ix += 1;
                }
                if ix + 1 < chars.len() && chars[ix + 1] == ']' {
                    ix += 1;
                }
                ix += 1;
                continue;
            }
            '(' => {
                // Bail on inline flag / non-standard groups (`(?x)` changes literal syntax).
                if ix + 1 < chars.len() && chars[ix + 1] == '?' {
                    return None;
                }
                if paren_depth == 0 {
                    flush(&mut current, &mut runs);
                }
                paren_depth += 1;
                ix += 1;
                continue;
            }
            ')' => {
                paren_depth = paren_depth.saturating_sub(1);
                ix += 1;
                continue;
            }
            '|' if paren_depth == 0 => {
                // Top-level alternation: neither side alone is guaranteed required.
                return None;
            }
            '{' => {
                if paren_depth == 0 {
                    flush(&mut current, &mut runs);
                }
                // Only skip valid repetition quantifiers `{m}`, `{m,}`, `{m,n}` so a
                // literal `{` can never swallow `(` / `)` / `|` and skew `paren_depth`.
                if let Some(end) = quantifier_end(&chars, ix) {
                    ix = end;
                } else {
                    ix += 1;
                }
                continue;
            }
            '.' | '^' | '$' | '*' | '+' | '?' | '}' => {
                if paren_depth == 0 {
                    flush(&mut current, &mut runs);
                }
                ix += 1;
                continue;
            }
            other => {
                if paren_depth == 0 {
                    if is_zero_quantifier(&chars, ix + 1) {
                        flush(&mut current, &mut runs);
                    } else {
                        let mut enc = [0u8; 4];
                        current.extend_from_slice(other.encode_utf8(&mut enc).as_bytes());
                    }
                }
                ix += 1;
            }
        }
    }
    flush(&mut current, &mut runs);
    Some(runs)
}

fn is_escaped_literal_punct(ch: char) -> bool {
    matches!(ch, '(' | ')' | '.' | '[' | ']' | '{' | '}' | '+' | '*' | '?' | '^' | '$' | '\\' | '|' | '/' | '-' | '_')
}

fn quantifier_end(chars: &[char], at: usize) -> Option<usize> {
    if chars.get(at) != Some(&'{') {
        return None;
    }
    let mut pos = at + 1;
    let first_start = pos;
    while chars.get(pos).is_some_and(char::is_ascii_digit) {
        pos += 1;
    }
    if pos == first_start {
        return None;
    }
    if chars.get(pos) == Some(&',') {
        pos += 1;
        while chars.get(pos).is_some_and(char::is_ascii_digit) {
            pos += 1;
        }
    }
    (chars.get(pos) == Some(&'}')).then_some(pos + 1)
}

fn is_zero_quantifier(chars: &[char], at: usize) -> bool {
    match chars.get(at) {
        Some('?' | '*') => true,
        Some('{') => {
            // `{0}` or `{0,n}` can match zero times.
            let mut pos = at + 1;
            let mut saw_digit = false;
            let mut all_zero = true;
            while let Some(&c) = chars.get(pos) {
                if c.is_ascii_digit() {
                    saw_digit = true;
                    if c != '0' {
                        all_zero = false;
                    }
                    pos += 1;
                } else {
                    break;
                }
            }
            saw_digit && all_zero && matches!(chars.get(pos), Some(',' | '}'))
        }
        _ => false,
    }
}

/// Immutable trigram inverted index built for a snapshot of `Project::files`.
pub struct TrigramIndex {
    /// Sorted project-relative paths this index was built for; `file_id` is an
    /// index into this slice.
    files: Arc<Vec<String>>,
    /// Packed ASCII-lowercased trigram -> sorted `file_id`s containing it.
    postings: HashMap<u32, Box<[u32]>>,
    /// Files skipped by trigram limits or transient read errors: always scanned.
    unindexed: Box<[u32]>,
    /// Files containing `\u{017F}` (`ſ`) or `\u{212A}` (`K`), which Unicode
    /// case-fold to ASCII `'s'`/`'k'`: always scanned for case-insensitive
    /// queries so recall is 100% identical to `regex::Regex`.
    unicode_fold_files: Box<[u32]>,
}

impl TrigramIndex {
    /// Build a trigram index for `files` under `root` in parallel across CPU
    /// cores. Returns `None` if `cancel` is set before completion.
    pub fn build(root: &Path, files: Arc<Vec<String>>, cancel: &AtomicBool) -> Option<Self> {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        if files.is_empty() {
            return Some(Self { files, postings: HashMap::new(), unindexed: Box::new([]), unicode_fold_files: Box::new([]) });
        }
        if files.len() > u32::MAX as usize {
            return None;
        }

        let workers = worker_count(files.len());
        let next_ix = AtomicUsize::new(0);
        let total_postings = AtomicUsize::new(0);

        struct Shard {
            postings: HashMap<u32, Vec<u32>>,
            unindexed: Vec<u32>,
            unicode_fold: Vec<u32>,
        }

        let shards: Vec<Shard> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..workers)
                .map(|_| {
                    let files = &files;
                    let next_ix = &next_ix;
                    let total_postings = &total_postings;
                    scope.spawn(move || {
                        let mut postings: HashMap<u32, Vec<u32>> = HashMap::new();
                        let mut unindexed: Vec<u32> = Vec::new();
                        let mut unicode_fold: Vec<u32> = Vec::new();
                        // Sparse-reset 2^24-bit presence table (2 MiB, freed at
                        // end of build) for O(1) per-file trigram deduplication.
                        let mut seen = vec![0u64; 1 << 18];
                        let mut unique: Vec<u32> = Vec::with_capacity(2048);
                        let mut buf: Vec<u8> = Vec::with_capacity(16 * 1024);
                        let mut path = PathBuf::new();

                        loop {
                            if cancel.load(Ordering::Relaxed) {
                                break;
                            }
                            let start = next_ix.fetch_add(INDEX_CHUNK, Ordering::Relaxed);
                            if start >= files.len() {
                                break;
                            }
                            let end = (start + INDEX_CHUNK).min(files.len());
                            for (offset, relative) in files[start..end].iter().enumerate() {
                                if cancel.load(Ordering::Relaxed) {
                                    break;
                                }
                                let file_id = (start + offset) as u32;
                                if total_postings.load(Ordering::Relaxed) >= MAX_TOTAL_POSTINGS {
                                    unindexed.push(file_id);
                                    continue;
                                }
                                push_relative(&mut path, root, relative);
                                match read_bytes_into(&path, MAX_SEARCH_FILE_BYTES, &mut buf) {
                                    ReadOutcome::Skip => continue,
                                    ReadOutcome::Error => {
                                        unindexed.push(file_id);
                                        continue;
                                    }
                                    ReadOutcome::Ok => {}
                                }
                                if buf.len() < 3 || is_binary(&buf) {
                                    continue;
                                }
                                let Ok(text) = std::str::from_utf8(&buf) else {
                                    continue;
                                };
                                if !buf.is_ascii() && (text.contains('\u{017F}') || text.contains('\u{212A}')) {
                                    unicode_fold.push(file_id);
                                }
                                let mut overflowed = false;
                                for window in buf.windows(3) {
                                    let tri = pack_folded(window[0], window[1], window[2]);
                                    let word = (tri >> 6) as usize;
                                    let bit = 1u64 << (tri & 63);
                                    if (seen[word] & bit) == 0 {
                                        seen[word] |= bit;
                                        unique.push(tri);
                                        if unique.len() > MAX_TRIGRAMS_PER_FILE {
                                            overflowed = true;
                                            break;
                                        }
                                    }
                                }
                                if overflowed {
                                    for &tri in &unique {
                                        seen[(tri >> 6) as usize] = 0;
                                    }
                                    unique.clear();
                                    unindexed.push(file_id);
                                    continue;
                                }
                                total_postings.fetch_add(unique.len(), Ordering::Relaxed);
                                for &tri in &unique {
                                    seen[(tri >> 6) as usize] = 0;
                                    postings.entry(tri).or_default().push(file_id);
                                }
                                unique.clear();
                            }
                        }
                        Shard { postings, unindexed, unicode_fold }
                    })
                })
                .collect();
            handles.into_iter().filter_map(|handle| handle.join().ok()).collect()
        });

        if cancel.load(Ordering::Relaxed) {
            return None;
        }

        let mut merged: HashMap<u32, Vec<u32>> = HashMap::new();
        let mut unindexed: Vec<u32> = Vec::new();
        let mut unicode_fold_files: Vec<u32> = Vec::new();

        for shard in shards {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            unindexed.extend(shard.unindexed);
            unicode_fold_files.extend(shard.unicode_fold);
            for (tri, ids) in shard.postings {
                match merged.entry(tri) {
                    std::collections::hash_map::Entry::Vacant(slot) => {
                        slot.insert(ids);
                    }
                    std::collections::hash_map::Entry::Occupied(mut slot) => {
                        slot.get_mut().extend(ids);
                    }
                }
            }
        }

        if cancel.load(Ordering::Relaxed) {
            return None;
        }

        let mut postings: HashMap<u32, Box<[u32]>> = HashMap::with_capacity(merged.len());
        for (tri, mut ids) in merged {
            ids.sort_unstable();
            postings.insert(tri, ids.into_boxed_slice());
        }
        unindexed.sort_unstable();
        unicode_fold_files.sort_unstable();

        Some(Self { files, postings, unindexed: unindexed.into_boxed_slice(), unicode_fold_files: unicode_fold_files.into_boxed_slice() })
    }

    /// Candidate `file_id`s (sorted, deduplicated) that satisfy `query`.
    fn query_ids(&self, query: &TrigramQuery, case_sensitive: bool) -> Vec<u32> {
        let mut ids = match query {
            TrigramQuery::All(tris) => self.intersect_all(tris),
            TrigramQuery::Any(branches) => {
                let mut combined = Vec::new();
                for branch in branches {
                    combined.extend(self.intersect_all(branch));
                }
                combined.sort_unstable();
                combined.dedup();
                combined
            }
        };
        if !self.unindexed.is_empty() {
            ids = union_sorted(&ids, &self.unindexed);
        }
        if !case_sensitive && !self.unicode_fold_files.is_empty() {
            ids = union_sorted(&ids, &self.unicode_fold_files);
        }
        ids
    }

    /// Intersect the posting lists for `trigrams`, rarest list first.
    fn intersect_all(&self, trigrams: &[u32]) -> Vec<u32> {
        if trigrams.is_empty() {
            return (0..self.files.len() as u32).collect();
        }
        let mut lists: Vec<&[u32]> = Vec::with_capacity(trigrams.len());
        for &tri in trigrams {
            let Some(list) = self.postings.get(&tri) else {
                return Vec::new();
            };
            lists.push(list);
        }
        lists.sort_unstable_by_key(|list| list.len());
        let mut acc = lists[0].to_vec();
        for &other in &lists[1..] {
            if acc.is_empty() {
                break;
            }
            intersect_in_place(&mut acc, other);
        }
        acc
    }

    #[cfg(test)]
    pub(crate) fn indexed_file_count(&self) -> usize {
        self.files.len()
    }
}

/// Intersect sorted `acc` in-place with sorted `other`, using binary search
/// when `other` is much larger than `acc`.
fn intersect_in_place(acc: &mut Vec<u32>, mut other: &[u32]) {
    if other.len() > acc.len().saturating_mul(8) {
        let mut write = 0;
        for read in 0..acc.len() {
            let target = acc[read];
            match other.binary_search(&target) {
                Ok(pos) => {
                    acc[write] = target;
                    write += 1;
                    other = &other[pos + 1..];
                    if other.is_empty() {
                        break;
                    }
                }
                Err(pos) => {
                    other = &other[pos..];
                    if other.is_empty() {
                        break;
                    }
                }
            }
        }
        acc.truncate(write);
    } else {
        let mut write = 0;
        let mut i = 0;
        let mut j = 0;
        while i < acc.len() && j < other.len() {
            match acc[i].cmp(&other[j]) {
                std::cmp::Ordering::Less => i += 1,
                std::cmp::Ordering::Greater => j += 1,
                std::cmp::Ordering::Equal => {
                    acc[write] = acc[i];
                    write += 1;
                    i += 1;
                    j += 1;
                }
            }
        }
        acc.truncate(write);
    }
}

fn union_sorted(a: &[u32], b: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(a.len() + b.len());
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => {
                out.push(a[i]);
                i += 1;
            }
            std::cmp::Ordering::Greater => {
                out.push(b[j]);
                j += 1;
            }
            std::cmp::Ordering::Equal => {
                out.push(a[i]);
                i += 1;
                j += 1;
            }
        }
    }
    out.extend_from_slice(&a[i..]);
    out.extend_from_slice(&b[j..]);
    out
}

fn worker_count(file_count: usize) -> usize {
    if file_count <= INDEX_CHUNK {
        return 1;
    }
    let cpus = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(1, 16);
    cpus.min(file_count.div_ceil(INDEX_CHUNK))
}

/// A consistent point-in-time snapshot of the trigram index plus the set of
/// files modified on disk since it was built.
#[derive(Clone)]
pub struct TrigramSnapshot {
    index: Arc<TrigramIndex>,
    dirty: HashSet<String>,
}

impl TrigramSnapshot {
    /// Wrap a freshly-built index with no dirty files (used in tests).
    #[cfg(test)]
    pub(crate) fn from_index(index: Arc<TrigramIndex>) -> Self {
        Self { index, dirty: HashSet::new() }
    }

    /// Narrow `files` (sorted project-relative paths) to the candidates that
    /// could match `query`, preserving sorted order and including any files
    /// modified on disk or added since the index was built.
    pub fn candidates<'a>(&self, files: &'a [String], query: &TrigramQuery, case_sensitive: bool) -> Vec<&'a String> {
        let mut indices: Vec<usize> = Vec::new();
        let ids = self.index.query_ids(query, case_sensitive);

        let same_slice = std::ptr::eq(self.index.files.as_slice(), files);
        if same_slice {
            indices.extend(ids.into_iter().map(|id| id as usize));
        } else {
            // Map matched paths from the index snapshot into `files`.
            for id in ids {
                if let Some(rel) = self.index.files.get(id as usize)
                    && let Ok(pos) = files.binary_search(rel)
                {
                    indices.push(pos);
                }
            }
            // Include any files newly added to `files` that weren't in the
            // index snapshot yet (linear merge over two sorted slices).
            let mut i = 0;
            let mut j = 0;
            let indexed = self.index.files.as_slice();
            while i < files.len() && j < indexed.len() {
                match files[i].cmp(&indexed[j]) {
                    std::cmp::Ordering::Less => {
                        indices.push(i);
                        i += 1;
                    }
                    std::cmp::Ordering::Greater => {
                        j += 1;
                    }
                    std::cmp::Ordering::Equal => {
                        i += 1;
                        j += 1;
                    }
                }
            }
            for ix in i..files.len() {
                indices.push(ix);
            }
        }

        // Always include files modified on disk since the index started building.
        for path in &self.dirty {
            if let Ok(pos) = files.binary_search(path) {
                indices.push(pos);
            }
        }

        indices.sort_unstable();
        indices.dedup();
        indices.into_iter().map(|ix| &files[ix]).collect()
    }
}

/// Thread-safe state coordinating background trigram index builds with live
/// filesystem watcher updates.
#[derive(Default)]
pub struct TrigramTracker {
    inner: Mutex<TrackerInner>,
}

#[derive(Default)]
struct TrackerInner {
    generation: u64,
    building: bool,
    snapshot: Option<Arc<TrigramIndex>>,
    /// Relative paths modified since `snapshot` started building.
    dirty: HashSet<String>,
    /// Set when the watcher reported a rescan/overflow since `snapshot` started.
    all_dirty: bool,
    /// Paths modified while the current background build is running.
    during_build_dirty: HashSet<String>,
    during_build_all_dirty: bool,
}

impl TrigramTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record that a file at `relative` changed on disk.
    pub fn mark_dirty(&self, relative: &str) {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if inner.snapshot.is_some() && !inner.all_dirty {
            inner.dirty.insert(relative.to_owned());
        }
        if inner.building && !inner.during_build_all_dirty {
            inner.during_build_dirty.insert(relative.to_owned());
        }
    }

    /// Record that the watcher lost track of events (`need_rescan` or error).
    pub fn mark_all_dirty(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.all_dirty = true;
        inner.dirty.clear();
        if inner.building {
            inner.during_build_all_dirty = true;
            inner.during_build_dirty.clear();
        }
    }

    /// Start a new background build, returning its generation token.
    pub fn begin_build(&self) -> u64 {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.generation += 1;
        inner.building = true;
        inner.during_build_dirty.clear();
        inner.during_build_all_dirty = false;
        inner.generation
    }

    /// Commit a completed build if it has not been superseded by a newer one.
    pub fn finish_build(&self, generation: u64, index: Arc<TrigramIndex>) {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if inner.generation != generation {
            return;
        }
        inner.building = false;
        inner.snapshot = Some(index);
        inner.dirty = std::mem::take(&mut inner.during_build_dirty);
        inner.all_dirty = std::mem::take(&mut inner.during_build_all_dirty);
    }

    /// Mark an aborted/cancelled build as no longer running.
    pub fn abort_build(&self, generation: u64) {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if inner.generation == generation {
            inner.building = false;
            inner.during_build_dirty.clear();
            inner.during_build_all_dirty = false;
        }
    }

    /// Drop any cached index (e.g. when switching project root).
    pub fn clear(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.generation += 1;
        inner.building = false;
        inner.snapshot = None;
        inner.dirty.clear();
        inner.all_dirty = false;
        inner.during_build_dirty.clear();
        inner.during_build_all_dirty = false;
    }

    /// Return a usable snapshot if the index is ready and not globally
    /// invalidated.
    pub fn snapshot(&self) -> Option<TrigramSnapshot> {
        let inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if inner.all_dirty {
            return None;
        }
        let index = inner.snapshot.as_ref()?.clone();
        Some(TrigramSnapshot { index, dirty: inner.dirty.clone() })
    }

    /// Whether enough files have changed (or a rescan occurred) to warrant a
    /// background rebuild.
    pub fn needs_rebuild(&self) -> bool {
        let inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if inner.building {
            return false;
        }
        inner.snapshot.is_none() || inner.all_dirty || inner.dirty.len() >= REBUILD_DIRTY_THRESHOLD
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dove-trigram-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn literal_and_regex_trigram_extraction_is_sound() {
        assert!(TrigramQuery::from_literal("ab", false).is_none());
        let q = TrigramQuery::from_literal("Timing(", false).unwrap();
        assert!(matches!(q, TrigramQuery::All(ref tris) if tris.len() == 5));

        // Non-ASCII breaks case-insensitive runs, keeping pure ASCII runs >= 3.
        let mixed = TrigramQuery::from_literal("café_timing", false).unwrap();
        assert!(
            matches!(mixed, TrigramQuery::All(ref tris) if tris.contains(&pack_folded(b'c', b'a', b'f')) && tris.contains(&pack_folded(b't', b'i', b'm')))
        );

        // Escaped punctuation in regex counts as required literal.
        let rx = TrigramQuery::from_regex(r"Timing\(", false).unwrap();
        assert_eq!(rx, q);

        // Optional trailing char is dropped, keeping the required prefix.
        let opt = TrigramQuery::from_regex(r"Timing\(?.*", false).unwrap();
        assert_eq!(opt, TrigramQuery::from_literal("Timing", false).unwrap());

        // Quantifier `{0,1}` drops the preceding char and skips `{0,1}` itself.
        assert!(TrigramQuery::from_regex("abc{0,1}", false).is_none());
        assert_eq!(TrigramQuery::from_regex("abcd{0,1}", false), TrigramQuery::from_literal("abc", false));
        assert_eq!(TrigramQuery::from_regex("ab{2,5}def", false), TrigramQuery::from_literal("def", false));

        // Top-level alternation, inline flags, and multi-char escapes conservatively fall back.
        assert!(TrigramQuery::from_regex("foo|bar", false).is_none());
        assert!(TrigramQuery::from_regex("(?x)f o o", false).is_none());
        assert!(TrigramQuery::from_regex(r"\x41\x42\x43", false).is_none());
        assert!(TrigramQuery::from_regex(r"\p{Greek}abc", false).is_none());

        // Nested/POSIX classes, `\Q` inside classes, and literal `{` before `(` must not false-negative.
        assert!(TrigramQuery::from_regex("[[:alpha:]]foo", false).is_none());
        assert!(TrigramQuery::from_regex("[[:digit:]foobar]baz", false).is_none());
        assert!(TrigramQuery::from_regex("[a-z&&[^bc]]foo", false).is_none());
        assert!(TrigramQuery::from_regex(r"[\Q]\E]foo", false).is_none());
        assert!(TrigramQuery::from_regex("(a|b{(c}d)fgh)", false).is_none());
        assert_eq!(TrigramQuery::from_regex(r"\b{start}Timing", false), TrigramQuery::from_literal("Timing", false));
        assert_eq!(TrigramQuery::from_regex(r"\b{start-half}Timing", false), TrigramQuery::from_literal("Timing", false));

        // Multi-pattern `any_of` builds a disjunctive query when all branches qualify.
        let any = TrigramQuery::from_any_of(&["debounce".into(), "settled".into()]).unwrap();
        assert!(matches!(any, TrigramQuery::Any(ref branches) if branches.len() == 2));
        assert!(TrigramQuery::from_any_of(&["debounce".into(), "x|y".into()]).is_none());
    }

    #[test]
    fn trigram_index_narrows_candidates_and_respects_dirty_and_unicode_folds() {
        let dir = temp_dir("basic");
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/a.rs"), "fn Timing(x: u32) -> u32 { x }\n").unwrap();
        std::fs::write(dir.join("src/b.rs"), "fn other_fn() {}\n").unwrap();
        std::fs::write(dir.join("src/c.bin"), b"Timing(\0\0\0").unwrap();
        // U+017F (ſ) Unicode-case-folds to ASCII 's'.
        std::fs::write(dir.join("src/unicode.txt"), "ma\u{017F}ter\n").unwrap();

        let files = Arc::new(vec!["src/a.rs".to_owned(), "src/b.rs".to_owned(), "src/c.bin".to_owned(), "src/unicode.txt".to_owned()]);
        let cancel = AtomicBool::new(false);
        let index = Arc::new(TrigramIndex::build(&dir, files.clone(), &cancel).unwrap());
        let snapshot = TrigramSnapshot::from_index(index);

        // Exact query narrows directly to src/a.rs (binary skipped).
        let q = TrigramQuery::from_literal("Timing(", true).unwrap();
        assert_eq!(snapshot.candidates(&files, &q, true), vec![&files[0]]);

        // Case-insensitive query for "master" still includes unicode.txt (ſ -> s).
        let q_uni = TrigramQuery::from_literal("master", false).unwrap();
        assert_eq!(snapshot.candidates(&files, &q_uni, false), vec![&files[3]]);

        // Tracker dirty set includes edited files immediately without rebuilding.
        let tracker = TrigramTracker::new();
        let generation = tracker.begin_build();
        let built = Arc::new(TrigramIndex::build(&dir, files.clone(), &cancel).unwrap());
        tracker.mark_dirty("src/b.rs");
        tracker.finish_build(generation, built);
        let live = tracker.snapshot().unwrap();
        assert_eq!(live.candidates(&files, &q, true), vec![&files[0], &files[1]]);

        // New files added to `files` after the index snapshot are still included.
        let mut newer = (*files).clone();
        newer.push("src/z_new.rs".to_owned());
        newer.sort();
        let cands = live.candidates(&newer, &q, true);
        assert!(cands.iter().any(|p| p.as_str() == "src/z_new.rs"));
        assert!(cands.iter().any(|p| p.as_str() == "src/a.rs"));
        assert!(cands.iter().any(|p| p.as_str() == "src/b.rs"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tracker_invalidates_on_rescan_and_respects_build_generations() {
        let dir = temp_dir("tracker");
        std::fs::write(dir.join("a.txt"), "hello world\n").unwrap();
        let files = Arc::new(vec!["a.txt".to_owned()]);
        let cancel = AtomicBool::new(false);
        let index = Arc::new(TrigramIndex::build(&dir, files.clone(), &cancel).unwrap());

        let tracker = TrigramTracker::new();
        let g1 = tracker.begin_build();
        let g2 = tracker.begin_build();
        // Stale generation g1 must not overwrite g2.
        tracker.finish_build(g1, index.clone());
        assert!(tracker.snapshot().is_none());

        tracker.finish_build(g2, index);
        assert!(tracker.snapshot().is_some());
        assert!(!tracker.needs_rebuild());

        tracker.mark_all_dirty();
        assert!(tracker.snapshot().is_none());
        assert!(tracker.needs_rebuild());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
