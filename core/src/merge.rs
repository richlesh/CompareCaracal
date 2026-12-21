//! Two-way merge: copy a difference from one side of a [`TextDiff`] to the
//! other and write text files back safely.

use crate::sync::Side;
use crate::textdiff::{Eol, TextDiff};
use crate::{Error, Result};
use std::fs;
use std::io::Write;
use std::path::Path;

fn side_line(row: &crate::textdiff::Row, side: Side) -> Option<&str> {
    match side {
        Side::Left => row.left.as_ref().map(|l| l.text.as_str()),
        Side::Right => row.right.as_ref().map(|l| l.text.as_str()),
    }
}

/// The lines of the destination side after copying hunk `hunk` from `from`.
/// Rows outside the hunk keep the destination's own text.
pub fn copy_hunk(diff: &TextDiff, hunk: usize, from: Side) -> Option<Vec<String>> {
    let range = diff.hunks.get(hunk)?.clone();
    let to = from.other();
    let mut out = Vec::with_capacity(diff.rows.len());
    for (i, row) in diff.rows.iter().enumerate() {
        let src = if range.contains(&i) { from } else { to };
        if let Some(t) = side_line(row, src) {
            out.push(t.to_string());
        }
    }
    Some(out)
}

/// The lines of the destination side after copying every hunk from `from`.
pub fn copy_all(diff: &TextDiff, from: Side) -> Vec<String> {
    diff.rows
        .iter()
        .filter_map(|r| {
            if r.kind == crate::textdiff::RowKind::Equal {
                side_line(r, from.other())
            } else {
                side_line(r, from)
            }
            .map(str::to_string)
        })
        .collect()
}

/// Join lines back into text using the style of `original` (its dominant line
/// ending and whether it ended with a newline). An empty or single-line
/// original with no newline defaults to `\n` and a trailing newline.
pub fn join_like(lines: &[String], original: &str) -> String {
    let crlf = original.matches("\r\n").count();
    let lf = original.matches('\n').count() - crlf;
    let eol = if crlf > lf { "\r\n" } else { "\n" };
    let had_newline = original.is_empty() || original.ends_with('\n');
    let mut s = lines.join(eol);
    if !lines.is_empty() && had_newline {
        s.push_str(eol);
    }
    s
}

/// Dominant line ending of a text, for display.
pub fn dominant_eol(s: &str) -> Eol {
    crate::textdiff::detect_eol(s)
}

/// Write `text` to `path` through a temporary file and rename, keeping the
/// existing file's permissions. Creates the file (and parents) if missing.
pub fn save_text(path: &Path, text: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;
        }
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = path.with_file_name(format!(".{name}.cctmp{}", std::process::id()));
    let res = (|| -> Result<()> {
        let mut f = fs::File::create(&tmp).map_err(|e| Error::io(&tmp, e))?;
        f.write_all(text.as_bytes())
            .map_err(|e| Error::io(&tmp, e))?;
        f.sync_all().map_err(|e| Error::io(&tmp, e))?;
        drop(f);
        if let Ok(md) = fs::metadata(path) {
            let _ = fs::set_permissions(&tmp, md.permissions());
        }
        fs::rename(&tmp, path).map_err(|e| Error::io(path, e))
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::textdiff::{diff_text, TextDiffOptions};

    fn d(a: &str, b: &str) -> TextDiff {
        diff_text(a, b, &TextDiffOptions::default())
    }

    #[test]
    fn copy_changed_hunk_left_to_right() {
        let t = d("a\nb\nc\nd\n", "a\nB\nc\nD\n");
        assert_eq!(t.hunks.len(), 2);
        let r = copy_hunk(&t, 0, Side::Left).unwrap();
        assert_eq!(r, vec!["a", "b", "c", "D"]);
        let l = copy_hunk(&t, 1, Side::Right).unwrap();
        assert_eq!(l, vec!["a", "b", "c", "D"]);
    }

    #[test]
    fn copy_insertions_and_deletions() {
        let t = d("a\nc\n", "a\nb\nc\n");
        // Right has an extra line; copying left->right removes it.
        assert_eq!(copy_hunk(&t, 0, Side::Left).unwrap(), vec!["a", "c"]);
        // Copying right->left inserts it.
        assert_eq!(copy_hunk(&t, 0, Side::Right).unwrap(), vec!["a", "b", "c"]);
    }

    #[test]
    fn copy_all_makes_sides_equal() {
        let t = d("a\nx\ny\nc\n", "a\nq\nc\nz\n");
        for from in [Side::Left, Side::Right] {
            let lines = copy_all(&t, from);
            let src: Vec<String> = t
                .rows
                .iter()
                .filter_map(|r| side_line(r, from).map(str::to_string))
                .collect();
            assert_eq!(lines, src);
        }
    }

    #[test]
    fn bad_hunk_index_is_none() {
        assert!(copy_hunk(&d("a\n", "a\n"), 0, Side::Left).is_none());
    }

    #[test]
    fn join_preserves_eol_and_final_newline() {
        let lines = vec!["a".to_string(), "b".to_string()];
        assert_eq!(join_like(&lines, "x\r\ny\r\n"), "a\r\nb\r\n");
        assert_eq!(join_like(&lines, "x\ny\n"), "a\nb\n");
        assert_eq!(join_like(&lines, "x\ny"), "a\nb");
        assert_eq!(join_like(&lines, ""), "a\nb\n");
        assert_eq!(join_like(&[], "x\n"), "");
    }

    #[test]
    fn save_is_atomic_and_keeps_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("f.txt");
        fs::write(&p, "old").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&p, fs::Permissions::from_mode(0o640)).unwrap();
        }
        save_text(&p, "new").unwrap();
        assert_eq!(fs::read_to_string(&p).unwrap(), "new");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&p).unwrap().permissions().mode() & 0o777,
                0o640
            );
        }
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        // Creates missing files and folders.
        save_text(&dir.path().join("sub/n.txt"), "x").unwrap();
        assert!(dir.path().join("sub/n.txt").exists());
    }
}
