//! What the profiler shows, computed from a [`Profile`]: the call tree (top
//! down and bottom up), the flame graph's bars, each function's self and
//! total time, a function's hot lines, the timeline and the difference
//! between two runs.
//!
//! Everything starts from [`StackWeights`]: the weight of each stack over
//! the samples in view (a time range of the timeline, one thread), so the
//! rest walks distinct stacks rather than every sample.

use std::collections::HashMap;

use crate::model::Profile;

/// Which samples are in view.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Filter {
    /// Nanoseconds since the start, `start..end`.
    pub range: Option<(f64, f64)>,
    pub thread: Option<u32>,
}

/// The weight and sample count of each stack over the samples in view.
pub struct StackWeights {
    pub weight: Vec<f64>,
    pub count: Vec<u32>,
    /// The weight of every sample in view.
    pub total: f64,
    pub samples: u32,
}

impl StackWeights {
    pub fn new(profile: &Profile, filter: &Filter) -> Self {
        let mut weight = vec![0.; profile.stacks.len()];
        let mut count = vec![0; profile.stacks.len()];
        let mut total = 0.;
        let mut samples = 0;
        for sample in &profile.samples {
            if filter.thread.is_some_and(|thread| thread != sample.thread) {
                continue;
            }
            if let Some((start, end)) = filter.range
                && sample.time.is_finite()
                && (sample.time < start || sample.time >= end)
            {
                continue;
            }
            weight[sample.stack as usize] += sample.weight;
            count[sample.stack as usize] += 1;
            total += sample.weight;
            samples += 1;
        }
        Self {
            weight,
            count,
            total,
            samples,
        }
    }

    /// The stacks that have samples, in index order.
    fn weighted(&self) -> impl Iterator<Item = (usize, f64)> + '_ {
        self.weight.iter().copied().enumerate().filter(|(_, weight)| *weight > 0.)
    }
}

/// The call tree's root: all samples.
pub const ROOT: u32 = 0;

/// A call tree node: a function, reached by the path of its ancestors.
#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    /// `None` for the root.
    pub func: Option<u32>,
    pub parent: Option<u32>,
    pub depth: u32,
    /// The weight of samples in this node and below.
    pub total: f64,
    /// The weight of samples that ended here.
    pub self_weight: f64,
    pub samples: u32,
    /// Heaviest first.
    pub children: Vec<u32>,
}

/// A call tree: functions merged by their path from the root (top down), or
/// from the leaf (bottom up: a node's children are its callers).
#[derive(Clone, Debug)]
pub struct CallTree {
    pub nodes: Vec<Node>,
    pub inverted: bool,
}

impl CallTree {
    fn with_root() -> (Vec<Node>, HashMap<(u32, u32), u32>) {
        let root = Node {
            func: None,
            parent: None,
            depth: 0,
            total: 0.,
            self_weight: 0.,
            samples: 0,
            children: Vec::new(),
        };
        (vec![root], HashMap::new())
    }

    fn child(nodes: &mut Vec<Node>, index: &mut HashMap<(u32, u32), u32>, parent: u32, func: u32) -> u32 {
        *index.entry((parent, func)).or_insert_with(|| {
            let id = nodes.len() as u32;
            let depth = nodes[parent as usize].depth + 1;
            nodes.push(Node {
                func: Some(func),
                parent: Some(parent),
                depth,
                total: 0.,
                self_weight: 0.,
                samples: 0,
                children: Vec::new(),
            });
            nodes[parent as usize].children.push(id);
            id
        })
    }

    fn sort_children(nodes: &mut [Node]) {
        for at in 0..nodes.len() {
            let mut children = std::mem::take(&mut nodes[at].children);
            children.sort_by(|a, b| nodes[*b as usize].total.total_cmp(&nodes[*a as usize].total));
            nodes[at].children = children;
        }
    }

