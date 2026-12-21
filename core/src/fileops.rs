//! Operations on selected items: copy, move, delete and rename.
//!
//! Unlike a sync, these act on exactly what the user picked. Folders are
//! handled with everything inside them, and compare filters are not applied.

use crate::sync::{
    execute, Action, ActionKind, DeleteMode, ExecOptions, ExecProgress, Report, Side,
};
use crate::{CancelToken, Error, Result};
use std::fs;
use std::path::{Component, Path, PathBuf};
use walkdir::WalkDir;

fn check_rel(rel: &Path) -> Result<()> {
    let ok =
        rel.components().count() > 0 && rel.components().all(|c| matches!(c, Component::Normal(_)));
    if ok {
        Ok(())
    } else {
        Err(Error::Other(format!(
            "refusing unsafe relative path {}",
            rel.display()
        )))
    }
}

/// Drop paths that lie inside another path of the list, and duplicates, so a
/// folder and a file inside it are not processed twice. Order is kept.
pub fn prune_nested(rels: &[PathBuf]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for r in rels {
        let covered =
            rels.iter().any(|other| other != r && r.starts_with(other)) || out.contains(r);
        if !covered {
            out.push(r.clone());
        }
    }
    out
}

/// Actions that copy `rels` (relative to `from_root`, on side `from`) to the
/// same relative place on the other side.
pub fn plan_copy(from_root: &Path, from: Side, rels: &[PathBuf]) -> Result<Vec<Action>> {
    let mut plan = Vec::new();
    let to = from.other();
    let mkdir = |rel: PathBuf| Action {
        kind: ActionKind::MakeDir { on: to },
        rel,
        is_dir: true,
        bytes: 0,
        selected: true,
        note: None,
    };
    let copy = |rel: PathBuf, bytes: u64| Action {
        kind: ActionKind::Copy { from },
        rel,
        is_dir: false,
        bytes,
        selected: true,
        note: None,
    };
    for rel in prune_nested(rels) {
        check_rel(&rel)?;
        let path = from_root.join(&rel);
        let md = fs::symlink_metadata(&path).map_err(|e| Error::io(&path, e))?;
        if md.is_dir() {
            plan.push(mkdir(rel.clone()));
            for entry in WalkDir::new(&path).min_depth(1).sort_by_file_name() {
                let entry = entry.map_err(|e| {
                    let p = e.path().unwrap_or(&path).to_path_buf();
                    Error::io(
                        p,
                        e.into_io_error()
                            .unwrap_or_else(|| std::io::Error::other("walk error")),
                    )
                })?;
                let sub = rel.join(entry.path().strip_prefix(&path).unwrap());
                if entry.file_type().is_dir() {
                    plan.push(mkdir(sub));
                } else {
                    let bytes = entry.metadata().map(|m| m.len()).unwrap_or(0);
                    plan.push(copy(sub, bytes));
                }
            }
        } else {
            plan.push(copy(rel, md.len()));
        }
    }
    Ok(plan)
}

/// How many files in `plan` would replace something already at the target.
pub fn existing_targets(plan: &[Action], to_root: &Path) -> usize {
    plan.iter()
        .filter(|a| matches!(a.kind, ActionKind::Copy { .. }))
        .filter(|a| fs::symlink_metadata(to_root.join(&a.rel)).is_ok())
        .count()
}

/// Copy the items to the other side. `left_root` and `right_root` are the two
/// compare roots; the items live on side `from`.
pub fn copy_items(
    left_root: &Path,
    right_root: &Path,
    from: Side,
    rels: &[PathBuf],
    cancel: &CancelToken,
    progress: &(dyn Fn(ExecProgress) + Sync),
) -> Result<Report> {
    let from_root = if from == Side::Left {
        left_root
    } else {
        right_root
    };
    let plan = plan_copy(from_root, from, rels)?;
    execute(
        &plan,
        left_root,
        right_root,
        &ExecOptions::default(),
        cancel,
        progress,
    )
}

/// Move the items to the other side: copy them, then remove the originals.
/// Nothing is removed unless every copy succeeded.
pub fn move_items(
    left_root: &Path,
    right_root: &Path,
    from: Side,
    rels: &[PathBuf],
    cancel: &CancelToken,
    progress: &(dyn Fn(ExecProgress) + Sync),
) -> Result<Report> {
    let mut report = copy_items(left_root, right_root, from, rels, cancel, progress)?;
    if report.failed.is_empty() {
        let from_root = if from == Side::Left {
            left_root
        } else {
            right_root
        };
        report
            .failed
            .extend(remove_items(from_root, rels, DeleteMode::Permanent));
    }
    Ok(report)
}

