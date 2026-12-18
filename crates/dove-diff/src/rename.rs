//! Which deleted file became which added file.

use std::collections::HashMap;

use crate::fnv1a;
use crate::lines::LineIndex;

/// The similarity git asks for by default before it calls a deleted file and
/// an added file a rename.
pub const RENAME_THRESHOLD: f32 = 0.5;

/// Past this many deleted × added files that are not exact copies, only
/// files with the same name are compared line by line.
const COMPARE_LIMIT: usize = 10_000;

/// A file of a change set: its path and its text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileText<'a> {
    /// The path, with `/` or `\` separators.
    pub path: &'a str,
    /// The file's text.
    pub text: &'a str,
}

/// A deleted file and the added file it most likely became.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rename {
    /// The index of the deleted file.
    pub from: usize,
    /// The index of the added file.
    pub to: usize,
    /// How alike the two are, from the threshold up to 1.0 for an exact
    /// copy: the lines they share over the lines of the longer one, blank
    /// lines aside.
    pub similarity: f32,
}

/// The renames found among deleted and added files.
#[derive(Clone, Debug, PartialEq)]
pub struct Renames {
    /// The pairs, in the order of the deleted files. Every deleted file and
    /// every added file is in at most one.
    pub pairs: Vec<Rename>,
    /// Whether every deleted file was compared with every added one. `false`
    /// when there were too many and only exact copies and files that kept
    /// their name were considered.
    pub exhaustive: bool,
}

/// Pair deleted files with the added files they were renamed to.
///
/// Exact copies pair first (an empty file is never a copy of another). The
/// rest pair by shared lines, best match first, when their similarity is at
/// least `threshold`; [`RENAME_THRESHOLD`] is git's default. Where a file has
/// several equally good partners, one that kept its file name wins.
pub fn find_renames(deleted: &[FileText<'_>], added: &[FileText<'_>], threshold: f32) -> Renames {
    let mut to_of = vec![None; deleted.len()];
    let mut taken = vec![false; added.len()];

    // Exact copies, by content.
    let mut by_content: HashMap<&str, Vec<usize>> = HashMap::new();
    for (index, file) in deleted.iter().enumerate() {
        if !file.text.is_empty() {
            by_content.entry(file.text).or_default().push(index);
        }
    }
    for (to, file) in added.iter().enumerate() {
        let Some(candidates) = by_content.get_mut(file.text) else {
            continue;
        };
        let same_name = candidates.iter().position(|&from| name(deleted[from].path) == name(file.path));
        let Some(position) = same_name.or((!candidates.is_empty()).then_some(0)) else {
            continue;
        };
        to_of[candidates.remove(position)] = Some((to, 1.0));
        taken[to] = true;
    }

    // The rest, by the lines they share. Hash each file lazily so when
    // `!exhaustive`, files with no same-name partner are never hashed.
    let old_left: Vec<usize> = (0..deleted.len()).filter(|&from| to_of[from].is_none()).collect();
    let new_left: Vec<usize> = (0..added.len()).filter(|&to| !taken[to]).collect();
    let exhaustive = old_left.len().saturating_mul(new_left.len()) <= COMPARE_LIMIT;
    let mut old_lines: Vec<Option<Vec<u64>>> = vec![None; old_left.len()];
    let mut new_lines: Vec<Option<Vec<u64>>> = vec![None; new_left.len()];
    let mut candidates: Vec<(f32, bool, usize, usize)> = Vec::new();
    for (old_at, &from) in old_left.iter().enumerate() {
        for (new_at, &to) in new_left.iter().enumerate() {
            let same_name = name(deleted[from].path) == name(added[to].path);
            if !exhaustive && !same_name {
                continue;
            }
            let a = old_lines[old_at].get_or_insert_with(|| line_set(deleted[from].text));
            let b = new_lines[new_at].get_or_insert_with(|| line_set(added[to].text));
            let longer = a.len().max(b.len());
            // The shorter file cannot share more lines than it has.
            if longer == 0 || (a.len().min(b.len()) as f32) < threshold * longer as f32 {
                continue;
            }
            let similarity = shared(a, b) as f32 / longer as f32;
            if similarity >= threshold {
                candidates.push((similarity, same_name, from, to));
            }
        }
    }
    candidates.sort_by(|a, b| b.0.total_cmp(&a.0).then(b.1.cmp(&a.1)).then(a.2.cmp(&b.2)).then(a.3.cmp(&b.3)));
    for (similarity, _, from, to) in candidates {
        if to_of[from].is_none() && !taken[to] {
            to_of[from] = Some((to, similarity));
            taken[to] = true;
        }
    }

    let pairs = to_of.iter().enumerate().filter_map(|(from, pair)| pair.map(|(to, similarity)| Rename { from, to, similarity })).collect();
    Renames { pairs, exhaustive }
}