    /// Top down: the root's children are where threads start.
    pub fn top_down(profile: &Profile, weights: &StackWeights) -> Self {
        // Stacks with samples, or with descendants that have some.
        let mut live: Vec<bool> = weights.weight.iter().map(|weight| *weight > 0.).collect();
        for at in (0..profile.stacks.len()).rev() {
            if live[at]
                && let Some(parent) = profile.stacks[at].parent
            {
                live[parent as usize] = true;
            }
        }
        let (mut nodes, mut index) = Self::with_root();
        let mut node_of = vec![ROOT; profile.stacks.len()];
        for (at, stack) in profile.stacks.iter().enumerate() {
            if !live[at] {
                continue;
            }
            let parent = stack.parent.map_or(ROOT, |parent| node_of[parent as usize]);
            let func = profile.frames[stack.frame as usize].func;
            let node = Self::child(&mut nodes, &mut index, parent, func);
            node_of[at] = node;
            nodes[node as usize].self_weight += weights.weight[at];
            nodes[node as usize].samples += weights.count[at];
        }
        // Children come after their parents: add totals from the end.
        for node in &mut nodes {
            node.total = node.self_weight;
        }
        for at in (1..nodes.len()).rev() {
            let (total, samples) = (nodes[at].total, nodes[at].samples);
            let parent = nodes[at].parent.expect("non-root node") as usize;
            nodes[parent].total += total;
            nodes[parent].samples += samples;
        }
        nodes[0].samples = weights.samples;
        Self::sort_children(&mut nodes);
        Self { nodes, inverted: false }
    }

    /// Bottom up: the root's children are the functions samples ended in
    /// (their total is their self time); below each, who called it.
    pub fn bottom_up(profile: &Profile, weights: &StackWeights) -> Self {
        let (mut nodes, mut index) = Self::with_root();
        for (at, weight) in weights.weighted() {
            let count = weights.count[at];
            let mut node = ROOT;
            let mut stack = Some(at as u32);
            let mut first = true;
            while let Some(current) = stack {
                let entry = profile.stacks[current as usize];
                let func = profile.frames[entry.frame as usize].func;
                node = Self::child(&mut nodes, &mut index, node, func);
                let n = &mut nodes[node as usize];
                n.total += weight;
                n.samples += count;
                if first {
                    n.self_weight += weight;
                    first = false;
                }
                stack = entry.parent;
            }
        }
        nodes[0].total = weights.total;
        nodes[0].samples = weights.samples;
        Self::sort_children(&mut nodes);
        Self { nodes, inverted: true }
    }

    pub fn total(&self) -> f64 {
        self.nodes[ROOT as usize].total
    }

    /// The nodes from the root to `node`, both included.
    pub fn path(&self, node: u32) -> Vec<u32> {
        let mut path = vec![node];
        let mut at = node;
        while let Some(parent) = self.nodes[at as usize].parent {
            path.push(parent);
            at = parent;
        }
        path.reverse();
        path
    }

    /// The heaviest node of `func`.
    pub fn heaviest_of(&self, func: u32) -> Option<u32> {
        self.nodes
            .iter()
            .enumerate()
            .filter(|(_, node)| node.func == Some(func))
            .max_by(|a, b| a.1.total.total_cmp(&b.1.total))
            .map(|(at, _)| at as u32)
    }

    /// The node of `path` (functions from below the root), if the tree has it.
    pub fn find_path(&self, path: &[u32]) -> Option<u32> {
        let mut node = ROOT;
        for func in path {
            node = *self.nodes[node as usize]
                .children
                .iter()
                .find(|child| self.nodes[**child as usize].func == Some(*func))?;
        }
        Some(node)
    }

    /// The functions on the path to `node`, below the root.
    pub fn func_path(&self, node: u32) -> Vec<u32> {
        self.path(node).into_iter().filter_map(|node| self.nodes[node as usize].func).collect()
    }

    /// Where `node`'s bar starts and how wide it is in the unzoomed flame
    /// graph, as fractions of the root.
    pub fn span(&self, node: u32) -> (f64, f64) {
        let root = self.total();
        if root <= 0. {
            return (0., 1.);
        }
        let mut x = 0.;
        for pair in self.path(node).windows(2) {
            let (parent, child) = (pair[0], pair[1]);
            for &sibling in &self.nodes[parent as usize].children {
                if sibling == child {
                    break;
                }
                x += self.nodes[sibling as usize].total / root;
            }
        }
        (x, self.nodes[node as usize].total / root)
    }
}

