//! The commit graph's lane layout: which column every commit's dot sits in
//! and which line segments each row draws to connect commits to parents.
//!
//! Commits come in topological order (children before parents). Each lane
//! waits for one commit; a commit takes the lane (or lanes) waiting for it,
//! hands its first parent the same lane and opens new lanes for further
//! parents. Pinned chains (the checked-out branch's first-parent line and the
//! trunk's) keep a fixed lane at the left, so the stack and `main` read as
//! straight rails however the other branches weave around them.

use std::{collections::HashMap, hash::Hash};

/// One commit to lay out: its id and its parents' ids, first parent first.
#[derive(Clone, Debug)]
pub struct GraphCommit<K> {
    pub id: K,
    pub parents: Vec<K>,
}

/// A first-parent chain pinned to its own lane. The first pin gets lane 0,
/// the next lane 1, and so on.
#[derive(Clone, Debug)]
pub struct Pin<K> {
    pub chain: Vec<K>,
    /// Draw the lane from the top of the graph down to the chain's first
    /// commit, as a rail the chain continues (the trunk's).
    pub rail: bool,
}

/// Which part of a row a segment spans.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Span {
    /// Straight through the row, top to bottom, in lane `from` (= `to`).
    Full,
    /// From lane `from` at the row's top to lane `to` at its middle (the dot).
    Top,
    /// From lane `from` at the middle (the dot) to lane `to` at the bottom.
    Bottom,
}

/// A line drawn in one row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Segment {
    pub from: usize,
    pub to: usize,
    pub span: Span,
    /// Colour index: `0..pins` are the pins' colours, later numbers count
    /// up for each new branch lane.
    pub color: usize,
}

/// One row of the graph.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphRow {
    /// The lane the commit's dot sits in.
    pub lane: usize,
    pub color: usize,
    pub segments: Vec<Segment>,
    /// Lanes the row touches (the highest lane used, plus one).
    pub width: usize,
}

#[derive(Clone)]
struct Slot<K> {
    /// The commit this lane is waiting for.
    expect: K,
    color: usize,
    /// It waits for the commit as somebody's first parent.
    first: bool,
}

