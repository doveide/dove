//! Line diffs: the shortest edit script between two texts (Myers' greedy
//! algorithm over interned lines), with common ends trimmed first and the
//! search abandoned past [`MAX_EDIT_DISTANCE`], where the rest of the middle
//! counts as one replacement.
//!
//! A line is a `\n`-terminated piece; an unterminated last piece is a line
//! too, and differs from the same text with its newline. The empty
//! remainder after a final newline is not a line.

use std::collections::HashMap;

/// Edits past which the diff stops searching.
pub const MAX_EDIT_DISTANCE: usize = 2048;

/// A run of lines that stayed (`added == removed == false`), were added or
/// were removed. Within one change, removals come before additions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Run {
    pub count: u32,
    pub added: bool,
    pub removed: bool,
}

impl Run {
    pub fn is_kept(&self) -> bool {
        !self.added && !self.removed
    }
}

/// The lines of `text`, terminators included.
pub fn lines(text: &str) -> Vec<&str> {
    text.split_inclusive('\n').collect()
}

/// The runs turning `old` into `new`.
pub fn line_runs(old: &str, new: &str) -> Vec<Run> {
    let old = lines(old);
    let new = lines(new);
    let (a, b) = intern(&old, &new);
    runs(&a, &b)
}

/// For each line of `old` (index 0 = line 1), the 1-based number of the same
/// unchanged line in `new`, or `None` where it was removed or replaced.
pub fn old_to_new(old: &str, new: &str) -> Vec<Option<u32>> {
    let mut map = Vec::new();
    let mut new_line = 0u32;
    for run in line_runs(old, new) {
        if run.removed {
            map.extend(std::iter::repeat_n(None, run.count as usize));
        } else if run.added {
            new_line += run.count;
        } else {
            for _ in 0..run.count {
                new_line += 1;
                map.push(Some(new_line));
            }
        }
    }
    map
}

fn intern<'a>(old: &[&'a str], new: &[&'a str]) -> (Vec<u32>, Vec<u32>) {
    let mut ids: HashMap<&'a str, u32> = HashMap::with_capacity(old.len() + new.len());
    let mut id = |line: &'a str| -> u32 {
        let next = ids.len() as u32;
        *ids.entry(line).or_insert(next)
    };
    let a = old.iter().map(|line| id(line)).collect();
    let b = new.iter().map(|line| id(line)).collect();
    (a, b)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Op {
    Keep,
    Remove,
    Add,
}

/// Runs over interned line ids.
pub fn runs(a: &[u32], b: &[u32]) -> Vec<Run> {
    let prefix = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let a_rest = &a[prefix..];
    let b_rest = &b[prefix..];
    let suffix = a_rest.iter().rev().zip(b_rest.iter().rev()).take_while(|(x, y)| x == y).count();
    let a_mid = &a_rest[..a_rest.len() - suffix];
    let b_mid = &b_rest[..b_rest.len() - suffix];

    let mut ops = Vec::with_capacity(a.len() + b.len());
    ops.extend(std::iter::repeat_n(Op::Keep, prefix));
    match myers(a_mid, b_mid) {
        Some(middle) => ops.extend(middle),
        None => {
            ops.extend(std::iter::repeat_n(Op::Remove, a_mid.len()));
            ops.extend(std::iter::repeat_n(Op::Add, b_mid.len()));
        }
    }
    ops.extend(std::iter::repeat_n(Op::Keep, suffix));
    group(&ops)
}

/// Runs from a sequence of ops; inside each change removals go first.
fn group(ops: &[Op]) -> Vec<Run> {
    let mut out: Vec<Run> = Vec::new();
    let mut at = 0;
    while at < ops.len() {
        if ops[at] == Op::Keep {
            let start = at;
            while at < ops.len() && ops[at] == Op::Keep {
                at += 1;
            }
            out.push(Run { count: (at - start) as u32, added: false, removed: false });
            continue;
        }
        let (mut removed, mut added) = (0u32, 0u32);
        while at < ops.len() && ops[at] != Op::Keep {
            match ops[at] {
                Op::Remove => removed += 1,
                _ => added += 1,
            }
            at += 1;
        }
        if removed > 0 {
            out.push(Run { count: removed, added: false, removed: true });
        }
        if added > 0 {
            out.push(Run { count: added, added: true, removed: false });
        }
    }
    out
}

/// The shortest edit script, or `None` past [`MAX_EDIT_DISTANCE`]. Keeps the
/// frontier of every round (O(D²) memory) to walk back the path.
fn myers(a: &[u32], b: &[u32]) -> Option<Vec<Op>> {
    let (n, m) = (a.len() as isize, b.len() as isize);
    if n == 0 || m == 0 {
        let mut ops = vec![Op::Remove; a.len()];
        ops.extend(std::iter::repeat_n(Op::Add, b.len()));
        return Some(ops);
    }
    let limit = (n + m).min(MAX_EDIT_DISTANCE as isize);
    let offset = limit + 1;
    let mut v = vec![0isize; (2 * offset + 1) as usize];
    let mut trace: Vec<Vec<isize>> = Vec::new();
    for d in 0..=limit {
        trace.push(v[(offset - d) as usize..=(offset + d) as usize].to_vec());
        let mut k = -d;
        while k <= d {
            let at = (offset + k) as usize;
            let mut x = if k == -d || (k != d && v[at - 1] < v[at + 1]) { v[at + 1] } else { v[at - 1] + 1 };
            let mut y = x - k;
            while x < n && y < m && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            v[at] = x;
            if x >= n && y >= m {
                return Some(backtrack(&trace, n, m));
            }
            k += 2;
        }
    }
    None
}

fn backtrack(trace: &[Vec<isize>], n: isize, m: isize) -> Vec<Op> {
    let mut ops = Vec::new();
    let (mut x, mut y) = (n, m);
    for d in (1..trace.len() as isize).rev() {
        let frontier = &trace[d as usize];
        let get = |k: isize| frontier[(k + d) as usize];
        let k = x - y;
        let down = k == -d || (k != d && get(k - 1) < get(k + 1));
        let prev_k = if down { k + 1 } else { k - 1 };
        let prev_x = get(prev_k);
        let prev_y = prev_x - prev_k;
        let (edge_x, edge_y) = if down { (prev_x, prev_x - k) } else { (prev_x + 1, prev_x + 1 - k) };
        while x > edge_x && y > edge_y {
            ops.push(Op::Keep);
            x -= 1;
            y -= 1;
        }
        ops.push(if down { Op::Add } else { Op::Remove });
        x = prev_x;
        y = prev_y;
    }
    while x > 0 && y > 0 {
        ops.push(Op::Keep);
        x -= 1;
        y -= 1;
    }
    ops.reverse();
    ops
}