/// One bar of the flame graph.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bar {
    pub node: u32,
    /// Rows from the root (0).
    pub depth: u32,
    /// Where it starts and how wide it is, as fractions of the graph's width.
    pub x: f64,
    pub width: f64,
}

/// The flame graph of `tree` zoomed to `focus`: the focus spans the width,
/// its ancestors run full width above it, and its descendants share its
/// width by weight, heaviest first. Bars narrower than `min_width` (a
/// fraction) are left out, with everything below them.
pub fn flame_bars(tree: &CallTree, focus: u32, min_width: f64) -> Vec<Bar> {
    let mut bars = Vec::new();
    for node in tree.path(focus) {
        bars.push(Bar {
            node,
            depth: tree.nodes[node as usize].depth,
            x: 0.,
            width: 1.,
        });
    }
    let focus_total = tree.nodes[focus as usize].total;
    if focus_total <= 0. {
        return bars;
    }
    let mut pending = vec![(focus, 0.)];
    while let Some((parent, x)) = pending.pop() {
        let mut cursor = x;
        for &child in &tree.nodes[parent as usize].children {
            let node = &tree.nodes[child as usize];
            let width = node.total / focus_total;
            if width < min_width {
                // Heaviest first: the rest are narrower still.
                break;
            }
            bars.push(Bar {
                node: child,
                depth: node.depth,
                x: cursor,
                width,
            });
            pending.push((child, cursor));
            cursor += width;
        }
    }
    bars
}

/// A function's self and total time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FuncStat {
    pub func: u32,
    pub self_weight: f64,
    /// The weight of samples it is anywhere in (once, however deep it
    /// recursed).
    pub total: f64,
    pub samples: u32,
}

/// Every function with samples, heaviest self time first.
pub fn func_stats(profile: &Profile, weights: &StackWeights) -> Vec<FuncStat> {
    let mut stats: Vec<FuncStat> = (0..profile.funcs.len() as u32)
        .map(|func| FuncStat {
            func,
            self_weight: 0.,
            total: 0.,
            samples: 0,
        })
        .collect();
    let mut seen = vec![usize::MAX; profile.funcs.len()];
    for (at, weight) in weights.weighted() {
        let count = weights.count[at];
        let leaf = profile.frames[profile.stacks[at].frame as usize].func as usize;
        stats[leaf].self_weight += weight;
        let mut stack = Some(at as u32);
        while let Some(current) = stack {
            let entry = profile.stacks[current as usize];
            let func = profile.frames[entry.frame as usize].func as usize;
            if seen[func] != at {
                seen[func] = at;
                stats[func].total += weight;
                stats[func].samples += count;
            }
            stack = entry.parent;
        }
    }
    stats.retain(|stat| stat.total > 0.);
    stats.sort_by(|a, b| b.self_weight.total_cmp(&a.self_weight).then(b.total.total_cmp(&a.total)));
    stats
}

/// The time spent on one line of a function.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LineStat {
    pub line: u32,
    /// Samples on the line, or in what it called.
    pub total: f64,
    /// Samples on the line itself.
    pub self_weight: f64,
}

/// The lines of `func` samples were on (in line order), and the function's
/// total time. Lines are counted once per sample, however deep the function
/// recursed.
pub fn func_lines(profile: &Profile, weights: &StackWeights, func: u32) -> (Vec<LineStat>, f64) {
    let mut lines: HashMap<u32, LineStat> = HashMap::new();
    let mut total = 0.;
    let mut seen: Vec<u32> = Vec::new();
    for (at, weight) in weights.weighted() {
        seen.clear();
        let mut leaf = true;
        let mut stack = Some(at as u32);
        while let Some(current) = stack {
            let entry = profile.stacks[current as usize];
            let frame = profile.frames[entry.frame as usize];
            if frame.func == func {
                if seen.is_empty() {
                    total += weight;
                }
                if frame.line > 0 && !seen.contains(&frame.line) {
                    seen.push(frame.line);
                    let stat = lines.entry(frame.line).or_insert(LineStat {
                        line: frame.line,
                        total: 0.,
                        self_weight: 0.,
                    });
                    stat.total += weight;
                    if leaf {
                        stat.self_weight += weight;
                    }
                } else if seen.is_empty() {
                    // Counted the function, with no line to put it on.
                    seen.push(0);
                }
            }
            leaf = false;
            stack = entry.parent;
        }
    }
    let mut lines: Vec<LineStat> = lines.into_values().collect();
    lines.sort_by_key(|stat| stat.line);
    (lines, total)
}

