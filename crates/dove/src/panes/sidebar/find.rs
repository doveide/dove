//! The sidebar's project search without its UI: what a query matches (as
//! typed, or ignoring case, whole words only, or a regular expression),
//! the lines it matches in a file with where each match is, which files a
//! search looks in (the project's index, so `.gitignore` is respected, or
//! every file when ignored files are included; narrowed to a folder and to
//! include and exclude globs), the search itself off the UI thread with
//! results sent as they are found, and what replacing does to a file's text.

use std::{
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use globset::{Glob, GlobSet, GlobSetBuilder};
use regex::{Regex, RegexBuilder};

/// How the query is read: the search field's Aa, W and .* toggles.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// Aa: upper and lower case count.
    pub case: bool,
    /// W: only whole words.
    pub word: bool,
    /// .*: the query is a regular expression.
    pub regex: bool,
}

/// What `query` matches under `options`; `Ok(None)` for an empty query, the
/// reason for a regular expression that doesn't parse.
pub fn matcher(query: &str, options: Options) -> Result<Option<Regex>, String> {
    if query.is_empty() {
        return Ok(None);
    }
    let pattern = if options.regex { query.to_string() } else { regex::escape(query) };
    let pattern = if options.word { format!(r"\b(?:{pattern})\b") } else { pattern };
    RegexBuilder::new(&pattern)
        .case_insensitive(!options.case)
        .multi_line(true)
        // `\r\n` is one line ending: `$` matches before it, `.` stops at it.
        .crlf(true)
        .size_limit(1 << 22)
        .build()
        .map(Some)
        .map_err(|err| match err {
            regex::Error::Syntax(text) => text.lines().last().unwrap_or("not a regular expression").trim().to_string(),
            other => other.to_string(),
        })
}

/// Characters of a line a result shows at most.
const PREVIEW_CHARS: usize = 160;
/// Characters kept before the first match when a long line is cut.
const LEAD_CHARS: usize = 24;

/// One line with matches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    /// 1-based.
    pub line: u32,
    /// 1-based, in characters: where the first match starts.
    pub column: u32,
    /// The line as shown: without its indent, cut to [`PREVIEW_CHARS`]
    /// around the first match ("…" where it was cut).
    pub preview: String,
    /// The matches, as byte ranges of `preview`.
    pub ranges: Vec<Range<usize>>,
    /// Matches on the line in all (some may fall outside the preview).
    pub matches: usize,
}

/// Every line of `text` `re` matches, in order. A match spanning lines
/// counts on the line it starts.
pub fn find_in_text(text: &str, re: &Regex) -> Vec<Hit> {
    let mut hits: Vec<Hit> = Vec::new();
    let mut line_start = 0;
    let mut line_no = 0u32;
    let mut current: Option<(usize, Vec<Range<usize>>)> = None;
    let flush = |line_start: usize, line_no: u32, matches: Vec<Range<usize>>, hits: &mut Vec<Hit>| {
        let end = text[line_start..].find('\n').map_or(text.len(), |at| line_start + at);
        let line = text[line_start..end].strip_suffix('\r').unwrap_or(&text[line_start..end]);
        // A match can start in the line ending (`\n` after a `\r`), past
        // the line as shown: both ends are kept inside it.
        let local: Vec<Range<usize>> =
            matches.iter().map(|m| (m.start - line_start).min(line.len())..(m.end - line_start).min(line.len())).collect();
        hits.push(preview(line, line_no + 1, &local));
    };
    for found in re.find_iter(text) {
        // An empty match (`^`, `x*`) marks no text.
        if found.start() == found.end() {
            continue;
        }
        // Advance to the line the match starts on.
        while let Some(at) = text[line_start..].find('\n') {
            if line_start + at >= found.start() {
                break;
            }
            if let Some((start, matches)) = current.take() {
                flush(start, line_no, matches, &mut hits);
            }
            line_start += at + 1;
            line_no += 1;
        }
        match &mut current {
            Some((start, matches)) if *start == line_start => matches.push(found.range()),
            _ => current = Some((line_start, vec![found.range()])),
        }
    }
    if let Some((start, matches)) = current.take() {
        flush(start, line_no, matches, &mut hits);
    }
    hits
}

