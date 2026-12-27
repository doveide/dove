//! Content-addressed patch overlays with LCS 3-way hunk merge.
//!
//! Harvested from AgentSQL (`rd-agent-orchestration`) and integrated with
//! `dove-graph`'s multi-language dependency edges (`RepoGraph::file_deps`),
//! so parallel agent worktrees can be merged cleanly and fault-localized
//! without burning LLM tokens.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use super::index::RepoGraph;

/// One agent's patch: relative file path -> replacement bytes (`Some`) or
/// file deletion (`None`), plus the set of upstream patch IDs this patch
/// depends on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Patch {
    pub id: String,
    pub deps: BTreeSet<String>,
    pub files: BTreeMap<String, Option<Vec<u8>>>,
}

/// Content-addressed base snapshot plus a collection of named agent patches.
#[derive(Clone, Debug, Default)]
pub struct PatchStore {
    base: BTreeMap<String, Vec<u8>>,
    patches: BTreeMap<String, Patch>,
}

/// Result of merging a downward-closed ideal of patches onto `base`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeOutcome {
    pub files: BTreeMap<String, Vec<u8>>,
    /// Files where two patches edited overlapping lines incompatibly.
    pub conflicts: Vec<String>,
}

impl PatchStore {
    pub fn from_base(base: BTreeMap<String, Vec<u8>>) -> Self {
        Self { base, patches: BTreeMap::new() }
    }

    /// Snapshot files currently tracked by `graph` from `root`.
    pub fn snapshot_from_graph(root: &Path, graph: &RepoGraph) -> std::io::Result<Self> {
        let mut base = BTreeMap::new();
        for f in &graph.files {
            if let Ok(bytes) = std::fs::read(root.join(&f.rel_path)) {
                base.insert(f.rel_path.clone(), bytes);
            }
        }
        Ok(Self::from_base(base))
    }

    pub fn record(&mut self, patch: Patch) {
        self.patches.insert(patch.id.clone(), patch);
    }

    pub fn patches(&self) -> &BTreeMap<String, Patch> {
        &self.patches
    }

    /// Infer patch-to-patch dependencies automatically from `dove-graph`'s
    /// cross-file import graph (`file_deps`): if patch `A` edits file `f_a`
    /// which imports `f_b` edited by patch `B`, then `A` depends on `B`.
    pub fn infer_deps_from_graph(&mut self, graph: &RepoGraph) {
        let mut file_owners: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        for (pid, p) in &self.patches {
            for rel in p.files.keys() {
                file_owners.entry(rel.as_str()).or_default().push(pid.clone());
            }
        }
        let mut inferred: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for (pid, p) in &self.patches {
            let mut deps = p.deps.clone();
            for rel in p.files.keys() {
                if let Some(imports) = graph.file_deps.get(rel) {
                    for imp in imports {
                        if let Some(owners) = file_owners.get(imp.as_str()) {
                            for owner in owners {
                                if owner != pid {
                                    deps.insert(owner.clone());
                                }
                            }
                        }
                    }
                }
            }
            inferred.insert(pid.clone(), deps);
        }
        for (pid, deps) in inferred {
            if let Some(p) = self.patches.get_mut(&pid) {
                p.deps = deps;
            }
        }
    }

    /// Merge the selected subset of patch IDs onto `base` using 3-way line merge,
    /// handling both file replacements (`Some`) and deletions (`None`).
    pub fn apply_subset(&self, subset: &BTreeSet<String>) -> MergeOutcome {
        let mut files = self.base.clone();
        let mut conflicts = Vec::new();
        let mut by_file: BTreeMap<&str, Vec<Option<&[u8]>>> = BTreeMap::new();
        for pid in subset {
            if let Some(p) = self.patches.get(pid) {
                for (rel, change) in &p.files {
                    by_file.entry(rel.as_str()).or_default().push(change.as_deref());
                }
            }
        }
        for (rel, versions) in by_file {
            if versions.len() == 1 {
                match versions[0] {
                    Some(bytes) => {
                        files.insert(rel.to_owned(), bytes.to_vec());
                    }
                    None => {
                        files.remove(rel);
                    }
                }
                continue;
            }
            let base_opt = self.base.get(rel).map(Vec::as_slice);
            let has_delete = versions.iter().any(Option::is_none);
            if has_delete {
                let any_real_edit = versions.iter().flatten().any(|&bytes| Some(bytes) != base_opt);
                if any_real_edit {
                    conflicts.push(rel.to_owned());
                } else {
                    files.remove(rel);
                }
                continue;
            }
            let base_bytes = base_opt.unwrap_or(&[]);
            let mut present = versions.into_iter().flatten();
            let Some(first) = present.next() else {
                continue;
            };
            let mut acc = first.to_vec();
            let mut conflicted = false;
            for other in present {
                match merge_three_way(base_bytes, &acc, other) {
                    Some(merged) => acc = merged,
                    None => {
                        conflicted = true;
                        break;
                    }
                }
            }
            if conflicted {
                conflicts.push(rel.to_owned());
            } else {
                files.insert(rel.to_owned(), acc);
            }
        }
        MergeOutcome { files, conflicts }
    }
}