/// Lay `commits` (topological order) out in lanes. Parents missing from
/// `commits` keep their lane open to the bottom of the graph.
pub fn layout<K: Eq + Hash + Clone>(commits: &[GraphCommit<K>], pins: &[Pin<K>]) -> Vec<GraphRow> {
    let index: HashMap<&K, usize> = commits.iter().enumerate().map(|(ix, commit)| (&commit.id, ix)).collect();

    // Which pin each commit belongs to, and the rows each pin spans.
    let pin_count = pins.len();
    let mut pin_of: HashMap<&K, usize> = HashMap::new();
    let mut pin_first = vec![usize::MAX; pin_count];
    let mut pin_last: Vec<Option<usize>> = vec![None; pin_count];
    for (pin, chain) in pins.iter().enumerate() {
        for id in &chain.chain {
            let Some(&row) = index.get(id) else {
                continue;
            };
            if pin_of.contains_key(id) {
                continue;
            }
            pin_of.insert(id, pin);
            pin_first[pin] = pin_first[pin].min(row);
            pin_last[pin] = Some(pin_last[pin].map_or(row, |last: usize| last.max(row)));
        }
    }
    let reserved = |lane: usize, row: usize| lane < pin_count && pin_last[lane].is_some_and(|last| row <= last);

    let mut lanes: Vec<Option<Slot<K>>> = vec![None; pin_count];
    let mut next_color = pin_count;
    let mut rows = Vec::with_capacity(commits.len());

    for (row, commit) in commits.iter().enumerate() {
        let expecting: Vec<usize> = lanes
            .iter()
            .enumerate()
            .filter(|(_, slot)| slot.as_ref().is_some_and(|slot| slot.expect == commit.id))
            .map(|(lane, _)| lane)
            .collect();
        let pinned = pin_of.get(&commit.id).copied();
        let lane = pinned
            .or_else(|| {
                expecting
                    .iter()
                    .copied()
                    .find(|&lane| lanes[lane].as_ref().is_some_and(|slot| slot.first))
            })
            .or_else(|| expecting.first().copied())
            .unwrap_or_else(|| free_lane(&mut lanes, row, &reserved, None));
        let color = match pinned {
            Some(pin) => pin,
            None => match lanes.get(lane).and_then(Option::as_ref) {
                Some(slot) if slot.expect == commit.id => slot.color,
                _ => {
                    next_color += 1;
                    next_color - 1
                }
            },
        };

        let mut segments = Vec::with_capacity(lanes.len() + commit.parents.len() + 1);
        for (ix, slot) in lanes.iter().enumerate() {
            match slot {
                Some(slot) if slot.expect == commit.id => segments.push(Segment {
                    from: ix,
                    to: lane,
                    span: Span::Top,
                    color: slot.color,
                }),
                Some(slot) => segments.push(Segment {
                    from: ix,
                    to: ix,
                    span: Span::Full,
                    color: slot.color,
                }),
                // A pinned rail above its chain's first commit.
                None if ix < pin_count && pins[ix].rail && row < pin_first[ix] => segments.push(Segment {
                    from: ix,
                    to: ix,
                    span: Span::Full,
                    color: ix,
                }),
                None => {}
            }
        }
        // The rail runs into the chain's first commit from above.
        if let Some(pin) = pinned
            && pins[pin].rail
            && row == pin_first[pin]
            && row > 0
            && !expecting.contains(&lane)
        {
            segments.push(Segment {
                from: lane,
                to: lane,
                span: Span::Top,
                color: pin,
            });
        }
        for &ix in &expecting {
            lanes[ix] = None;
        }
        if lanes.len() <= lane {
            lanes.resize(lane + 1, None);
        }

        let mut parents = commit.parents.iter();
        if let Some(first) = parents.next() {
            lanes[lane] = Some(Slot {
                expect: first.clone(),
                color,
                first: true,
            });
            segments.push(Segment {
                from: lane,
                to: lane,
                span: Span::Bottom,
                color,
            });
        }
        for parent in parents {
            let waiting = lanes
                .iter()
                .position(|slot| slot.as_ref().is_some_and(|slot| slot.expect == *parent));
            let (target, target_color) = match waiting {
                Some(ix) => (ix, lanes[ix].as_ref().map_or(color, |slot| slot.color)),
                None => match pin_of.get(parent).copied() {
                    // Merging a pinned chain: join its lane, starting it if
                    // the chain has not reached this row yet.
                    Some(pin) if pin != lane => {
                        if lanes[pin].is_none() {
                            lanes[pin] = Some(Slot {
                                expect: parent.clone(),
                                color: pin,
                                first: false,
                            });
                        }
                        (pin, pin)
                    }
                    _ => {
                        let ix = free_lane(&mut lanes, row, &reserved, Some(lane));
                        let new_color = next_color;
                        next_color += 1;
                        lanes[ix] = Some(Slot {
                            expect: parent.clone(),
                            color: new_color,
                            first: false,
                        });
                        (ix, new_color)
                    }
                },
            };
            segments.push(Segment {
                from: lane,
                to: target,
                span: Span::Bottom,
                color: target_color,
            });
        }

        while lanes.len() > pin_count && lanes.last().is_some_and(Option::is_none) {
            lanes.pop();
        }
        let width = segments
            .iter()
            .map(|segment| segment.from.max(segment.to))
            .chain([lane])
            .max()
            .unwrap_or(0)
            + 1;
        rows.push(GraphRow {
            lane,
            color,
            segments,
            width,
        });
    }
    rows
}

