//! Side-by-side text diff.
//!
//! [`diff_text`] turns two texts into aligned [`Row`]s (one row per screen
//! line, with a left and/or right line) plus the list of difference
//! [`TextDiff::hunks`]. The same model drives rendering, next/previous
//! difference navigation and merging.

use similar::{capture_diff_slices, Algorithm, ChangeTag, DiffOp, TextDiff as CharDiff};
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Whitespace {
    /// Whitespace differences count.
    #[default]
    Exact,
    /// Ignore leading and trailing whitespace.
    Trim,
    /// Ignore all whitespace.
    All,
}

#[derive(Clone, Debug, Default)]
pub struct TextDiffOptions {
    pub whitespace: Whitespace,
    pub ignore_case: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowKind {
    Equal,
    /// Both sides have a line and they differ.
    Changed,
    /// The line exists only on the left.
    LeftOnly,
    /// The line exists only on the right.
    RightOnly,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    /// 1-based line number in its file.
    pub number: usize,
    pub text: String,
    /// Byte ranges of `text` that differ from the other side (only set for
    /// [`RowKind::Changed`] rows).
    pub changed: Vec<Range<usize>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub kind: RowKind,
    pub left: Option<Line>,
    pub right: Option<Line>,
}

#[derive(Clone, Debug, Default)]
pub struct TextDiff {
    pub rows: Vec<Row>,
    /// Row ranges of each run of differing rows.
    pub hunks: Vec<Range<usize>>,
}

impl TextDiff {
    pub fn is_identical(&self) -> bool {
        self.hunks.is_empty()
    }

    /// Index of the first hunk starting after `row`, if any.
    pub fn next_hunk(&self, row: usize) -> Option<usize> {
        self.hunks.iter().position(|h| h.start > row)
    }

    /// Index of the last hunk starting before `row`, if any.
    pub fn prev_hunk(&self, row: usize) -> Option<usize> {
        self.hunks.iter().rposition(|h| h.start < row)
    }
}

fn key(line: &str, o: &TextDiffOptions) -> String {
    let s = match o.whitespace {
        Whitespace::Exact => line.to_string(),
        Whitespace::Trim => line.trim().to_string(),
        Whitespace::All => line.chars().filter(|c| !c.is_whitespace()).collect(),
    };
    if o.ignore_case {
        s.to_lowercase()
    } else {
        s
    }
}

/// Byte ranges that differ between `a` and `b`, at character granularity.
fn intra_line(a: &str, b: &str) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
    let diff = CharDiff::from_chars(a, b);
    let (mut la, mut lb) = (Vec::new(), Vec::new());
    let (mut pa, mut pb) = (0usize, 0usize);
    for ch in diff.iter_all_changes() {
        let len = ch.value().len();
        match ch.tag() {
            ChangeTag::Equal => {
                pa += len;
                pb += len;
            }
            ChangeTag::Delete => {
                push_merged(&mut la, pa..pa + len);
                pa += len;
            }
            ChangeTag::Insert => {
                push_merged(&mut lb, pb..pb + len);
                pb += len;
            }
        }
    }
    (la, lb)
}

fn push_merged(v: &mut Vec<Range<usize>>, r: Range<usize>) {
    if let Some(last) = v.last_mut() {
        if last.end == r.start {
            last.end = r.end;
            return;
        }
    }
    v.push(r);
}

/// Split into lines without their terminators (`\n` or `\r\n`).
pub fn split_lines(s: &str) -> Vec<&str> {
    s.lines().collect()
}

/// Compute the side-by-side diff of two texts.
pub fn diff_text(left: &str, right: &str, opts: &TextDiffOptions) -> TextDiff {
    let a = split_lines(left);
    let b = split_lines(right);
    let ka: Vec<String> = a.iter().map(|l| key(l, opts)).collect();
    let kb: Vec<String> = b.iter().map(|l| key(l, opts)).collect();
    let ops = capture_diff_slices(Algorithm::Myers, &ka, &kb);

    let mut rows: Vec<Row> = Vec::with_capacity(a.len().max(b.len()));
    let line = |i: usize, t: &str| Line {
        number: i + 1,
        text: t.to_string(),
        changed: Vec::new(),
    };
    for op in ops {
        match op {
            DiffOp::Equal {
                old_index,
                new_index,
                len,
            } => {
                for k in 0..len {
                    rows.push(Row {
                        kind: RowKind::Equal,
                        left: Some(line(old_index + k, a[old_index + k])),
                        right: Some(line(new_index + k, b[new_index + k])),
                    });
                }
            }
            DiffOp::Delete {
                old_index, old_len, ..
            } => {
                for k in 0..old_len {
                    rows.push(Row {
                        kind: RowKind::LeftOnly,
                        left: Some(line(old_index + k, a[old_index + k])),
                        right: None,
                    });
                }
            }
            DiffOp::Insert {
                new_index, new_len, ..
            } => {
                for k in 0..new_len {
                    rows.push(Row {
                        kind: RowKind::RightOnly,
                        left: None,
                        right: Some(line(new_index + k, b[new_index + k])),
                    });
                }
            }
            DiffOp::Replace {
                old_index,
                old_len,
                new_index,
                new_len,
            } => {
                let paired = old_len.min(new_len);
                for k in 0..paired {
                    let (lt, rt) = (a[old_index + k], b[new_index + k]);
                    let (cl, cr) = intra_line(lt, rt);
                    let mut l = line(old_index + k, lt);
                    let mut r = line(new_index + k, rt);
                    l.changed = cl;
                    r.changed = cr;
                    rows.push(Row {
                        kind: RowKind::Changed,
                        left: Some(l),
                        right: Some(r),
                    });
                }
                for k in paired..old_len {
                    rows.push(Row {
                        kind: RowKind::LeftOnly,
                        left: Some(line(old_index + k, a[old_index + k])),
                        right: None,
                    });
                }
                for k in paired..new_len {
                    rows.push(Row {
                        kind: RowKind::RightOnly,
                        left: None,
                        right: Some(line(new_index + k, b[new_index + k])),
                    });
                }
            }
        }
    }

    let mut hunks = Vec::new();
    let mut start: Option<usize> = None;
    for (i, r) in rows.iter().enumerate() {
        if r.kind == RowKind::Equal {
            if let Some(s) = start.take() {
                hunks.push(s..i);
            }
        } else if start.is_none() {
            start = Some(i);
        }
    }
    if let Some(s) = start {
        hunks.push(s..rows.len());
    }
    TextDiff { rows, hunks }
}

