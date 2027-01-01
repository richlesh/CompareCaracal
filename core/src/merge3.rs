//! Three-way merge (diff3 style): a common `base` and two edited versions,
//! `left` and `right`, are combined into one output.
//!
//! Both versions are diffed against the base by line. Changes that touch the
//! same stretch of base lines (or touch each other) are grouped into one
//! region. A region changed on one side only, or changed identically on both,
//! resolves itself. A region changed differently on both sides is a conflict
//! that the caller resolves with [`Merge3::resolve`].

use crate::merge::join_like;
use crate::textdiff::split_lines;
use similar::{capture_diff_slices, Algorithm, DiffOp};
use std::ops::Range;

/// What happened to a region relative to the base.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionKind {
    /// Only the left version changed it.
    LeftOnly,
    /// Only the right version changed it.
    RightOnly,
    /// Both versions made the same change.
    BothSame,
    /// The versions changed it differently.
    Conflict,
}

/// How a changed region is written to the merged output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resolution {
    /// Conflict not yet decided. Output shows conflict markers.
    Unresolved,
    Base,
    Left,
    Right,
    /// Left lines, then right lines.
    Both,
    /// Right lines, then left lines.
    BothRightFirst,
    /// Lines supplied by the user.
    Manual(Vec<String>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Region {
    /// Lines all three versions agree on.
    Stable(Vec<String>),
    Changed {
        kind: RegionKind,
        base: Vec<String>,
        left: Vec<String>,
        right: Vec<String>,
        resolution: Resolution,
    },
}

/// One side's change: base lines `base` became `other` lines.
#[derive(Clone, Debug)]
struct Change {
    base: Range<usize>,
    other: Range<usize>,
}

fn changes(base: &[&str], other: &[&str]) -> Vec<Change> {
    let mut out = Vec::new();
    for op in capture_diff_slices(Algorithm::Myers, base, other) {
        match op {
            DiffOp::Equal { .. } => {}
            DiffOp::Delete {
                old_index,
                old_len,
                new_index,
            } => out.push(Change {
                base: old_index..old_index + old_len,
                other: new_index..new_index,
            }),
            DiffOp::Insert {
                old_index,
                new_index,
                new_len,
            } => out.push(Change {
                base: old_index..old_index,
                other: new_index..new_index + new_len,
            }),
            DiffOp::Replace {
                old_index,
                old_len,
                new_index,
                new_len,
            } => out.push(Change {
                base: old_index..old_index + old_len,
                other: new_index..new_index + new_len,
            }),
        }
    }
    out
}

/// The lines of one side that replace base lines `range`, given that side's
/// changes inside the range.
fn side_lines(
    base: &[&str],
    other: &[&str],
    range: &Range<usize>,
    own: &[&Change],
    // Position in `other` that corresponds to base position `range.start`.
    other_start: usize,
) -> (Vec<String>, usize) {
    let mut out = Vec::new();
    let mut bpos = range.start;
    let mut opos = other_start;
    for c in own {
        for l in &base[bpos..c.base.start] {
            out.push(l.to_string());
        }
        for l in &other[c.other.clone()] {
            out.push(l.to_string());
        }
        bpos = c.base.end;
        opos = c.other.end;
    }
    for l in &base[bpos..range.end] {
        out.push(l.to_string());
        opos += 1;
    }
    (out, opos)
}

#[derive(Clone, Debug)]
pub struct Merge3 {
    regions: Vec<Region>,
    /// Style (line ending, final newline) of the output.
    style: String,
}

impl Merge3 {
    pub fn new(base: &str, left: &str, right: &str) -> Self {
        let b = split_lines(base);
        let l = split_lines(left);
        let r = split_lines(right);
        let cl = changes(&b, &l);
        let cr = changes(&b, &r);

        let mut regions: Vec<Region> = Vec::new();
        let mut stable: Vec<String> = Vec::new();
        let (mut il, mut ir) = (0usize, 0usize);
        let mut bpos = 0usize;
        // Positions in left and right matching `bpos`.
        let (mut lpos, mut rpos) = (0usize, 0usize);

        while il < cl.len() || ir < cr.len() {
            // Start a region at the earliest pending change.
            let start = match (cl.get(il), cr.get(ir)) {
                (Some(a), Some(b)) => a.base.start.min(b.base.start),
                (Some(a), None) => a.base.start,
                (None, Some(b)) => b.base.start,
                (None, None) => unreachable!(),
            };
            let mut end = start;
            let (l0, r0) = (il, ir);
            // Grow the region while a change starts inside it or touches it.
            loop {
                let mut grew = false;
                while let Some(c) = cl.get(il) {
                    if c.base.start <= end {
                        end = end.max(c.base.end);
                        il += 1;
                        grew = true;
                    } else {
                        break;
                    }
                }
                while let Some(c) = cr.get(ir) {
                    if c.base.start <= end {
                        end = end.max(c.base.end);
                        ir += 1;
                        grew = true;
                    } else {
                        break;
                    }
                }
                if !grew {
                    break;
                }
            }
            // Unchanged lines before the region are common to all three.
            for line in &b[bpos..start] {
                stable.push(line.to_string());
            }
            let skip = start - bpos;
            lpos += skip;
            rpos += skip;
            if !stable.is_empty() {
                regions.push(Region::Stable(std::mem::take(&mut stable)));
            }
            let range = start..end;
            let own_l: Vec<&Change> = cl[l0..il].iter().collect();
            let own_r: Vec<&Change> = cr[r0..ir].iter().collect();
            let (lt, nl) = side_lines(&b, &l, &range, &own_l, lpos);
            let (rt, nr) = side_lines(&b, &r, &range, &own_r, rpos);
            lpos = nl;
            rpos = nr;
            let base_lines: Vec<String> = b[range.clone()].iter().map(|s| s.to_string()).collect();
            let kind = if own_r.is_empty() {
                RegionKind::LeftOnly
            } else if own_l.is_empty() {
                RegionKind::RightOnly
            } else if lt == rt {
                RegionKind::BothSame
            } else {
                RegionKind::Conflict
            };
            let resolution = match kind {
                RegionKind::LeftOnly | RegionKind::BothSame => Resolution::Left,
                RegionKind::RightOnly => Resolution::Right,
                RegionKind::Conflict => Resolution::Unresolved,
            };
            regions.push(Region::Changed {
                kind,
                base: base_lines,
                left: lt,
                right: rt,
                resolution,
            });
            bpos = end;
        }
        for line in &b[bpos..] {
            stable.push(line.to_string());
        }
        if !stable.is_empty() {
            regions.push(Region::Stable(stable));
        }
        // Output style follows the left file, falling back to right, then base.
        let style = [left, right, base]
            .into_iter()
            .find(|s| !s.is_empty())
            .unwrap_or("")
            .to_string();
        Merge3 { regions, style }
    }

    pub fn regions(&self) -> &[Region] {
        &self.regions
    }

    /// Region indices of every changed region (resolved or not), in order.
    pub fn changed(&self) -> Vec<usize> {
        self.indices(|_, _| true)
    }

    /// Region indices of every conflict, in order.
    pub fn conflicts(&self) -> Vec<usize> {
        self.indices(|k, _| k == RegionKind::Conflict)
    }

    fn indices(&self, f: impl Fn(RegionKind, &Resolution) -> bool) -> Vec<usize> {
        self.regions
            .iter()
            .enumerate()
            .filter_map(|(i, r)| match r {
                Region::Changed {
                    kind, resolution, ..
                } if f(*kind, resolution) => Some(i),
                _ => None,
            })
            .collect()
    }

    /// Number of conflicts still unresolved.
    pub fn unresolved_count(&self) -> usize {
        self.regions
            .iter()
            .filter(|r| {
                matches!(
                    r,
                    Region::Changed {
                        resolution: Resolution::Unresolved,
                        ..
                    }
                )
            })
            .count()
    }

    /// The first conflict after region `from`, if any. Pass `None` to start at the top.
    pub fn next_conflict(&self, from: Option<usize>) -> Option<usize> {
        let c = self.conflicts();
        c.into_iter().find(|&i| from.map_or(true, |f| i > f))
    }

    /// The last conflict before region `from`, if any.
    pub fn prev_conflict(&self, from: Option<usize>) -> Option<usize> {
        let c = self.conflicts();
        c.into_iter().rev().find(|&i| from.map_or(true, |f| i < f))
    }

    /// Set how a changed region is written. Returns false for a stable region
    /// or an index out of range.
    pub fn resolve(&mut self, region: usize, how: Resolution) -> bool {
        match self.regions.get_mut(region) {
            Some(Region::Changed { resolution, .. }) => {
                *resolution = how;
                true
            }
            _ => false,
        }
    }

    /// Resolve every unresolved conflict the same way.
    pub fn resolve_all_unresolved(&mut self, how: Resolution) {
        for r in &mut self.regions {
            if let Region::Changed { resolution, .. } = r {
                if *resolution == Resolution::Unresolved {
                    *resolution = how.clone();
                }
            }
        }
    }

    /// Line numbers (0-based) that region `idx` occupies in [`merged_lines`].
    pub fn region_output_lines(&self, idx: usize) -> Option<Range<usize>> {
        let mut start = 0;
        for (i, r) in self.regions.iter().enumerate() {
            let one = Merge3 {
                regions: vec![r.clone()],
                style: String::new(),
            };
            let n = one.merged_lines().len();
            if i == idx {
                return Some(start..start + n);
            }
            start += n;
        }
        None
    }

    /// Lines of the merged output. Unresolved conflicts are written between
    /// `<<<<<<<`, `|||||||`, `=======` and `>>>>>>>` marker lines.
    pub fn merged_lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        for r in &self.regions {
            match r {
                Region::Stable(v) => out.extend(v.iter().cloned()),
                Region::Changed {
                    base,
                    left,
                    right,
                    resolution,
                    ..
                } => match resolution {
                    Resolution::Unresolved => {
                        out.push("<<<<<<< left".into());
                        out.extend(left.iter().cloned());
                        out.push("||||||| base".into());
                        out.extend(base.iter().cloned());
                        out.push("=======".into());
                        out.extend(right.iter().cloned());
                        out.push(">>>>>>> right".into());
                    }
                    Resolution::Base => out.extend(base.iter().cloned()),
                    Resolution::Left => out.extend(left.iter().cloned()),
                    Resolution::Right => out.extend(right.iter().cloned()),
                    Resolution::Both => {
                        out.extend(left.iter().cloned());
                        out.extend(right.iter().cloned());
                    }
                    Resolution::BothRightFirst => {
                        out.extend(right.iter().cloned());
                        out.extend(left.iter().cloned());
                    }
                    Resolution::Manual(v) => out.extend(v.iter().cloned()),
                },
            }
        }
        out
    }

    /// The merged output as text, with the line ending and final-newline style
    /// of the left file.
    pub fn merged_text(&self) -> String {
        join_like(&self.merged_lines(), &self.style)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn merge(b: &str, l: &str, r: &str) -> Merge3 {
        Merge3::new(b, l, r)
    }

    #[test]
    fn identical_inputs_have_no_changes() {
        let m = merge("a\nb\n", "a\nb\n", "a\nb\n");
        assert!(m.changed().is_empty());
        assert_eq!(m.merged_text(), "a\nb\n");
    }

    #[test]
    fn non_overlapping_edits_merge_cleanly() {
        let m = merge("1\n2\n3\n4\n5\n", "1\nL\n3\n4\n5\n", "1\n2\n3\n4\nR\n");
        assert_eq!(m.unresolved_count(), 0);
        assert_eq!(m.merged_text(), "1\nL\n3\n4\nR\n");
        assert_eq!(m.changed().len(), 2);
    }

    #[test]
    fn same_change_on_both_sides_is_not_a_conflict() {
        let m = merge("a\nb\nc\n", "a\nX\nc\n", "a\nX\nc\n");
        assert_eq!(m.unresolved_count(), 0);
        assert!(matches!(
            m.regions()[1],
            Region::Changed {
                kind: RegionKind::BothSame,
                ..
            }
        ));
        assert_eq!(m.merged_text(), "a\nX\nc\n");
    }

    #[test]
    fn different_edits_of_one_line_conflict() {
        let mut m = merge("a\nb\nc\n", "a\nL\nc\n", "a\nR\nc\n");
        assert_eq!(m.unresolved_count(), 1);
        let c = m.conflicts();
        assert_eq!(c.len(), 1);
        let text = m.merged_text();
        assert!(text.contains("<<<<<<< left\nL\n||||||| base\nb\n=======\nR\n>>>>>>> right\n"));
        assert!(m.resolve(c[0], Resolution::Left));
        assert_eq!(m.merged_text(), "a\nL\nc\n");
        m.resolve(c[0], Resolution::Right);
        assert_eq!(m.merged_text(), "a\nR\nc\n");
        m.resolve(c[0], Resolution::Both);
        assert_eq!(m.merged_text(), "a\nL\nR\nc\n");
        m.resolve(c[0], Resolution::BothRightFirst);
        assert_eq!(m.merged_text(), "a\nR\nL\nc\n");
        m.resolve(c[0], Resolution::Base);
        assert_eq!(m.merged_text(), "a\nb\nc\n");
        m.resolve(c[0], Resolution::Manual(vec!["mine".into()]));
        assert_eq!(m.merged_text(), "a\nmine\nc\n");
        assert_eq!(m.unresolved_count(), 0);
    }

    #[test]
    fn delete_versus_edit_conflicts() {
        let m = merge("a\nb\nc\n", "a\nc\n", "a\nB\nc\n");
        assert_eq!(m.conflicts().len(), 1);
    }

    #[test]
    fn insertions_at_the_same_point_conflict_unless_equal() {
        let m = merge("a\nc\n", "a\nL\nc\n", "a\nR\nc\n");
        assert_eq!(m.conflicts().len(), 1);
        let m = merge("a\nc\n", "a\nX\nc\n", "a\nX\nc\n");
        assert_eq!(m.unresolved_count(), 0);
        assert_eq!(m.merged_text(), "a\nX\nc\n");
    }

    #[test]
    fn one_sided_deletion_is_taken() {
        let m = merge("a\nb\nc\n", "a\nc\n", "a\nb\nc\n");
        assert_eq!(m.merged_text(), "a\nc\n");
        let m = merge("a\nb\nc\n", "a\nb\nc\n", "a\nb\n");
        assert_eq!(m.merged_text(), "a\nb\n");
    }

    #[test]
    fn navigation_walks_conflicts() {
        let m = merge(
            "1\n2\n3\n4\n5\n6\n7\n",
            "1\nL\n3\n4\n5\nL\n7\n",
            "1\nR\n3\n4\n5\nR\n7\n",
        );
        let c = m.conflicts();
        assert_eq!(c.len(), 2);
        assert_eq!(m.next_conflict(None), Some(c[0]));
        assert_eq!(m.next_conflict(Some(c[0])), Some(c[1]));
        assert_eq!(m.next_conflict(Some(c[1])), None);
        assert_eq!(m.prev_conflict(Some(c[1])), Some(c[0]));
        assert_eq!(m.prev_conflict(Some(c[0])), None);
    }

    #[test]
    fn output_line_ranges_follow_resolutions() {
        let mut m = merge("a\nb\nc\n", "a\nL1\nL2\nc\n", "a\nR\nc\n");
        let c = m.conflicts()[0];
        assert_eq!(m.region_output_lines(c), Some(1..9));
        m.resolve(c, Resolution::Both);
        assert_eq!(m.region_output_lines(c), Some(1..4));
        assert_eq!(m.region_output_lines(99), None);
    }

    #[test]
    fn resolve_all_and_stable_regions() {
        let mut m = merge("a\nb\n", "a\nL\n", "a\nR\n");
        assert!(!m.resolve(0, Resolution::Left), "stable region");
        assert!(!m.resolve(99, Resolution::Left));
        m.resolve_all_unresolved(Resolution::Right);
        assert_eq!(m.merged_text(), "a\nR\n");
    }

    #[test]
    fn crlf_style_follows_left() {
        let m = merge("a\r\nb\r\n", "a\r\nb\r\nc\r\n", "a\r\nb\r\n");
        assert_eq!(m.merged_text(), "a\r\nb\r\nc\r\n");
    }

    #[test]
    fn empty_base_with_both_adding_conflicts() {
        let m = merge("", "x\n", "y\n");
        assert_eq!(m.conflicts().len(), 1);
        let m = merge("", "x\n", "");
        assert_eq!(m.merged_text(), "x\n");
    }
}