/// CPU over time in `buckets` equal slices of the recording, each relative
/// to the busiest (0..=1). Empty when samples carry no times.
pub fn timeline(profile: &Profile, buckets: usize, thread: Option<u32>) -> Vec<f32> {
    if !profile.has_times() || buckets == 0 || profile.duration <= 0. {
        return Vec::new();
    }
    let mut sums = vec![0f64; buckets];
    let scale = buckets as f64 / profile.duration;
    for sample in &profile.samples {
        if thread.is_some_and(|thread| thread != sample.thread) || !sample.time.is_finite() {
            continue;
        }
        let at = ((sample.time * scale) as usize).min(buckets - 1);
        sums[at] += sample.weight;
    }
    let max = sums.iter().copied().fold(0., f64::max);
    if max <= 0. {
        return vec![0.; buckets];
    }
    sums.into_iter().map(|sum| (sum / max) as f32).collect()
}

/// Each function's share of all samples (total time), by name, for
/// comparing runs whose tables differ.
pub fn shares_by_name(profile: &Profile, weights: &StackWeights) -> HashMap<String, f64> {
    let mut shares = HashMap::new();
    if weights.total <= 0. {
        return shares;
    }
    for stat in func_stats(profile, weights) {
        *shares.entry(profile.funcs[stat.func as usize].name.clone()).or_insert(0.) += stat.total / weights.total;
    }
    shares
}

/// The functions whose name contains `query` (case-insensitive).
pub fn search(profile: &Profile, query: &str) -> Vec<bool> {
    let query = query.trim().to_lowercase();
    profile
        .funcs
        .iter()
        .map(|func| !query.is_empty() && func.name.to_lowercase().contains(&query))
        .collect()
}

/// The weight of samples with a matching function anywhere in their stack.
pub fn matched_weight(profile: &Profile, weights: &StackWeights, matches: &[bool]) -> f64 {
    let mut has = vec![false; profile.stacks.len()];
    let mut total = 0.;
    // Parents come first, so a stack matches if its frame or parent does.
    for (at, stack) in profile.stacks.iter().enumerate() {
        let func = profile.frames[stack.frame as usize].func as usize;
        has[at] = matches.get(func).copied().unwrap_or(false) || stack.parent.is_some_and(|parent| has[parent as usize]);
        if has[at] {
            total += weights.weight[at];
        }
    }
    total
}

/// The leaf addresses samples were at, per module: what a disassembly view
/// overlays (`(module, address relative to the image base, weight)`).
pub fn leaf_addresses(profile: &Profile, weights: &StackWeights) -> Vec<(u32, u64, f64)> {
    let mut hits: HashMap<(u32, u64), f64> = HashMap::new();
    for (at, weight) in weights.weighted() {
        let frame = profile.frames[profile.stacks[at].frame as usize];
        let module = profile.funcs[frame.func as usize].module;
        if let (Some(module), Some(address)) = (module, frame.address) {
            *hits.entry((module, address)).or_insert(0.) += weight;
        }
    }
    let mut hits: Vec<(u32, u64, f64)> = hits.into_iter().map(|((module, address), weight)| (module, address, weight)).collect();
    hits.sort_by_key(|(module, address, _)| (*module, *address));
    hits
}

/// A duration for headers and tooltips: "3.7 s", "120 ms", "850 µs".
pub fn format_time(ns: f64) -> String {
    if ns >= 1e9 {
        format!("{:.1} s", ns / 1e9)
    } else if ns >= 1e6 {
        format!("{:.0} ms", ns / 1e6)
    } else if ns >= 1e3 {
        format!("{:.0} µs", ns / 1e3)
    } else {
        format!("{ns:.0} ns")
    }
}

