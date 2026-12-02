//! Groups as an outline. Rows stay one flat list, each with a depth, and a
//! group holds the deeper rows that follow it. Index based selection, moves
//! and undo keep working on the list, and these helpers answer the tree
//! questions: where a group ends, which rows a folded group hides and where
//! a moved row may land.

use std::ops::{Range, RangeInclusive};

/// Deepest nesting of groups.
pub const MAX_DEPTH: u8 = 16;

/// What the outline needs to know about a row.
pub trait Node {
    fn depth(&self) -> u8;
    fn set_depth(&mut self, depth: u8);
    fn is_group(&self) -> bool;
}

/// Fixes depths so the list is a valid outline: a row is at most one level
/// deeper than a group right above it, and never deeper than a signal right
/// above it. Rows that break this move up to the deepest level they may have.
pub fn normalize<N: Node>(rows: &mut [N]) {
    let mut max = 0;
    for r in rows {
        let depth = r.depth().min(max);
        if depth != r.depth() {
            r.set_depth(depth);
        }
        max = if r.is_group() {
            (depth + 1).min(MAX_DEPTH)
        } else {
            depth
        };
    }
}

/// The end of the row at `ix` together with everything inside it.
pub fn subtree_end<N: Node>(rows: &[N], ix: usize) -> usize {
    let depth = rows[ix].depth();
    rows[ix + 1..]
        .iter()
        .position(|r| r.depth() <= depth)
        .map_or(rows.len(), |p| ix + 1 + p)
}

/// The rows not hidden inside a folded group, in order.
pub fn shown<N: Node>(rows: &[N], folded: impl Fn(usize) -> bool) -> Vec<usize> {
    let mut out = Vec::with_capacity(rows.len());
    let mut hide_below: Option<u8> = None;
    for (i, r) in rows.iter().enumerate() {
        if let Some(d) = hide_below {
            if r.depth() > d {
                continue;
            }
            hide_below = None;
        }
        out.push(i);
        if r.is_group() && folded(i) {
            hide_below = Some(r.depth());
        }
    }
    out
}

/// The picked rows that are not inside another picked row, each with
/// everything inside it, in order.
pub fn units<N: Node>(rows: &[N], picked: impl Fn(usize) -> bool) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < rows.len() {
        if picked(i) {
            let end = subtree_end(rows, i);
            out.push(i..end);
            i = end;
        } else {
            i += 1;
        }
    }
    out
}

/// The depths a row inserted at index `at` may have. `above` is the shown
/// row right above the insert point, and whether it is an open group.
pub fn slot_depths<N: Node>(rows: &[N], above: Option<(usize, bool)>, at: usize) -> RangeInclusive<u8> {
    let hi = match above {
        Some((ix, true)) => (rows[ix].depth() + 1).min(MAX_DEPTH),
        Some((ix, false)) => rows[ix].depth(),
        None => 0,
    };
    let lo = rows.get(at).map_or(0, |r| r.depth()).min(hi);
    lo..=hi
}

/// A place a row can be inserted: before row `at` (or at the end), at
/// `depth`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slot {
    pub at: usize,
    pub depth: u8,
}

/// Every place a row can go, top to bottom as they read on screen. At the
/// end of a group the place inside it comes before the place after it.
pub fn slots<N: Node>(rows: &[N], shown: &[usize], open: impl Fn(usize) -> bool) -> Vec<Slot> {
    let mut out = Vec::new();
    for b in 0..=shown.len() {
        let above = b.checked_sub(1).map(|a| (shown[a], open(shown[a])));
        let at = shown.get(b).copied().unwrap_or(rows.len());
        for depth in slot_depths(rows, above, at).rev() {
            out.push(Slot { at, depth });
        }
    }
    out
}