/// The file name of a path.
fn name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// The hashes of a text's non-blank lines, sorted. Line endings and the
/// whitespace around a line are left out, so a file that was re-indented or
/// had its line endings changed on the way still matches.
fn line_set(text: &str) -> Vec<u64> {
    let lines = LineIndex::new(text);
    let mut hashes: Vec<u64> = (0..lines.len())
        .map(|line| lines.line(text, line).trim())
        .filter(|line| !line.is_empty())
        .map(|line| fnv1a(0, line.as_bytes()))
        .collect();
    hashes.sort_unstable();
    hashes
}

/// How many entries two sorted lists share, counting repeats as often as
/// both have them.
fn shared(a: &[u64], b: &[u64]) -> usize {
    let (mut i, mut j, mut count) = (0, 0, 0);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                count += 1;
                i += 1;
                j += 1;
            }
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn file<'a>(path: &'a str, text: &'a str) -> FileText<'a> {
        FileText { path, text }
    }

    fn body(seed: usize, lines: usize) -> String {
        (0..lines).map(|line| format!("fn item_{seed}_{line}() {{ work({line}); }}\n")).collect()
    }

    #[test]
    fn exact_copies_pair_first_and_prefer_the_same_name() {
        let text = body(1, 10);
        let deleted = [file("a/util.rs", &text), file("a/other.rs", &text)];
        let added = [file("b/other.rs", &text), file("b/util.rs", &text)];
        let renames = find_renames(&deleted, &added, RENAME_THRESHOLD);
        assert!(renames.exhaustive);
        assert_eq!(renames.pairs, [Rename { from: 0, to: 1, similarity: 1.0 }, Rename { from: 1, to: 0, similarity: 1.0 }]);
    }

    #[test]
    fn edited_files_pair_by_shared_lines_above_the_threshold() {
        let original = body(1, 20);
        let edited = original.replace("work(3)", "work(33)").replace("work(7)", "work(77)") + "fn extra() {}\n";
        let (unrelated, brand_new) = (body(2, 20), body(3, 20));
        let deleted = [file("src/old_name.rs", &original), file("src/gone.rs", &unrelated)];
        let added = [file("src/brand_new.rs", &brand_new), file("src/new_name.rs", &edited)];
        let renames = find_renames(&deleted, &added, RENAME_THRESHOLD);
        assert_eq!(renames.pairs.len(), 1);
        let rename = renames.pairs[0];
        assert_eq!((rename.from, rename.to), (0, 1));
        // 18 of the 20 original lines survive in a file of 21.
        assert!((rename.similarity - 18.0 / 21.0).abs() < 1e-6);

        // A stricter threshold rejects the same pair.
        assert!(find_renames(&deleted, &added, 0.9).pairs.is_empty());
    }

    #[test]
    fn each_file_is_used_once_and_the_best_match_wins() {
        let original = body(1, 20);
        let close = original.replace("work(1)", "work(100)").replace("work(2)", "work(200)");
        let closer = original.clone() + "// one more line\n";
        let deleted = [file("a.rs", &original)];
        let added = [file("b.rs", &close), file("c.rs", &closer)];
        let renames = find_renames(&deleted, &added, RENAME_THRESHOLD);
        assert_eq!(renames.pairs.len(), 1);
        assert_eq!(renames.pairs[0].to, 1);
    }

    #[test]
    fn line_endings_and_indentation_do_not_hide_a_rename() {
        let original = body(1, 12);
        let converted = original.replace('\n', "\r\n").replace("fn item", "    fn item");
        let renames = find_renames(&[file("a.rs", &original)], &[file("b.rs", &converted)], RENAME_THRESHOLD);
        assert_eq!(renames.pairs, [Rename { from: 0, to: 0, similarity: 1.0 }]);
    }

    #[test]
    fn empty_and_blank_files_are_never_renames() {
        let renames =
            find_renames(&[file("a.txt", ""), file("b.txt", "\n\n")], &[file("c.txt", ""), file("d.txt", "\n\n\n")], RENAME_THRESHOLD);
        assert!(renames.pairs.is_empty());
    }

    #[test]
    fn a_huge_set_compares_only_files_that_kept_their_name() {
        let texts: Vec<String> = (0..120).map(|seed| body(seed, 6)).collect();
        let edited: Vec<String> = texts.iter().map(|text| text.clone() + "// moved\n").collect();
        let old_paths: Vec<String> = (0..120).map(|n| format!("old/file_{n}.rs")).collect();
        // Files 0..60 keep their name in a new directory; the rest are renamed outright.
        let new_paths: Vec<String> =
            (0..120).map(|n| if n < 60 { format!("new/file_{n}.rs") } else { format!("new/renamed_{n}.rs") }).collect();
        let deleted: Vec<FileText> = old_paths.iter().zip(&texts).map(|(path, text)| file(path, text)).collect();
        let added: Vec<FileText> = new_paths.iter().zip(&edited).map(|(path, text)| file(path, text)).collect();
        let renames = find_renames(&deleted, &added, RENAME_THRESHOLD);
        assert!(!renames.exhaustive);
        assert_eq!(renames.pairs.len(), 60);
        assert!(renames.pairs.iter().all(|rename| rename.from == rename.to && rename.from < 60));
    }
}