/// Heuristic binary check: a NUL byte in the first 8 KiB.
pub fn looks_binary(bytes: &[u8]) -> bool {
    bytes.iter().take(8192).any(|&b| b == 0)
}

/// Line-ending style of a text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Eol {
    Lf,
    CrLf,
    Mixed,
    None,
}

pub fn detect_eol(s: &str) -> Eol {
    let crlf = s.matches("\r\n").count();
    let lf = s.matches('\n').count() - crlf;
    match (lf, crlf) {
        (0, 0) => Eol::None,
        (_, 0) => Eol::Lf,
        (0, _) => Eol::CrLf,
        _ => Eol::Mixed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(a: &str, b: &str) -> TextDiff {
        diff_text(a, b, &TextDiffOptions::default())
    }

    #[test]
    fn identical_has_no_hunks() {
        let t = d("a\nb\nc\n", "a\nb\nc\n");
        assert!(t.is_identical());
        assert_eq!(t.rows.len(), 3);
    }

    #[test]
    fn insert_delete_and_change_rows() {
        let t = d("a\nb\nc\n", "a\nB\nc\nd\n");
        let kinds: Vec<_> = t.rows.iter().map(|r| r.kind).collect();
        assert_eq!(
            kinds,
            vec![
                RowKind::Equal,
                RowKind::Changed,
                RowKind::Equal,
                RowKind::RightOnly
            ]
        );
        assert_eq!(t.hunks, vec![1..2, 3..4]);
        assert_eq!(t.rows[3].right.as_ref().unwrap().number, 4);
        assert!(t.rows[3].left.is_none());
    }

    #[test]
    fn intra_line_ranges_cover_changed_chars() {
        let t = d("hello world\n", "hello wurld\n");
        let r = &t.rows[0];
        assert_eq!(r.kind, RowKind::Changed);
        assert_eq!(r.left.as_ref().unwrap().changed, vec![7..8]);
        assert_eq!(r.right.as_ref().unwrap().changed, vec![7..8]);
    }

    #[test]
    fn uneven_replace_pairs_then_overflows() {
        let t = d("a\nx\ny\nz\nb\n", "a\nq\nb\n");
        let kinds: Vec<_> = t.rows.iter().map(|r| r.kind).collect();
        assert_eq!(
            kinds,
            vec![
                RowKind::Equal,
                RowKind::Changed,
                RowKind::LeftOnly,
                RowKind::LeftOnly,
                RowKind::Equal
            ]
        );
        assert_eq!(t.hunks, vec![1..4]);
    }

    #[test]
    fn ignore_whitespace_and_case() {
        let o = TextDiffOptions {
            whitespace: Whitespace::All,
            ignore_case: true,
        };
        let t = diff_text("Foo  bar\nx\n", "foo bar\nx\n", &o);
        assert!(t.is_identical());
        // Raw text is preserved for display.
        assert_eq!(t.rows[0].left.as_ref().unwrap().text, "Foo  bar");
        let trim = TextDiffOptions {
            whitespace: Whitespace::Trim,
            ..Default::default()
        };
        assert!(diff_text("  a  \n", "a\n", &trim).is_identical());
        assert!(!diff_text("a  b\n", "a b\n", &trim).is_identical());
    }

    #[test]
    fn crlf_and_lf_lines_compare_equal() {
        assert!(d("a\r\nb\r\n", "a\nb\n").is_identical());
        assert_eq!(detect_eol("a\r\nb\r\n"), Eol::CrLf);
        assert_eq!(detect_eol("a\nb\n"), Eol::Lf);
        assert_eq!(detect_eol("a\r\nb\n"), Eol::Mixed);
        assert_eq!(detect_eol("ab"), Eol::None);
    }

    #[test]
    fn navigation() {
        let t = d("a\nb\nc\nd\ne\n", "a\nB\nc\nd\nE\n");
        assert_eq!(t.hunks, vec![1..2, 4..5]);
        assert_eq!(t.next_hunk(0), Some(0));
        assert_eq!(t.next_hunk(1), Some(1));
        assert_eq!(t.next_hunk(4), None);
        assert_eq!(t.prev_hunk(4), Some(0));
        assert_eq!(t.prev_hunk(1), None);
    }

    #[test]
    fn empty_inputs() {
        assert!(d("", "").rows.is_empty());
        let t = d("", "a\n");
        assert_eq!(t.rows.len(), 1);
        assert_eq!(t.rows[0].kind, RowKind::RightOnly);
    }

    #[test]
    fn unicode_ranges_are_byte_offsets() {
        let t = d("héllo\n", "hállo\n");
        let l = &t.rows[0].left.as_ref().unwrap();
        assert_eq!(&l.text[l.changed[0].clone()], "é");
    }

    #[test]
    fn binary_detection() {
        assert!(looks_binary(b"ab\0cd"));
        assert!(!looks_binary(b"plain text"));
    }
}