/// The shown part of `line` (1-based `line_no`) and where its matches are.
fn preview(line: &str, line_no: u32, matches: &[Range<usize>]) -> Hit {
    let first = matches.first().map_or(0, |m| m.start);
    let column = line[..first].chars().count() as u32 + 1;
    let indent = line.len() - line.trim_start().len();
    // Cut before the first match when the line is long and it is far in.
    let mut start = indent.min(first);
    let lead = line[start..first].chars().count();
    let mut prefix = "";
    if lead > LEAD_CHARS && line[start..].chars().count() > PREVIEW_CHARS {
        start = line[..first].char_indices().rev().nth(LEAD_CHARS - 1).map_or(start, |(at, _)| at);
        prefix = "…";
    }
    let end = line[start..].char_indices().nth(PREVIEW_CHARS).map_or(line.len(), |(at, _)| start + at);
    let suffix = if end < line.len() { "…" } else { "" };
    let shown = &line[start..end];
    let shift = prefix.len() as isize - start as isize;
    let ranges = matches
        .iter()
        .filter(|m| m.start >= start && m.start < end)
        .map(|m| ((m.start as isize + shift) as usize)..((m.end.min(end) as isize + shift) as usize))
        .collect();
    Hit {
        line: line_no,
        column,
        preview: format!("{prefix}{shown}{suffix}"),
        ranges,
        matches: matches.len(),
    }
}

/// Include and exclude globs as typed under Filters: comma separated, each
/// relative to the project (`src/**`, `*.rs`). A bare name (`target`)
/// matches that file or folder at any depth.
pub fn globs(typed: &str) -> Result<Option<GlobSet>, String> {
    let mut builder = GlobSetBuilder::new();
    let mut any = false;
    for part in typed.split(',').map(str::trim).filter(|part| !part.is_empty()) {
        let part = part.trim_start_matches("./").trim_end_matches('/');
        let patterns = if part.contains('/') || part.contains("**") {
            vec![part.to_string(), format!("{part}/**")]
        } else {
            vec![format!("**/{part}"), format!("**/{part}/**")]
        };
        for pattern in patterns {
            builder.add(Glob::new(&pattern).map_err(|err| format!("{part}: {}", err.kind()))?);
        }
        any = true;
    }
    if !any {
        return Ok(None);
    }
    builder.build().map(Some).map_err(|err| err.to_string())
}

/// Which files a search looks in.
#[derive(Clone, Default)]
pub struct Scope {
    /// A folder of the project (relative, `/` separated) to look in only.
    pub folder: Option<String>,
    pub include: Option<GlobSet>,
    pub exclude: Option<GlobSet>,
    /// Settings › General › Hide these from Files, unless the search
    /// includes ignored files.
    pub hidden: Option<GlobSet>,
}

impl Scope {
    /// Whether the project file `relative` is searched.
    pub fn takes(&self, relative: &str) -> bool {
        if let Some(folder) = &self.folder
            && !(relative.starts_with(folder.as_str()) && relative[folder.len()..].starts_with('/'))
        {
            return false;
        }
        if self.include.as_ref().is_some_and(|include| !include.is_match(relative)) {
            return false;
        }
        !self.exclude.as_ref().is_some_and(|exclude| exclude.is_match(relative))
            && !self.hidden.as_ref().is_some_and(|hidden| hidden.is_match(relative))
    }
}

/// Every file under `root` (relative, `/` separated, sorted), ignored ones
/// too, without `.git`: the files of a search that includes ignored files.
pub fn all_files(root: &Path, cancel: &AtomicBool) -> Vec<String> {
    let walker = ignore::WalkBuilder::new(root)
        .standard_filters(false)
        .filter_entry(|entry| entry.file_name() != ".git")
        .build();
    let mut files = Vec::new();
    for entry in walker.flatten() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        if entry.file_type().is_some_and(|kind| kind.is_file())
            && let Some(relative) = dove_git::relative_path(root, entry.path())
        {
            files.push(relative);
        }
    }
    files.sort();
    files
}