/// Delete the items (folders with their contents). Returns the failures.
pub fn remove_items(root: &Path, rels: &[PathBuf], mode: DeleteMode) -> Vec<(PathBuf, String)> {
    let mut failures = Vec::new();
    for rel in prune_nested(rels) {
        let res = check_rel(&rel).and_then(|_| {
            let p = root.join(&rel);
            let md = fs::symlink_metadata(&p).map_err(|e| Error::io(&p, e))?;
            match mode {
                DeleteMode::Trash => {
                    trash::delete(&p).map_err(|e| Error::Other(format!("{}: {e}", p.display())))
                }
                DeleteMode::Permanent => if md.is_dir() {
                    fs::remove_dir_all(&p)
                } else {
                    fs::remove_file(&p)
                }
                .map_err(|e| Error::io(&p, e)),
            }
        });
        if let Err(e) = res {
            failures.push((rel, e.to_string()));
        }
    }
    failures
}

/// Check a new name for an item: not blank, no path separators, not `.`/`..`.
pub fn validate_new_name(name: &str) -> std::result::Result<&str, String> {
    let n = name.trim();
    if n.is_empty() {
        return Err("Enter a name.".to_string());
    }
    if n == "." || n == ".." || n.contains(['/', '\\', '\0']) {
        return Err("A name cannot contain / or \\ and cannot be . or ..".to_string());
    }
    Ok(n)
}