/// Deterministic line-based 3-way merge using LCS diff hunks against `base`.
/// Returns `Some(merged)` whenever edits from `left` and `right` touch disjoint
/// line spans (or make identical edits); returns `None` on incompatible overlaps.
pub fn merge_three_way(base: &[u8], left: &[u8], right: &[u8]) -> Option<Vec<u8>> {
    if left == right {
        return Some(left.to_vec());
    }
    if left == base {
        return Some(right.to_vec());
    }
    if right == base {
        return Some(left.to_vec());
    }
    let b_str = std::str::from_utf8(base).ok()?;
    let l_str = std::str::from_utf8(left).ok()?;
    let r_str = std::str::from_utf8(right).ok()?;

    let b_lines: Vec<&str> = split_lines_keep(b_str);
    let l_lines: Vec<&str> = split_lines_keep(l_str);
    let r_lines: Vec<&str> = split_lines_keep(r_str);

    let l_hunks = diff_hunks(&b_lines, &l_lines);
    let r_hunks = diff_hunks(&b_lines, &r_lines);

    // Combine hunks in base-line order, rejecting true overlaps with differing replacements.
    let mut out = String::new();
    let mut b_pos = 0usize;
    let (mut li, mut ri) = (0usize, 0usize);

    while li < l_hunks.len() || ri < r_hunks.len() {
        let pick_left = match (l_hunks.get(li), r_hunks.get(ri)) {
            (Some(l), Some(r)) => {
                if hunks_overlap(l, r) {
                    if l == r {
                        // Identical change on both sides: apply once.
                        for line in &b_lines[b_pos..l.base_start] {
                            out.push_str(line);
                        }
                        for line in &l.replacement {
                            out.push_str(line);
                        }
                        b_pos = l.base_end;
                        li += 1;
                        ri += 1;
                        continue;
                    }
                    return None;
                }
                l.base_start < r.base_start || (l.base_start == r.base_start && l.base_end <= r.base_end)
            }
            (Some(_), None) => true,
            (None, Some(_)) => false,
            (None, None) => break,
        };
        let h = if pick_left {
            let h = &l_hunks[li];
            li += 1;
            h
        } else {
            let h = &r_hunks[ri];
            ri += 1;
            h
        };
        if h.base_start < b_pos {
            return None;
        }
        for line in &b_lines[b_pos..h.base_start] {
            out.push_str(line);
        }
        for line in &h.replacement {
            out.push_str(line);
        }
        b_pos = h.base_end;
    }
    for line in &b_lines[b_pos..] {
        out.push_str(line);
    }
    Some(out.into_bytes())
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Hunk<'a> {
    base_start: usize,
    base_end: usize,
    replacement: Vec<&'a str>,
}

fn hunks_overlap(a: &Hunk<'_>, b: &Hunk<'_>) -> bool {
    if a.base_start == a.base_end && b.base_start == b.base_end {
        return a.base_start == b.base_start;
    }
    if a.base_start == a.base_end {
        return a.base_start > b.base_start && a.base_start < b.base_end;
    }
    if b.base_start == b.base_end {
        return b.base_start > a.base_start && b.base_start < a.base_end;
    }
    a.base_start < b.base_end && b.base_start < a.base_end
}

fn split_lines_keep(s: &str) -> Vec<&str> {
    if s.is_empty() {
        return Vec::new();
    }
    s.split_inclusive('\n').collect()
}

fn diff_hunks<'a>(base: &[&'a str], target: &[&'a str]) -> Vec<Hunk<'a>> {
    // Trim common leading and trailing unchanged lines so large files with localized edits
    // run LCS only on the modified middle span instead of allocating O(M*N) for the full file.
    let mut prefix = 0usize;
    let min_len = base.len().min(target.len());
    while prefix < min_len && base[prefix] == target[prefix] {
        prefix += 1;
    }
    let mut suffix = 0usize;
    let rem_base = base.len() - prefix;
    let rem_target = target.len() - prefix;
    let max_suffix = rem_base.min(rem_target);
    while suffix < max_suffix && base[base.len() - 1 - suffix] == target[target.len() - 1 - suffix] {
        suffix += 1;
    }

    let b_mid = &base[prefix..base.len() - suffix];
    let t_mid = &target[prefix..target.len() - suffix];
    if b_mid.is_empty() && t_mid.is_empty() {
        return Vec::new();
    }

    // Classic LCS dynamic programming table (line-level) over the trimmed middle span.
    let m = b_mid.len();
    let n = t_mid.len();
    let mut dp = vec![vec![0u32; n + 1]; m + 1];
    for i in (0..m).rev() {
        for j in (0..n).rev() {
            dp[i][j] = if b_mid[i] == t_mid[j] { dp[i + 1][j + 1] + 1 } else { dp[i + 1][j].max(dp[i][j + 1]) };
        }
    }
    // Walk matches to collect changed spans.
    let mut matches: Vec<(usize, usize)> = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < m && j < n {
        if b_mid[i] == t_mid[j] {
            matches.push((i, j));
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    matches.push((m, n));

    let mut hunks = Vec::new();
    let (mut bi, mut ti) = (0, 0);
    for (mb, mt) in matches {
        if bi < mb || ti < mt {
            hunks.push(Hunk { base_start: prefix + bi, base_end: prefix + mb, replacement: t_mid[ti..mt].to_vec() });
        }
        bi = mb + 1;
        ti = mt + 1;
    }
    hunks
}