/// The folders at the top of the project a search of the index skipped
/// (`target`, `node_modules`): those on disk (`listing`) none of the
/// indexed `files` is in. Hidden ones aren't named.
pub fn skipped_folders(listing: &[String], files: &[String]) -> Vec<String> {
    listing
        .iter()
        .filter(|name| !name.starts_with('.'))
        .filter(|name| {
            let prefix = format!("{name}/");
            let at = files.partition_point(|file| file.as_str() < prefix.as_str());
            !files.get(at).is_some_and(|file| file.starts_with(&prefix))
        })
        .cloned()
        .collect()
}

/// A file's lines with matches.
#[derive(Clone, Debug)]
pub struct FileHits {
    pub path: PathBuf,
    /// Relative to the project, `/` separated.
    pub relative: String,
    pub hits: Vec<Hit>,
}

impl FileHits {
    /// Matches in the file in all.
    pub fn matches(&self) -> usize {
        self.hits.iter().map(|hit| hit.matches).sum()
    }
}

/// What a running search reports: files with matches found since the last
/// batch, and how far along it is.
pub struct Batch {
    pub found: Vec<FileHits>,
    pub searched: usize,
    pub total: usize,
    pub done: bool,
}

/// Files larger than this aren't searched (logs, dumps, bundles).
const MAX_FILE_BYTES: u64 = 4 << 20;
/// How often a running search reports.
const BATCH_EVERY: Duration = Duration::from_millis(80);

/// Search `files` (relative to `root`) that `scope` takes for `re`,
/// calling `report` with what was found as it goes and once at the end
/// (`done`). Binary and very large files are skipped. Stops early when
/// `cancel` is set; `report` returning false stops it too.
pub fn search(
    root: &Path,
    files: &[String],
    scope: &Scope,
    re: &Regex,
    cancel: &Arc<AtomicBool>,
    mut report: impl FnMut(Batch) -> bool,
) {
    let wanted: Vec<&String> = files.iter().filter(|file| scope.takes(file)).collect();
    let total = wanted.len();
    let mut found = Vec::new();
    let mut last = Instant::now();
    for (ix, relative) in wanted.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let path = root.join(relative.replace('/', std::path::MAIN_SEPARATOR_STR));
        if let Some(text) = read_text(&path) {
            let hits = find_in_text(&text, re);
            if !hits.is_empty() {
                found.push(FileHits { path, relative: (*relative).clone(), hits });
            }
        }
        if last.elapsed() >= BATCH_EVERY {
            last = Instant::now();
            let batch = Batch { found: std::mem::take(&mut found), searched: ix + 1, total, done: false };
            if !report(batch) {
                return;
            }
        }
    }
    report(Batch { found, searched: total, total, done: true });
}

/// The file's text, unless it is too big, binary or not UTF-8.
pub fn read_text(path: &Path) -> Option<String> {
    if std::fs::metadata(path).ok()?.len() > MAX_FILE_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if bytes[..bytes.len().min(8192)].contains(&0) {
        return None;
    }
    String::from_utf8(bytes).ok()
}

/// The searches "By meaning" runs at most.
const MEANING_PATTERNS: usize = 8;
/// Project paths shown to the model at most, so it knows the names used.
const MEANING_PATHS: usize = 300;

/// What the model is told when it turns a description into searches.
pub const MEANING_SYSTEM: &str = "You turn a description of code into searches over a project's files. \
Answer with regular expressions (Rust regex syntax), one per line, the most telling first, at most 8, \
and nothing else: no numbering, no backticks, no explanations. Prefer the identifiers, words and \
phrases the code would contain (function, type and variable names in the project's naming style, \
distinctive string literals or comments) over generic words. Searches ignore case.";

/// The question for the model: the description, where to look, and a
/// spread of the project's paths (every nth) so it can guess the names.
pub fn meaning_prompt(description: &str, folder: Option<&str>, files: &[String]) -> String {
    let step = files.len().div_ceil(MEANING_PATHS).max(1);
    let paths: Vec<&str> = files.iter().step_by(step).map(String::as_str).collect();
    let place = folder.map_or_else(|| "the project".to_string(), |folder| format!("the folder {folder}"));
    format!("Find the code in {place} that is about: {description}\n\nSome of its files:\n{}", paths.join("\n"))
}

