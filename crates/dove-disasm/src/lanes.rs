//! Jump arrows: each jump inside a function is drawn as a bracket in the
//! gutter left of the instructions, from its row to its target's row.
//! Arrows that overlap need their own lanes; shorter arrows sit closer to
//! the text so nested jumps read as nested brackets.

/// A jump between two rows of the listing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Arrow {
    pub from: usize,
    pub to: usize,
}

impl Arrow {
    fn span(&self) -> (usize, usize) {
        (self.from.min(self.to), self.from.max(self.to))
    }

    /// The jump goes up (a loop's back-edge).
    pub fn is_backward(&self) -> bool {
        self.to <= self.from
    }
}

/// The lane of each arrow (0 is next to the text), with at most `max_lanes`
/// lanes: arrows that would need more share the outermost one.
///
/// Arrows are placed shortest first, each in the lowest lane where it
/// overlaps no arrow already there (arrows touching at an end row overlap,
/// so their corners don't merge).
pub fn assign(arrows: &[Arrow], max_lanes: usize) -> Vec<usize> {
    let mut order: Vec<usize> = (0..arrows.len()).collect();
    order.sort_by_key(|&ix| {
        let (low, high) = arrows[ix].span();
        (high - low, low)
    });
    let mut lanes: Vec<Vec<(usize, usize)>> = Vec::new();
    let mut result = vec![0; arrows.len()];
    let max_lanes = max_lanes.max(1);
    for ix in order {
        let (low, high) = arrows[ix].span();
        let free = lanes
            .iter()
            .position(|taken| taken.iter().all(|&(a, b)| high < a || b < low));
        let lane = match free {
            Some(lane) => lane,
            None => {
                lanes.push(Vec::new());
                lanes.len() - 1
            }
        };
        let lane = lane.min(max_lanes - 1);
        if let Some(taken) = lanes.get_mut(lane) {
            taken.push((low, high));
        }
        result[ix] = lane;
    }
    result
}

/// How many lanes `assigned` uses.
pub fn count(assigned: &[usize]) -> usize {
    assigned.iter().max().map_or(0, |max| max + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arrow(from: usize, to: usize) -> Arrow {
        Arrow { from, to }
    }

    #[test]
    fn nested_jumps_get_outer_lanes() {
        // The frame: je .LBB0_1 (1→16) around the loop jumps je .LBB0_6
        // (7→9) and jne .LBB0_4 (12→6).
        let arrows = [arrow(1, 16), arrow(7, 9), arrow(12, 6)];
        let lanes = assign(&arrows, 4);
        assert_eq!(lanes, [2, 0, 1]);
        assert_eq!(count(&lanes), 3);
        assert!(arrows[2].is_backward());
    }

    #[test]
    fn disjoint_jumps_share_a_lane() {
        let lanes = assign(&[arrow(0, 3), arrow(5, 8), arrow(10, 12)], 4);
        assert_eq!(lanes, [0, 0, 0]);
    }

    #[test]
    fn touching_jumps_do_not_share() {
        // One ends on the row the next starts on.
        let lanes = assign(&[arrow(0, 4), arrow(4, 8)], 4);
        assert_ne!(lanes[0], lanes[1]);
    }

    #[test]
    fn crossing_jumps_take_separate_lanes() {
        let lanes = assign(&[arrow(0, 6), arrow(3, 9)], 4);
        assert_eq!(lanes, [0, 1]);
    }

    #[test]
    fn overflow_shares_the_outermost_lane() {
        let arrows: Vec<Arrow> = (0..6).map(|n| arrow(10 - n, 11 + n)).collect();
        let lanes = assign(&arrows, 3);
        assert_eq!(lanes, [0, 1, 2, 2, 2, 2]);
        assert_eq!(count(&lanes), 3);
    }
}