/// Takes the `units` out of `rows` and puts them back at index `at` of what
/// is left, each unit's first row at `depth` and the rest kept relative to
/// it. `at` counts in the rows before the move and must not be inside a
/// unit. Returns where the moved rows now start.
pub fn move_units<N: Node>(rows: &mut Vec<N>, units: &[Range<usize>], at: usize, depth: u8) -> usize {
    let before = units.iter().filter(|u| u.end <= at).map(|u| u.len()).sum::<usize>();
    let mut taken: Vec<Option<N>> = std::mem::take(rows).into_iter().map(Some).collect();
    let mut moving = Vec::new();
    for u in units {
        let base = taken[u.start].as_ref().map_or(0, |r| r.depth());
        for slot in &mut taken[u.clone()] {
            let mut r = slot.take().expect("units overlap");
            let d = depth as i32 + r.depth() as i32 - base as i32;
            r.set_depth(d.clamp(0, MAX_DEPTH as i32) as u8);
            moving.push(r);
        }
    }
    let mut rest: Vec<N> = taken.into_iter().flatten().collect();
    let at = (at - before).min(rest.len());
    rest.splice(at..at, moving);
    *rows = rest;
    at
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Debug, PartialEq)]
    struct N {
        name: &'static str,
        depth: u8,
        group: bool,
    }

    impl Node for N {
        fn depth(&self) -> u8 {
            self.depth
        }
        fn set_depth(&mut self, depth: u8) {
            self.depth = depth;
        }
        fn is_group(&self) -> bool {
            self.group
        }
    }

    /// An outline from lines like `"G"` (group) or `"a"`, indented by two
    /// spaces per level. Groups are upper case.
    fn tree(lines: &[&'static str]) -> Vec<N> {
        lines
            .iter()
            .map(|l| {
                let name = l.trim_start();
                N {
                    name,
                    depth: ((l.len() - name.len()) / 2) as u8,
                    group: name.chars().next().is_some_and(|c| c.is_uppercase()),
                }
            })
            .collect()
    }

    fn show(rows: &[N]) -> Vec<String> {
        rows.iter()
            .map(|r| format!("{}{}", "  ".repeat(r.depth as usize), r.name))
            .collect()
    }

    #[test]
    fn normalize_fixes_impossible_depths() {
        let mut rows = tree(&["    a", "G", "      b", "  c", "    d", "E"]);
        normalize(&mut rows);
        assert_eq!(show(&rows), ["a", "G", "  b", "  c", "  d", "E"]);
    }

    #[test]
    fn subtrees() {
        let rows = tree(&["G", "  a", "  H", "    b", "  c", "d"]);
        assert_eq!(subtree_end(&rows, 0), 5);
        assert_eq!(subtree_end(&rows, 2), 4);
        assert_eq!(subtree_end(&rows, 5), 6);
    }

    #[test]
    fn folded_groups_hide_their_rows() {
        let rows = tree(&["G", "  a", "  H", "    b", "  c", "d"]);
        assert_eq!(shown(&rows, |i| i == 2), [0, 1, 2, 4, 5]);
        assert_eq!(shown(&rows, |i| i == 0 || i == 2), [0, 5]);
    }

    #[test]
    fn units_skip_rows_inside_picked_groups() {
        let rows = tree(&["G", "  a", "  b", "c", "d"]);
        assert_eq!(units(&rows, |i| [0, 2, 4].contains(&i)), [0..3, 4..5]);
    }

    #[test]
    fn slots_read_top_to_bottom() {
        let rows = tree(&["G", "  a", "b"]);
        let all = shown(&rows, |_| false);
        let s: Vec<(usize, u8)> = slots(&rows, &all, |i| rows[i].group)
            .iter()
            .map(|s| (s.at, s.depth))
            .collect();
        assert_eq!(s, [(0, 0), (1, 1), (2, 1), (2, 0), (3, 0)]);
        // A folded group is passed over as a whole.
        let folded = shown(&rows, |i| i == 0);
        let s: Vec<(usize, u8)> = slots(&rows, &folded, |_| false)
            .iter()
            .map(|s| (s.at, s.depth))
            .collect();
        assert_eq!(s, [(0, 0), (2, 0), (3, 0)]);
    }

    #[test]
    fn moving_units_keeps_their_shape() {
        let mut rows = tree(&["a", "G", "  H", "    b", "c"]);
        // H with b into the top level, before a.
        let at = move_units(&mut rows, std::slice::from_ref(&(2..4)), 0, 0);
        assert_eq!(at, 0);
        assert_eq!(show(&rows), ["H", "  b", "a", "G", "c"]);
        // a and c into G.
        let at = move_units(&mut rows, &[2..3, 4..5], 4, 1);
        assert_eq!(at, 3);
        assert_eq!(show(&rows), ["H", "  b", "G", "  a", "  c"]);
    }
}