/// The model's searches: one regular expression a line, list marks and
/// code fences dropped, those that don't parse or would match nearly
/// anything left out. An error when none is left.
pub fn meaning_patterns(answer: &str) -> Result<Vec<String>, String> {
    let mut patterns: Vec<String> = Vec::new();
    for line in answer.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("```") {
            continue;
        }
        let line = line.trim_start_matches(['-', '*', '•']).trim_start();
        let line = match line.split_once(['.', ')']) {
            Some((number, rest)) if !number.is_empty() && number.chars().all(|c| c.is_ascii_digit()) => rest.trim_start(),
            _ => line,
        };
        let line = line.trim_matches('`').trim();
        if line.chars().filter(|c| c.is_alphanumeric()).count() < 3 || patterns.iter().any(|known| known == line) {
            continue;
        }
        if RegexBuilder::new(line).size_limit(1 << 20).build().is_ok() {
            patterns.push(line.to_string());
        }
        if patterns.len() == MEANING_PATTERNS {
            break;
        }
    }
    if patterns.is_empty() {
        Err("AI didn't come up with anything to search for. Try describing it in other words.".into())
    } else {
        Ok(patterns)
    }
}

/// One expression matching any of `patterns`, ignoring case.
pub fn any_of(patterns: &[String]) -> Result<Regex, String> {
    let joined: Vec<String> = patterns.iter().map(|pattern| format!("(?:{pattern})")).collect();
    RegexBuilder::new(&joined.join("|"))
        .case_insensitive(true)
        .multi_line(true)
        .crlf(true)
        .size_limit(1 << 22)
        .build()
        .map_err(|err| err.to_string())
}

/// Order files found by meaning, most relevant first: a file holding the
/// model's earlier (more telling) searches, and more of them, comes before
/// one with many hits of a single late one. Ties keep their order.
pub fn rank_by_meaning(files: &mut [FileHits], patterns: &[Regex]) {
    let score = |file: &FileHits| -> usize {
        let weight: usize = patterns
            .iter()
            .enumerate()
            .filter(|(_, pattern)| file.hits.iter().any(|hit| pattern.is_match(&hit.preview)))
            .map(|(ix, _)| (patterns.len() - ix) * 10)
            .sum();
        weight + file.matches().min(20)
    };
    files.sort_by_cached_key(|file| std::cmp::Reverse(score(file)));
}

/// Lines shown to the model when it picks the places, at most.
pub const PLACES_HITS: usize = 80;
/// Places listed at most.
const PLACES: usize = 8;

/// What the model is told when it picks the places a description is about.
pub const PLACES_SYSTEM: &str = "You pick the lines of code a description is about. You get the description \
and numbered lines (place and code). Answer with the best ones first, at most 8, one per line as \
`<number> | <what the line does, in a few plain words>`, and nothing else.";

/// The question: the description, then `hits` numbered ("gutter.rs:52 cx.update(…)").
pub fn places_prompt(description: &str, hits: &[(String, String)]) -> String {
    let mut prompt = format!("The description: {description}\n\nLines:\n");
    for (id, (place, text)) in hits.iter().enumerate() {
        prompt.push_str(&format!("{id}. {place} {}\n", text.trim()));
    }
    prompt
}

/// The model's places: (line number in the question, what it does), best
/// first, each once; lines that don't read are left out.
pub fn parse_places(answer: &str, count: usize) -> Vec<(usize, String)> {
    let mut places: Vec<(usize, String)> = Vec::new();
    for line in answer.lines() {
        let line = line.trim().trim_start_matches(['-', '*', '•']).trim();
        let Some((id, why)) = line.split_once(['|', ':']) else {
            continue;
        };
        let Ok(id) = id.trim().trim_end_matches('.').parse::<usize>() else {
            continue;
        };
        if id >= count || places.iter().any(|(known, _)| *known == id) {
            continue;
        }
        places.push((id, why.trim().trim_matches('`').to_owned()));
        if places.len() == PLACES {
            break;
        }
    }
    places
}

#[cfg(test)]
mod tests {
    use super::*;