/// The leftmost lane that is free (and not reserved for a pin) in `row`,
/// growing the lanes when none is. `taken` is a lane already claimed in
/// this row.
fn free_lane<K: Clone>(
    lanes: &mut Vec<Option<Slot<K>>>,
    row: usize,
    reserved: &impl Fn(usize, usize) -> bool,
    taken: Option<usize>,
) -> usize {
    let found = (0..lanes.len()).find(|&ix| lanes[ix].is_none() && !reserved(ix, row) && Some(ix) != taken);
    match found {
        Some(ix) => ix,
        None => {
            lanes.push(None);
            lanes.len() - 1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commit(id: &'static str, parents: &[&'static str]) -> GraphCommit<&'static str> {
        GraphCommit {
            id,
            parents: parents.to_vec(),
        }
    }

    fn has(row: &GraphRow, from: usize, to: usize, span: Span) -> bool {
        row.segments
            .iter()
            .any(|segment| segment.from == from && segment.to == to && segment.span == span)
    }

    #[test]
    fn linear_history_is_one_lane() {
        let commits = [commit("c", &["b"]), commit("b", &["a"]), commit("a", &[])];
        let rows = layout(&commits, &[]);
        assert!(rows.iter().all(|row| row.lane == 0 && row.width == 1));
        assert!(!has(&rows[0], 0, 0, Span::Top), "a tip has nothing above it");
        assert!(has(&rows[0], 0, 0, Span::Bottom));
        assert!(has(&rows[1], 0, 0, Span::Top) && has(&rows[1], 0, 0, Span::Bottom));
        assert!(!has(&rows[2], 0, 0, Span::Bottom), "a root has nothing below it");
        assert_eq!(rows[0].color, rows[2].color);
    }

    #[test]
    fn branch_and_merge_open_and_close_a_lane() {
        // m merges f into the line through b; f and b both come from a.
        let commits = [
            commit("m", &["b", "f"]),
            commit("f", &["a"]),
            commit("b", &["a"]),
            commit("a", &[]),
        ];
        let rows = layout(&commits, &[]);
        assert_eq!(rows[0].lane, 0);
        assert!(has(&rows[0], 0, 1, Span::Bottom), "the merge opens lane 1 for its second parent");
        assert_eq!(rows[1].lane, 1);
        assert_ne!(rows[1].color, rows[0].color);
        assert!(has(&rows[1], 0, 0, Span::Full), "lane 0 passes f by");
        assert_eq!(rows[2].lane, 0);
        assert!(has(&rows[2], 1, 1, Span::Full), "lane 1 passes b by");
        // At the fork point both lanes run into a; lane 1 curves into lane 0.
        assert_eq!(rows[3].lane, 0);
        assert!(has(&rows[3], 0, 0, Span::Top));
        assert!(has(&rows[3], 1, 0, Span::Top));
        assert_eq!(rows[3].width, 2);
    }

    #[test]
    fn freed_lanes_are_reused() {
        let commits = [
            commit("x", &["a"]),
            commit("y", &["a"]),
            commit("a", &["r"]),
            commit("z", &["r"]),
            commit("r", &[]),
        ];
        let rows = layout(&commits, &[]);
        assert_eq!(rows[0].lane, 0);
        assert_eq!(rows[1].lane, 1);
        assert_eq!(rows[2].lane, 0);
        // y's lane closed at a, so z reuses lane 1 rather than opening lane 2.
        assert_eq!(rows[3].lane, 1);
        assert!(rows.iter().all(|row| row.width <= 2));
    }

    #[test]
    fn pinned_chains_keep_their_lanes() {
        // The frame's shape: a stack (s3..s1) on main (m2, m1), a side
        // branch (f) forked from m1, and the trunk pinned as a rail.
        let commits = [
            commit("work", &["s3"]),
            commit("s3", &["s2"]),
            commit("s2", &["s1"]),
            commit("s1", &["m2"]),
            commit("f", &["m1"]),
            commit("m2", &["m1"]),
            commit("m1", &["m0"]),
            commit("m0", &[]),
        ];
        let pins = [
            Pin {
                chain: vec!["work", "s3", "s2", "s1"],
                rail: false,
            },
            Pin {
                chain: vec!["m2", "m1", "m0"],
                rail: true,
            },
        ];
        let rows = layout(&commits, &pins);
        for row in &rows[..4] {
            assert_eq!(row.lane, 0);
            assert_eq!(row.color, 0);
            assert!(has(row, 1, 1, Span::Full), "the trunk's rail runs past the stack");
        }
        assert!(!has(&rows[0], 0, 0, Span::Top));
        // The side branch opens past both pins.
        assert_eq!(rows[4].lane, 2);
        assert!(rows[4].color >= 2);
        // The stack's lane curves into main where it was based.
        assert_eq!(rows[5].lane, 1);
        assert_eq!(rows[5].color, 1);
        assert!(has(&rows[5], 0, 1, Span::Top));
        assert!(has(&rows[5], 1, 1, Span::Top), "the rail runs into main's tip");
        assert!(has(&rows[5], 2, 2, Span::Full));
        // The side branch joins main at its fork point.
        assert_eq!(rows[6].lane, 1);
        assert!(has(&rows[6], 2, 1, Span::Top));
        assert_eq!(rows[7].width, 2);
    }

    #[test]
    fn missing_parents_run_to_the_bottom() {
        let commits = [commit("b", &["a", "gone"]), commit("a", &["older"])];
        let rows = layout(&commits, &[]);
        assert!(has(&rows[0], 0, 1, Span::Bottom));
        assert!(has(&rows[1], 1, 1, Span::Full));
        assert!(has(&rows[1], 0, 0, Span::Bottom));
    }
}