/// Rename an item within its folder. Returns the new relative path.
pub fn rename_item(root: &Path, rel: &Path, new_name: &str) -> Result<PathBuf> {
    check_rel(rel)?;
    let name = validate_new_name(new_name).map_err(Error::Other)?;
    let old = root.join(rel);
    let new_rel = rel.with_file_name(name);
    let new = root.join(&new_rel);
    if new_rel == rel {
        return Ok(new_rel);
    }
    // A case-only rename on a case-insensitive disk refers to the same item.
    let same_item =
        rel.to_string_lossy().to_lowercase() == new_rel.to_string_lossy().to_lowercase();
    if !same_item && fs::symlink_metadata(&new).is_ok() {
        return Err(Error::Other(format!("\"{name}\" already exists.")));
    }
    fs::rename(&old, &new).map_err(|e| Error::io(&old, e))?;
    Ok(new_rel)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Fx {
        _d: tempfile::TempDir,
        l: PathBuf,
        r: PathBuf,
    }

    fn fx() -> Fx {
        let d = tempfile::tempdir().unwrap();
        let (l, r) = (d.path().join("l"), d.path().join("r"));
        fs::create_dir_all(&l).unwrap();
        fs::create_dir_all(&r).unwrap();
        Fx { _d: d, l, r }
    }

    fn put(root: &Path, rel: &str, body: &str) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, body).unwrap();
    }

    fn pb(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    fn copy(f: &Fx, from: Side, rels: &[&str]) -> Report {
        let rels: Vec<PathBuf> = rels.iter().map(|s| pb(s)).collect();
        copy_items(&f.l, &f.r, from, &rels, &CancelToken::new(), &|_| {}).unwrap()
    }

    #[test]
    fn nested_and_duplicate_selections_are_pruned() {
        let got = prune_nested(&[pb("a/b"), pb("a"), pb("c"), pb("a/b/c"), pb("c")]);
        assert_eq!(got, vec![pb("a"), pb("c")]);
        assert!(prune_nested(&[]).is_empty());
        // A sibling that merely shares a name prefix is not nested.
        assert_eq!(prune_nested(&[pb("ab"), pb("a")]), vec![pb("ab"), pb("a")]);
    }

    #[test]
    fn copies_a_folder_with_everything_in_it() {
        let f = fx();
        put(&f.l, "d/a.txt", "A");
        put(&f.l, "d/sub/b.txt", "B");
        fs::create_dir_all(f.l.join("d/empty")).unwrap();
        put(&f.l, ".hidden/h.txt", "H");
        let rep = copy(&f, Side::Left, &["d", ".hidden"]);
        assert!(rep.failed.is_empty(), "{:?}", rep.failed);
        assert_eq!(fs::read_to_string(f.r.join("d/a.txt")).unwrap(), "A");
        assert_eq!(fs::read_to_string(f.r.join("d/sub/b.txt")).unwrap(), "B");
        assert!(f.r.join("d/empty").is_dir());
        assert_eq!(fs::read_to_string(f.r.join(".hidden/h.txt")).unwrap(), "H");
        // The source is untouched.
        assert!(f.l.join("d/a.txt").exists());
    }

    #[test]
    fn copies_right_to_left_too() {
        let f = fx();
        put(&f.r, "x/y.txt", "Y");
        copy(&f, Side::Right, &["x/y.txt"]);
        assert_eq!(fs::read_to_string(f.l.join("x/y.txt")).unwrap(), "Y");
    }

    #[test]
    fn copy_overwrites_and_reports_how_many_files_it_would_replace() {
        let f = fx();
        put(&f.l, "a.txt", "new");
        put(&f.l, "b.txt", "new");
        put(&f.r, "a.txt", "old");
        let plan = plan_copy(&f.l, Side::Left, &[pb("a.txt"), pb("b.txt")]).unwrap();
        assert_eq!(existing_targets(&plan, &f.r), 1);
        copy(&f, Side::Left, &["a.txt", "b.txt"]);
        assert_eq!(fs::read_to_string(f.r.join("a.txt")).unwrap(), "new");
    }

    #[test]
    fn selecting_a_folder_and_its_child_copies_once() {
        let f = fx();
        put(&f.l, "d/a.txt", "A");
        let plan = plan_copy(&f.l, Side::Left, &[pb("d/a.txt"), pb("d")]).unwrap();
        let copies = plan
            .iter()
            .filter(|a| matches!(a.kind, ActionKind::Copy { .. }))
            .count();
        assert_eq!(copies, 1);
    }

    #[test]
    fn move_removes_the_originals_only_after_a_good_copy() {
        let f = fx();
        put(&f.l, "d/a.txt", "A");
        put(&f.l, "solo.txt", "S");
        let rels = vec![pb("d"), pb("solo.txt")];
        let rep = move_items(&f.l, &f.r, Side::Left, &rels, &CancelToken::new(), &|_| {}).unwrap();
        assert!(rep.failed.is_empty(), "{:?}", rep.failed);
        assert!(!f.l.join("d").exists());
        assert!(!f.l.join("solo.txt").exists());
        assert_eq!(fs::read_to_string(f.r.join("d/a.txt")).unwrap(), "A");
        assert_eq!(fs::read_to_string(f.r.join("solo.txt")).unwrap(), "S");
    }

    #[test]
    fn a_failed_copy_leaves_the_originals_in_place() {
        let f = fx();
        put(&f.l, "x", "file on the left");
        // A folder already sits where the file would go, so the copy fails.
        fs::create_dir_all(f.r.join("x/inner")).unwrap();
        let rep = move_items(
            &f.l,
            &f.r,
            Side::Left,
            &[pb("x")],
            &CancelToken::new(),
            &|_| {},
        )
        .unwrap();
        assert!(!rep.failed.is_empty());
        assert!(f.l.join("x").exists(), "source must survive a failed move");
    }

    #[test]
    fn delete_permanent_handles_files_and_folders() {
        let f = fx();
        put(&f.l, "d/a.txt", "A");
        put(&f.l, "keep.txt", "K");
        let fails = remove_items(&f.l, &[pb("d"), pb("d/a.txt")], DeleteMode::Permanent);
        assert!(fails.is_empty(), "{fails:?}");
        assert!(!f.l.join("d").exists());
        assert!(f.l.join("keep.txt").exists());
        let fails = remove_items(&f.l, &[pb("missing")], DeleteMode::Permanent);
        assert_eq!(fails.len(), 1);
    }

    #[test]
    fn unsafe_paths_are_refused() {
        let f = fx();
        assert!(plan_copy(&f.l, Side::Left, &[pb("../x")]).is_err());
        assert!(!remove_items(&f.l, &[pb("../x")], DeleteMode::Permanent).is_empty());
        assert!(rename_item(&f.l, Path::new("../x"), "y").is_err());
    }

    #[test]
    fn rename_validates_and_refuses_to_clobber() {
        let f = fx();
        put(&f.l, "d/a.txt", "A");
        put(&f.l, "d/b.txt", "B");
        assert_eq!(
            rename_item(&f.l, Path::new("d/a.txt"), " c.txt ").unwrap(),
            pb("d/c.txt")
        );
        assert!(f.l.join("d/c.txt").exists() && !f.l.join("d/a.txt").exists());
        assert!(rename_item(&f.l, Path::new("d/c.txt"), "b.txt").is_err());
        assert_eq!(fs::read_to_string(f.l.join("d/b.txt")).unwrap(), "B");
        for bad in ["", "  ", "a/b", "a\\b", ".", ".."] {
            assert!(
                rename_item(&f.l, Path::new("d/c.txt"), bad).is_err(),
                "{bad:?}"
            );
        }
        // Renaming a folder keeps its contents; the same name is a no-op.
        assert_eq!(rename_item(&f.l, Path::new("d"), "e").unwrap(), pb("e"));
        assert!(f.l.join("e/b.txt").exists());
        assert_eq!(rename_item(&f.l, Path::new("e"), "e").unwrap(), pb("e"));
    }

    #[test]
    fn progress_is_reported() {
        let f = fx();
        put(&f.l, "a.txt", "A");
        let n = AtomicUsize::new(0);
        copy_items(
            &f.l,
            &f.r,
            Side::Left,
            &[pb("a.txt")],
            &CancelToken::new(),
            &|_| {
                n.fetch_add(1, Ordering::Relaxed);
            },
        )
        .unwrap();
        assert!(n.load(Ordering::Relaxed) > 0);
    }
}