    fn re(query: &str, options: Options) -> Regex {
        matcher(query, options).unwrap().unwrap()
    }

    #[test]
    fn the_places_read_best_first_once_each() {
        let answer = "2 | Calls the redraw after edits settle\n0 | The redraw itself\n2 | again\n9 | out of range\nnoise";
        assert_eq!(parse_places(answer, 3), [(2, "Calls the redraw after edits settle".to_owned()), (0, "The redraw itself".to_owned())]);
    }

    #[test]
    fn plain_text_is_not_a_pattern_and_ignores_case() {
        let re = re("a.b(", Options::default());
        assert!(re.is_match("x A.B( y"));
        assert!(!re.is_match("axb("));
    }

    #[test]
    fn case_and_whole_word_narrow_the_match() {
        let options = Options { case: true, word: true, regex: false };
        let re = re("debounce", options);
        assert!(re.is_match("let debounce = 1;"));
        assert!(!re.is_match("let Debounce = 1;"));
        assert!(!re.is_match("debounce_ms"));
    }

    #[test]
    fn a_bad_regular_expression_says_why_and_empty_matches_nothing() {
        let options = Options { regex: true, ..Options::default() };
        assert!(matcher("(open", options).is_err());
        assert!(matches!(matcher("", options), Ok(None)));
    }