/// A duration for the heat gutter: "3.7s", "120ms", "850µs".
pub fn format_time_compact(ns: f64) -> String {
    format_time(ns).replace(' ', "")
}

/// A share as a percentage: "9.8%", "0.04%" (small shares keep a digit).
pub fn format_percent(fraction: f64) -> String {
    let percent = fraction * 100.;
    if percent > 0. && percent < 0.1 {
        format!("{percent:.2}%")
    } else {
        format!("{percent:.1}%")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Builder, Source, Thread};

    /// main → a → c (3 ms), main → b → c (1 ms), main (1 ms), main → a (2 ms),
    /// and main → main (recursion, 1 ms), with lines.
    fn sample_profile() -> Profile {
        let mut b = Builder::new("t", Source::Samply, "cpu");
        let thread = b.thread(Thread::default());
        let main = b.func("main", None, 1, None);
        let a = b.func("a", None, 10, None);
        let bf = b.func("b", None, 20, None);
        let c = b.func("c", None, 30, None);
        let main1 = b.frame(main, 2, None);
        let main2 = b.frame(main, 3, None);
        let a1 = b.frame(a, 11, None);
        let a2 = b.frame(a, 12, None);
        let b1 = b.frame(bf, 21, None);
        let c1 = b.frame(c, 31, None);
        let mut t = 0.;
        let mut add = |b: &mut Builder, frames: &[u32], ms: f64| {
            let stack = b.stack_of(frames.iter().copied()).unwrap();
            b.sample(stack, t, ms * 1e6, thread);
            t += ms * 1e6;
        };
        add(&mut b, &[main1, a1, c1], 3.);
        add(&mut b, &[main2, b1, c1], 1.);
        add(&mut b, &[main1], 1.);
        add(&mut b, &[main1, a2], 2.);
        add(&mut b, &[main1, main2], 1.);
        b.finish()
    }

    fn names(profile: &Profile, tree: &CallTree, node: u32) -> Vec<(String, f64)> {
        tree.nodes[node as usize]
            .children
            .iter()
            .map(|child| {
                let n = &tree.nodes[*child as usize];
                (profile.funcs[n.func.unwrap() as usize].name.clone(), n.total / 1e6)
            })
            .collect()
    }

    #[test]
    fn top_down_merges_paths_and_sums_totals() {
        let profile = sample_profile();
        let weights = StackWeights::new(&profile, &Filter::default());
        let tree = CallTree::top_down(&profile, &weights);
        assert_eq!(tree.total(), 8e6);
        assert_eq!(names(&profile, &tree, ROOT), [("main".into(), 8.)]);
        let main = tree.nodes[ROOT as usize].children[0];
        assert_eq!(tree.nodes[main as usize].self_weight, 1e6);
        assert_eq!(names(&profile, &tree, main), [("a".into(), 5.), ("b".into(), 1.), ("main".into(), 1.)]);
        let a = tree.nodes[main as usize].children[0];
        assert_eq!(tree.nodes[a as usize].self_weight, 2e6);
        assert_eq!(names(&profile, &tree, a), [("c".into(), 3.)]);
        assert_eq!(tree.nodes[a as usize].depth, 2);
    }

    #[test]
    fn bottom_up_starts_at_leaves() {
        let profile = sample_profile();
        let weights = StackWeights::new(&profile, &Filter::default());
        let tree = CallTree::bottom_up(&profile, &weights);
        assert_eq!(
            names(&profile, &tree, ROOT),
            [("c".into(), 4.), ("main".into(), 2.), ("a".into(), 2.)]
        );
        let c = tree.nodes[ROOT as usize].children[0];
        assert_eq!(names(&profile, &tree, c), [("a".into(), 3.), ("b".into(), 1.)]);
    }

    #[test]
    fn flame_bars_split_the_width_by_weight() {
        let profile = sample_profile();
        let weights = StackWeights::new(&profile, &Filter::default());
        let tree = CallTree::top_down(&profile, &weights);
        let bars = flame_bars(&tree, ROOT, 0.);
        let bar = |name: &str, depth: u32| {
            *bars
                .iter()
                .find(|bar| {
                    bar.depth == depth
                        && tree.nodes[bar.node as usize].func.map(|f| profile.funcs[f as usize].name.as_str()) == Some(name)
                })
                .unwrap()
        };
        assert_eq!((bar("main", 1).x, bar("main", 1).width), (0., 1.));
        assert_eq!((bar("a", 2).x, bar("a", 2).width), (0., 5. / 8.));
        assert_eq!((bar("b", 2).x, bar("b", 2).width), (5. / 8., 1. / 8.));
        assert_eq!((bar("main", 2).x, bar("main", 2).width), (6. / 8., 1. / 8.));
        // c under b starts where b does.
        let under_b = bars
            .iter()
            .find(|bar| bar.depth == 3 && (bar.x - 5. / 8.).abs() < 1e-12)
            .unwrap();
        assert_eq!(under_b.width, 1. / 8.);
        // Narrow bars drop out.
        assert!(flame_bars(&tree, ROOT, 0.2).iter().all(|bar| bar.width >= 0.2));
        // b's bar sits after a's in the unzoomed graph.
        let b_node = tree.nodes[tree.nodes[ROOT as usize].children[0] as usize].children[1];
        assert_eq!(tree.span(b_node), (5. / 8., 1. / 8.));
        // Zoomed to a: its ancestors span the width, c fills 3/5 of a.
        let a = tree.nodes[tree.nodes[ROOT as usize].children[0] as usize].children[0];
        let zoomed = flame_bars(&tree, a, 0.);
        assert_eq!(zoomed.iter().filter(|bar| bar.width == 1.).count(), 3);
        assert!(zoomed.iter().any(|bar| bar.depth == 3 && bar.width == 3. / 5.));
    }

    #[test]
    fn func_stats_count_recursion_once() {
        let profile = sample_profile();
        let weights = StackWeights::new(&profile, &Filter::default());
        let stats = func_stats(&profile, &weights);
        let stat = |name: &str| *stats.iter().find(|stat| profile.funcs[stat.func as usize].name == name).unwrap();
        assert_eq!(profile.funcs[stats[0].func as usize].name, "c");
        assert_eq!(stat("c").self_weight, 4e6);
        assert_eq!(stat("main").total, 8e6);
        assert_eq!(stat("main").self_weight, 2e6);
        assert_eq!(stat("a").total, 5e6);
        assert_eq!(stat("main").samples, 5);
    }

    #[test]
    fn func_lines_split_time_by_line() {
        let profile = sample_profile();
        let weights = StackWeights::new(&profile, &Filter::default());
        let main = profile.funcs.iter().position(|func| func.name == "main").unwrap() as u32;
        let (lines, total) = func_lines(&profile, &weights, main);
        assert_eq!(total, 8e6);
        // Line 2: a→c, main itself, a; line 3: b→c and the recursion's leaf.
        assert_eq!(lines.iter().map(|l| (l.line, l.total / 1e6, l.self_weight / 1e6)).collect::<Vec<_>>(), [
            (2, 7., 1.),
            (3, 2., 1.)
        ]);
    }

    #[test]
    fn ranges_and_timeline_follow_sample_times() {
        let profile = sample_profile();
        let weights = StackWeights::new(&profile, &Filter {
            range: Some((0., 2.5e6)),
            thread: None,
        });
        assert_eq!(weights.total, 3e6);
        let line = timeline(&profile, 8, None);
        assert_eq!(line.len(), 8);
        assert!(line.iter().all(|v| (0. ..=1.).contains(v)));
        assert_eq!(line[0], 1.);
    }

    #[test]
    fn search_and_shares() {
        let profile = sample_profile();
        let weights = StackWeights::new(&profile, &Filter::default());
        let matches = search(&profile, "B");
        assert_eq!(matched_weight(&profile, &weights, &matches), 1e6);
        let shares = shares_by_name(&profile, &weights);
        assert_eq!(shares["a"], 5. / 8.);
    }

    #[test]
    fn formats() {
        assert_eq!(format_time(3.7e9), "3.7 s");
        assert_eq!(format_time(1.2e8), "120 ms");
        assert_eq!(format_time_compact(2e6), "2ms");
        assert_eq!(format_percent(0.098), "9.8%");
        assert_eq!(format_percent(0.0004), "0.04%");
    }
}