    #[test]
    fn hits_are_lines_with_matches_without_their_indent() {
        let text = "fn a() {\n    let debounce = x.debounce;\n}\r\n  // debounce\n";
        let hits = find_in_text(text, &re("debounce", Options::default()));
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].line, 2);
        assert_eq!(hits[0].column, 9);
        assert_eq!(hits[0].preview, "let debounce = x.debounce;");
        assert_eq!(hits[0].ranges, vec![4..12, 17..25]);
        assert_eq!(hits[0].matches, 2);
        assert_eq!(hits[1].line, 4);
        assert_eq!(&hits[1].preview[hits[1].ranges[0].clone()], "debounce");
    }

    #[test]
    fn a_long_line_is_cut_around_its_first_match() {
        let line = format!("{}needle{}", "x".repeat(300), "y".repeat(300));
        let hits = find_in_text(&line, &re("needle", Options::default()));
        let hit = &hits[0];
        assert!(hit.preview.starts_with('…') && hit.preview.ends_with('…'));
        assert_eq!(&hit.preview[hit.ranges[0].clone()], "needle");
        assert_eq!(hit.column, 301);
    }

    #[test]
    fn the_scope_takes_a_folder_and_its_globs() {
        let scope = Scope {
            folder: Some("crates/dove-git".into()),
            include: globs("*.rs").unwrap(),
            exclude: globs("tests").unwrap(),
            hidden: globs("gen").unwrap(),
        };
        assert!(!scope.takes("crates/dove-git/src/gen/a.rs"));
        assert!(scope.takes("crates/dove-git/src/gutter.rs"));
        assert!(!scope.takes("crates/dove-gitx/src/a.rs"));
        assert!(!scope.takes("crates/dove-git/README.md"));
        assert!(!scope.takes("crates/dove-git/tests/gutter.rs"));
        assert_eq!(globs(" , ").unwrap().map(|set| set.len()), None);
    }

    #[test]
    fn skipped_folders_are_the_top_ones_nothing_indexed_is_in() {
        let listing: Vec<String> = ["crates", "target", ".git", "node_modules", "docs"].map(String::from).to_vec();
        let files: Vec<String> = ["crates/a.rs", "docs/b.md", "docsx.md"].map(String::from).to_vec();
        assert_eq!(skipped_folders(&listing, &files), vec!["target", "node_modules"]);
    }

    #[test]
    fn a_search_reports_matching_files_and_stops_when_cancelled() {
        let dir = std::env::temp_dir().join(format!("dove-sidebar-find-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/a.rs"), "let debounce = 1;\n").unwrap();
        std::fs::write(dir.join("src/b.rs"), "nothing here\n").unwrap();
        std::fs::write(dir.join("bin.dat"), b"debounce\0\0").unwrap();
        let files: Vec<String> = ["bin.dat", "src/a.rs", "src/b.rs"].map(String::from).to_vec();
        let re = re("debounce", Options::default());
        let mut found = Vec::new();
        let mut done = false;
        search(&dir, &files, &Scope::default(), &re, &Arc::new(AtomicBool::new(false)), |batch| {
            found.extend(batch.found.into_iter().map(|file| file.relative));
            done |= batch.done;
            true
        });
        assert_eq!(found, vec!["src/a.rs"]);
        assert!(done);
        let mut reported = false;
        search(&dir, &files, &Scope::default(), &re, &Arc::new(AtomicBool::new(true)), |_| {
            reported = true;
            true
        });
        assert!(!reported);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_models_answer_becomes_searches_that_parse() {
        let answer = "```\n1. debounce\n- `on_save_only`\n* settled\\(\n(unclosed\nab\ndebounce\n```";
        assert_eq!(meaning_patterns(answer).unwrap(), ["debounce", "on_save_only", "settled\\("]);
        assert!(meaning_patterns("Sorry, I can't help with that.\n").is_ok());
        assert!(meaning_patterns("```\n```\n").is_err());
    }

    #[test]
    fn files_found_by_meaning_rank_by_the_searches_they_hold() {
        let hit = |preview: &str| Hit { line: 1, column: 1, preview: preview.into(), ranges: Vec::new(), matches: 1 };
        let file = |name: &str, lines: &[&str]| FileHits {
            path: PathBuf::from(name),
            relative: name.into(),
            hits: lines.iter().map(|line| hit(line)).collect(),
        };
        let patterns: Vec<Regex> = ["debounce", "settled", "timer"].iter().map(|p| any_of(&[p.to_string()]).unwrap()).collect();
        let mut files = vec![
            file("timers.rs", &["timer", "timer", "timer", "timer"]),
            file("watch.rs", &["edits.settled(debounce)"]),
            file("gutter.rs", &["let debounce", "settled"]),
            file("cfg.rs", &["Debounce"]),
        ];
        rank_by_meaning(&mut files, &patterns);
        let order: Vec<&str> = files.iter().map(|file| file.relative.as_str()).collect();
        assert_eq!(order, ["gutter.rs", "watch.rs", "cfg.rs", "timers.rs"]);
        assert!(any_of(&["a(".into()]).is_err());
        let prompt = meaning_prompt("where edits wait", Some("crates/dove-git"), &["a.rs".into(), "b.rs".into()]);
        assert!(prompt.contains("the folder crates/dove-git") && prompt.contains("a.rs\nb.rs"));
    }

    #[test]
    fn a_match_starting_in_a_crlf_line_ending_does_not_crash() {
        for pattern in [r"\n", r"\n\s*\n", r"\r", r"\r\n", r"o\r\n\r"] {
            let hits = find_in_text("foo\r\n\r\nbar\r\n", &re(pattern, Options { regex: true, ..Options::default() }));
            assert_eq!(hits[0].line, 1, "{pattern}");
            assert_eq!(hits[0].preview, "foo", "{pattern}");
            assert!(hits.iter().all(|hit| hit.ranges.iter().all(|range| range.end <= hit.preview.len())), "{pattern}");
        }
        let any = any_of(&[r"\n".to_owned()]).unwrap();
        assert_eq!(find_in_text("foo\r\nbar\r\n", &any)[0].preview, "foo");
    }

    #[test]
    fn crlf_is_one_line_ending_for_a_pattern() {
        let regex = Options { regex: true, ..Options::default() };
        let text = "foo  \r\nbar\r\nbaz";
        let lines = |pattern: &str| find_in_text(text, &re(pattern, regex)).iter().map(|hit| hit.line).collect::<Vec<_>>();
        assert_eq!(lines("bar$"), [2]);
        assert_eq!(lines(r"\s+$"), [1]);
        let hits = find_in_text(text, &re("ba.*", regex));
        let ranges: Vec<Vec<(usize, usize)>> = hits.iter().map(|hit| hit.ranges.iter().map(|range| (range.start, range.end)).collect()).collect();
        assert_eq!(ranges, [[(0, 3)], [(0, 3)]]);
        assert_eq!(find_in_text(text, &any_of(&["bar$".to_owned()]).unwrap()).len(), 1);
    }
}
