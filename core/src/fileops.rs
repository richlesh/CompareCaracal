//! Operations on selected items: copy, move, delete and rename.
//!
//! Unlike a sync, these act on exactly what the user picked. Folders are
//! handled with everything inside them, and compare filters are not applied.

use crate::sync::{
    execute_partial, Action, ActionKind, DeleteMode, ExecOptions, ExecProgress, Report, Side,
};
use crate::{CancelToken, Error, Result};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;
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

/// Modification times closer than this count as equal (FAT keeps 2 seconds).
pub const SAME_TIME_TOLERANCE: Duration = Duration::from_secs(2);

/// What a copy has to do, and what it can leave alone.
#[derive(Debug, Default)]
pub struct CopyPlan {
    pub actions: Vec<Action>,
    /// Files not in `actions` because the target already has the same size and
    /// modification time.
    pub skipped: usize,
}

/// True when `dst` is a regular file with the same size and (within
/// [`SAME_TIME_TOLERANCE`]) the same modification time as the source file.
/// Links are never treated as unchanged.
fn unchanged(src: &fs::Metadata, dst: &Path) -> bool {
    if !src.is_file() {
        return false;
    }
    let Ok(d) = fs::symlink_metadata(dst) else {
        return false;
    };
    if !d.is_file() || d.len() != src.len() {
        return false;
    }
    match (src.modified(), d.modified()) {
        (Ok(a), Ok(b)) => {
            let gap = a.duration_since(b).unwrap_or_else(|e| e.duration());
            gap <= SAME_TIME_TOLERANCE
        }
        _ => false,
    }
}

/// Actions that copy `rels` (relative to `from_root`, on side `from`) to the
/// same relative place under `to_root`. With `skip_same`, a file whose target
/// already has the same size and modification time is left out, so copying
/// onto a folder of the same name transfers only what differs or is new.
pub fn plan_copy(
    from_root: &Path,
    to_root: &Path,
    from: Side,
    rels: &[PathBuf],
    skip_same: bool,
) -> Result<CopyPlan> {
    let mut plan = CopyPlan::default();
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
            plan.actions.push(mkdir(rel.clone()));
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
                    plan.actions.push(mkdir(sub));
                } else {
                    let emd = entry.metadata().ok();
                    if skip_same
                        && emd
                            .as_ref()
                            .is_some_and(|m| unchanged(m, &to_root.join(&sub)))
                    {
                        plan.skipped += 1;
                        continue;
                    }
                    let bytes = emd.map(|m| m.len()).unwrap_or(0);
                    plan.actions.push(copy(sub, bytes));
                }
            }
        } else if skip_same && unchanged(&md, &to_root.join(&rel)) {
            plan.skipped += 1;
        } else {
            plan.actions.push(copy(rel, md.len()));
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
/// compare roots; the items live on side `from`. Files the other side already
/// has with the same size and date are skipped (and counted in
/// `Report::skipped`). If the user stops it, the report holds what was copied
/// so far, with `cancelled` set.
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
    let to_root = if from == Side::Left {
        right_root
    } else {
        left_root
    };
    let plan = plan_copy(from_root, to_root, from, rels, true)?;
    let mut report = execute_partial(
        &plan.actions,
        left_root,
        right_root,
        &ExecOptions::default(),
        cancel,
        progress,
    )?;
    report.skipped = plan.skipped;
    Ok(report)
}

/// Move the items to the other side: copy them, then remove the originals.
/// Nothing is removed unless every copy succeeded and the move was not
/// stopped, so a stop never loses anything (some items may then exist on both
/// sides).
pub fn move_items(
    left_root: &Path,
    right_root: &Path,
    from: Side,
    rels: &[PathBuf],
    cancel: &CancelToken,
    progress: &(dyn Fn(ExecProgress) + Sync),
) -> Result<Report> {
    let mut report = copy_items(left_root, right_root, from, rels, cancel, progress)?;
    if cancel.is_cancelled() {
        report.cancelled = true;
    }
    if !report.cancelled && report.failed.is_empty() {
        let from_root = if from == Side::Left {
            left_root
        } else {
            right_root
        };
        let removed = remove_items_with(
            from_root,
            rels,
            DeleteMode::Permanent,
            &CancelToken::new(),
            &|_| {},
        );
        report.failed.extend(removed.failed);
        report.touched.extend(removed.touched);
    }
    Ok(report)
}

/// What a delete did.
#[derive(Debug, Default)]
pub struct RemoveReport {
    /// Files and links removed (an item sent to the Trash counts by its kind).
    pub files: usize,
    /// Folders removed.
    pub folders: usize,
    pub failed: Vec<(PathBuf, String)>,
    /// The user stopped it; what was already removed stays removed.
    pub cancelled: bool,
    /// Each file and folder removed (a Trash item by its top-level path).
    pub touched: Vec<PathBuf>,
}

/// Delete the items (folders with their contents). Returns the failures.
pub fn remove_items(root: &Path, rels: &[PathBuf], mode: DeleteMode) -> Vec<(PathBuf, String)> {
    remove_items_with(root, rels, mode, &CancelToken::new(), &|_| {}).failed
}

/// Delete the items one at a time, reporting each and stopping between them
/// when `cancel` is set. With [`DeleteMode::Permanent`] a folder is emptied
/// file by file, so a big folder reports progress and can be stopped part way
/// through; with [`DeleteMode::Trash`] each selected item goes to the Trash as
/// a whole.
pub fn remove_items_with(
    root: &Path,
    rels: &[PathBuf],
    mode: DeleteMode,
    cancel: &CancelToken,
    progress: &(dyn Fn(ExecProgress) + Sync),
) -> RemoveReport {
    let mut report = RemoveReport::default();
    let rels = prune_nested(rels);
    // Count the steps first so the progress bar knows the total.
    let total: usize = match mode {
        DeleteMode::Trash => rels.len(),
        DeleteMode::Permanent => rels
            .iter()
            .map(|r| {
                let p = root.join(r);
                match fs::symlink_metadata(&p) {
                    Ok(md) if md.is_dir() => WalkDir::new(&p).into_iter().count(),
                    _ => 1,
                }
            })
            .sum(),
    };
    let mut done = 0usize;
    let report_step = |done: usize, current: &Path| {
        progress(ExecProgress {
            actions_done: done,
            actions_total: total,
            bytes_done: 0,
            bytes_total: 0,
            current: current.to_path_buf(),
        })
    };
    'items: for rel in rels {
        if cancel.is_cancelled() {
            report.cancelled = true;
            break;
        }
        if let Err(e) = check_rel(&rel) {
            report.failed.push((rel, e.to_string()));
            continue;
        }
        let p = root.join(&rel);
        let md = match fs::symlink_metadata(&p) {
            Ok(m) => m,
            Err(e) => {
                report.failed.push((rel, Error::io(&p, e).to_string()));
                continue;
            }
        };
        match mode {
            DeleteMode::Trash => {
                report_step(done, &rel);
                match trash::delete(&p) {
                    Ok(()) => {
                        if md.is_dir() {
                            report.folders += 1;
                        } else {
                            report.files += 1;
                        }
                        report.touched.push(rel);
                    }
                    Err(e) => report.failed.push((
                        rel,
                        Error::Other(format!("{}: {e}", p.display())).to_string(),
                    )),
                }
                done += 1;
            }
            DeleteMode::Permanent if md.is_dir() => {
                let mut item_failed = false;
                for entry in WalkDir::new(&p).contents_first(true) {
                    if cancel.is_cancelled() {
                        report.cancelled = true;
                        break 'items;
                    }
                    let entry = match entry {
                        Ok(e) => e,
                        Err(e) => {
                            item_failed = true;
                            report.failed.push((rel.clone(), e.to_string()));
                            continue;
                        }
                    };
                    let sub = rel.join(entry.path().strip_prefix(&p).unwrap());
                    report_step(done, &sub);
                    let is_dir = entry.file_type().is_dir();
                    let res = if is_dir {
                        fs::remove_dir(entry.path())
                    } else {
                        fs::remove_file(entry.path())
                    };
                    match res {
                        Ok(()) => {
                            if is_dir {
                                report.folders += 1;
                            } else {
                                report.files += 1;
                            }
                            report.touched.push(sub);
                        }
                        // A folder that cannot be emptied is already explained
                        // by the file that failed.
                        Err(_) if item_failed && is_dir => {}
                        Err(e) => {
                            item_failed = true;
                            report
                                .failed
                                .push((sub, Error::io(entry.path(), e).to_string()));
                        }
                    }
                    done += 1;
                }
            }
            DeleteMode::Permanent => {
                report_step(done, &rel);
                match fs::remove_file(&p) {
                    Ok(()) => {
                        report.files += 1;
                        report.touched.push(rel);
                    }
                    Err(e) => report.failed.push((rel, Error::io(&p, e).to_string())),
                }
                done += 1;
            }
        }
    }
    if !report.cancelled {
        report_step(total, Path::new(""));
    }
    report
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

    fn mtime_secs(p: &Path) -> i64 {
        filetime::FileTime::from_last_modification_time(&fs::metadata(p).unwrap()).unix_seconds()
    }

    fn set_dir_mtime(p: &Path, secs: i64) {
        filetime::set_file_mtime(p, filetime::FileTime::from_unix_time(secs, 0)).unwrap();
    }

    #[test]
    fn copied_folders_get_their_source_dates() {
        let f = fx();
        put(&f.l, "d/a.txt", "A");
        put(&f.l, "d/sub/b.txt", "B");
        fs::create_dir_all(f.l.join("d/empty")).unwrap();
        // Dates are set last, after the files went in.
        set_dir_mtime(&f.l.join("d/sub"), 1_000_000);
        set_dir_mtime(&f.l.join("d/empty"), 1_100_000);
        set_dir_mtime(&f.l.join("d"), 1_200_000);
        let rep = copy(&f, Side::Left, &["d"]);
        assert!(rep.failed.is_empty(), "{:?}", rep.failed);
        assert_eq!(mtime_secs(&f.r.join("d")), 1_200_000);
        assert_eq!(mtime_secs(&f.r.join("d/sub")), 1_000_000);
        assert_eq!(mtime_secs(&f.r.join("d/empty")), 1_100_000);
    }

    #[test]
    fn parent_folders_created_for_a_single_file_get_their_source_dates() {
        let f = fx();
        put(&f.l, "a/b/c.txt", "C");
        set_dir_mtime(&f.l.join("a/b"), 1_300_000);
        set_dir_mtime(&f.l.join("a"), 1_400_000);
        let rep = copy(&f, Side::Left, &["a/b/c.txt"]);
        assert!(rep.failed.is_empty(), "{:?}", rep.failed);
        assert_eq!(mtime_secs(&f.r.join("a/b")), 1_300_000);
        assert_eq!(mtime_secs(&f.r.join("a")), 1_400_000);
    }

    #[test]
    fn folders_that_already_existed_are_left_alone() {
        let f = fx();
        put(&f.l, "d/new.txt", "N");
        set_dir_mtime(&f.l.join("d"), 1_000_000);
        fs::create_dir_all(f.r.join("d")).unwrap();
        set_dir_mtime(&f.r.join("d"), 1_500_000);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(f.l.join("d"), fs::Permissions::from_mode(0o700)).unwrap();
            fs::set_permissions(f.r.join("d"), fs::Permissions::from_mode(0o755)).unwrap();
        }
        let rep = copy(&f, Side::Left, &["d"]);
        assert!(rep.failed.is_empty(), "{:?}", rep.failed);
        assert_ne!(
            mtime_secs(&f.r.join("d")),
            1_000_000,
            "not given the source date"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(f.r.join("d")).unwrap().permissions().mode() & 0o7777;
            assert_eq!(mode, 0o755, "its own permissions are kept");
        }
    }

    #[cfg(unix)]
    #[test]
    fn copied_folders_get_their_source_permissions_even_read_only_ones() {
        use std::os::unix::fs::PermissionsExt;
        let f = fx();
        put(&f.l, "d/private/p.txt", "P");
        put(&f.l, "d/locked/l.txt", "L");
        fs::set_permissions(f.l.join("d/private"), fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(f.l.join("d"), fs::Permissions::from_mode(0o750)).unwrap();
        // A read-only folder: its files must still be copied into it first.
        fs::set_permissions(f.l.join("d/locked"), fs::Permissions::from_mode(0o555)).unwrap();
        set_dir_mtime(&f.l.join("d/locked"), 1_000_000);
        let rep = copy(&f, Side::Left, &["d"]);
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o7777;
        let result = (
            rep.failed.clone(),
            mode(&f.r.join("d")),
            mode(&f.r.join("d/private")),
            mode(&f.r.join("d/locked")),
            fs::read_to_string(f.r.join("d/locked/l.txt")).ok(),
            mtime_secs(&f.r.join("d/locked")),
        );
        // Let the temp folders be cleaned up.
        for root in [&f.l, &f.r] {
            let _ = fs::set_permissions(root.join("d/locked"), fs::Permissions::from_mode(0o755));
        }
        assert!(result.0.is_empty(), "{:?}", result.0);
        assert_eq!(result.1, 0o750);
        assert_eq!(result.2, 0o700);
        assert_eq!(result.3, 0o555);
        assert_eq!(result.4.as_deref(), Some("L"));
        assert_eq!(result.5, 1_000_000);
    }

    #[test]
    fn a_move_keeps_folder_dates_too() {
        let f = fx();
        put(&f.l, "m/x.txt", "X");
        set_dir_mtime(&f.l.join("m"), 1_600_000);
        let rels = vec![pb("m")];
        let rep = move_items(&f.l, &f.r, Side::Left, &rels, &CancelToken::new(), &|_| {}).unwrap();
        assert!(rep.failed.is_empty(), "{:?}", rep.failed);
        assert!(!f.l.join("m").exists());
        assert_eq!(mtime_secs(&f.r.join("m")), 1_600_000);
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
        put(&f.l, "a.txt", "new and longer");
        put(&f.l, "b.txt", "new");
        put(&f.r, "a.txt", "old");
        let plan = plan_copy(&f.l, &f.r, Side::Left, &[pb("a.txt"), pb("b.txt")], true).unwrap();
        assert_eq!(existing_targets(&plan.actions, &f.r), 1);
        copy(&f, Side::Left, &["a.txt", "b.txt"]);
        assert_eq!(
            fs::read_to_string(f.r.join("a.txt")).unwrap(),
            "new and longer"
        );
    }

    #[test]
    fn selecting_a_folder_and_its_child_copies_once() {
        let f = fx();
        put(&f.l, "d/a.txt", "A");
        let plan = plan_copy(&f.l, &f.r, Side::Left, &[pb("d/a.txt"), pb("d")], true).unwrap();
        let copies = plan
            .actions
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
    fn stopping_a_move_keeps_the_originals_and_the_files_already_copied() {
        let f = fx();
        for n in 0..6 {
            put(&f.l, &format!("f{n}.txt"), "data");
        }
        let rels: Vec<PathBuf> = (0..6).map(|n| pb(&format!("f{n}.txt"))).collect();
        let cancel = CancelToken::new();
        let seen = AtomicUsize::new(0);
        // Stop once three files have been copied.
        let r = move_items(&f.l, &f.r, Side::Left, &rels, &cancel, &|p| {
            if p.actions_done >= 3 {
                seen.fetch_add(1, Ordering::Relaxed);
                cancel.cancel();
            }
        });
        assert!(r.unwrap().cancelled);
        for n in 0..6 {
            assert!(
                f.l.join(format!("f{n}.txt")).exists(),
                "original {n} must survive"
            );
        }
        let copied = (0..6)
            .filter(|n| f.r.join(format!("f{n}.txt")).exists())
            .count();
        assert!((3..6).contains(&copied), "copied {copied}");
        // No half-written files are left behind.
        let stray = fs::read_dir(&f.r)
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .contains("cctmp")
            })
            .count();
        assert_eq!(stray, 0);
    }

    #[test]
    fn stopping_right_after_the_last_copy_still_keeps_the_originals() {
        let f = fx();
        put(&f.l, "only.txt", "data");
        let cancel = CancelToken::new();
        let r = move_items(&f.l, &f.r, Side::Left, &[pb("only.txt")], &cancel, &|p| {
            if p.actions_done >= p.actions_total {
                cancel.cancel();
            }
        });
        assert!(r.unwrap().cancelled);
        assert!(
            f.l.join("only.txt").exists(),
            "the original must not be removed"
        );
        assert!(f.r.join("only.txt").exists());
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
    fn reports_list_what_was_touched() {
        let f = fx();
        put(&f.l, "d/a.txt", "A");
        put(&f.l, "d/sub/b.txt", "BB");
        let never = CancelToken::new();
        let rep = copy_items(&f.l, &f.r, Side::Left, &[pb("d")], &never, &|_| {}).unwrap();
        let mut touched = rep.touched.clone();
        touched.sort();
        assert_eq!(
            touched,
            vec![pb("d"), pb("d/a.txt"), pb("d/sub"), pb("d/sub/b.txt")]
        );
        let mut copied = rep.copied.clone();
        copied.sort();
        assert_eq!(copied, vec![pb("d/a.txt"), pb("d/sub/b.txt")]);

        let rep = move_items(&f.l, &f.r, Side::Left, &[pb("d")], &never, &|_| {}).unwrap();
        assert!(rep.touched.contains(&pb("d")), "{:?}", rep.touched);
        assert!(rep.touched.contains(&pb("d/a.txt")));

        let removed = remove_items_with(&f.r, &[pb("d")], DeleteMode::Permanent, &never, &|_| {});
        let mut touched = removed.touched;
        touched.sort();
        assert_eq!(
            touched,
            vec![pb("d"), pb("d/a.txt"), pb("d/sub"), pb("d/sub/b.txt")]
        );
    }

    #[test]
    fn copy_counts_files_and_folders() {
        let f = fx();
        put(&f.l, "d/a.txt", "A");
        put(&f.l, "d/sub/b.txt", "BB");
        put(&f.l, "solo.txt", "S");
        let rep = copy_items(
            &f.l,
            &f.r,
            Side::Left,
            &[pb("d"), pb("solo.txt")],
            &CancelToken::new(),
            &|_| {},
        )
        .unwrap();
        assert_eq!((rep.files, rep.folders), (3, 2), "{rep:?}");
        assert_eq!(rep.bytes_copied, 4);
        assert!(!rep.cancelled);
    }

    #[test]
    fn a_stopped_copy_reports_what_was_done() {
        let f = fx();
        for n in 0..6 {
            put(&f.l, &format!("f{n}.txt"), "x");
        }
        let rels: Vec<PathBuf> = (0..6).map(|n| pb(&format!("f{n}.txt"))).collect();
        let cancel = CancelToken::new();
        let rep = copy_items(&f.l, &f.r, Side::Left, &rels, &cancel, &|p| {
            if p.actions_done >= 2 {
                cancel.cancel();
            }
        })
        .unwrap();
        assert!(rep.cancelled);
        assert!((2..6).contains(&rep.files), "{rep:?}");
        let on_disk = (0..6)
            .filter(|n| f.r.join(format!("f{n}.txt")).exists())
            .count();
        assert_eq!(on_disk, rep.files, "the count matches what is on disk");
    }

    #[test]
    fn delete_reports_each_file_and_ends_complete() {
        let f = fx();
        put(&f.l, "d/a.txt", "A");
        put(&f.l, "d/sub/b.txt", "B");
        put(&f.l, "solo.txt", "S");
        let seen = std::sync::Mutex::new(Vec::<ExecProgress>::new());
        let rep = remove_items_with(
            &f.l,
            &[pb("d"), pb("solo.txt")],
            DeleteMode::Permanent,
            &CancelToken::new(),
            &|p| seen.lock().unwrap().push(p),
        );
        assert!(rep.failed.is_empty() && !rep.cancelled, "{rep:?}");
        assert_eq!((rep.files, rep.folders), (3, 2));
        assert!(!f.l.join("d").exists() && !f.l.join("solo.txt").exists());
        let seen = seen.into_inner().unwrap();
        let names: Vec<String> = seen
            .iter()
            .map(|p| p.current.to_string_lossy().replace('\\', "/"))
            .collect();
        for want in ["d/a.txt", "d/sub/b.txt", "solo.txt"] {
            assert!(
                names.contains(&want.to_string()),
                "{want} not reported: {names:?}"
            );
        }
        assert!(seen.iter().all(|p| p.actions_total == 5));
        let last = seen.last().unwrap();
        assert_eq!((last.actions_done, last.actions_total), (5, 5));
    }

    #[test]
    fn stopping_a_delete_leaves_the_rest_in_place() {
        let f = fx();
        for n in 0..8 {
            put(&f.l, &format!("many/f{n}.txt"), "x");
        }
        let cancel = CancelToken::new();
        let rep = remove_items_with(&f.l, &[pb("many")], DeleteMode::Permanent, &cancel, &|p| {
            if p.actions_done >= 3 {
                cancel.cancel();
            }
        });
        assert!(rep.cancelled);
        assert!(f.l.join("many").exists(), "the folder was not finished");
        let left = fs::read_dir(f.l.join("many")).unwrap().count();
        assert_eq!(
            rep.files + left,
            8,
            "every file is either deleted or still there"
        );
        assert!(rep.files >= 3 && left >= 1);
        // Stopping before anything starts removes nothing.
        let t = CancelToken::new();
        t.cancel();
        let rep = remove_items_with(&f.l, &[pb("many")], DeleteMode::Permanent, &t, &|_| {});
        assert!(rep.cancelled && rep.files == 0 && rep.folders == 0);
    }

    #[test]
    fn a_missing_item_is_reported_and_the_rest_still_deleted() {
        let f = fx();
        put(&f.l, "ok.txt", "K");
        let rep = remove_items_with(
            &f.l,
            &[pb("missing"), pb("ok.txt")],
            DeleteMode::Permanent,
            &CancelToken::new(),
            &|_| {},
        );
        assert_eq!(rep.failed.len(), 1);
        assert_eq!(rep.failed[0].0, pb("missing"));
        assert_eq!(rep.files, 1);
        assert!(!f.l.join("ok.txt").exists());
    }

    fn stamp(root: &Path, rel: &str, secs: i64) {
        filetime::set_file_mtime(root.join(rel), filetime::FileTime::from_unix_time(secs, 0))
            .unwrap();
    }

    #[test]
    fn copying_onto_a_same_named_folder_transfers_only_what_differs_or_is_new() {
        let f = fx();
        put(&f.l, "d/same.txt", "same text");
        put(&f.r, "d/same.txt", "same text");
        stamp(&f.l, "d/same.txt", 1_000_000);
        stamp(&f.r, "d/same.txt", 1_000_000);
        put(&f.l, "d/changed.txt", "new longer version");
        put(&f.r, "d/changed.txt", "old");
        put(&f.l, "d/retimed.txt", "abcd");
        put(&f.r, "d/retimed.txt", "abcd");
        stamp(&f.l, "d/retimed.txt", 5_000_000);
        stamp(&f.r, "d/retimed.txt", 1_000_000);
        put(&f.l, "d/unique.txt", "only on the left");
        put(&f.r, "d/extra.txt", "only on the right");
        let rep = copy_items(
            &f.l,
            &f.r,
            Side::Left,
            &[pb("d")],
            &CancelToken::new(),
            &|_| {},
        )
        .unwrap();
        assert!(rep.failed.is_empty(), "{:?}", rep.failed);
        assert_eq!(rep.files, 3, "changed, retimed and unique");
        assert_eq!(rep.skipped, 1, "same.txt was already there");
        assert_eq!(rep.folders, 0, "d already existed");
        assert_eq!(
            fs::read_to_string(f.r.join("d/changed.txt")).unwrap(),
            "new longer version"
        );
        assert_eq!(
            fs::read_to_string(f.r.join("d/unique.txt")).unwrap(),
            "only on the left"
        );
        assert!(
            f.r.join("d/extra.txt").exists(),
            "files only on the target are left alone"
        );
    }

    #[test]
    fn skipped_files_are_not_touched_at_all() {
        let f = fx();
        put(&f.l, "d/same.txt", "AAAA");
        put(&f.r, "d/same.txt", "BBBB"); // same size, will be given the same time
        stamp(&f.l, "d/same.txt", 2_000_000);
        stamp(&f.r, "d/same.txt", 2_000_000);
        let names = std::sync::Mutex::new(Vec::<String>::new());
        let rep = copy_items(
            &f.l,
            &f.r,
            Side::Left,
            &[pb("d")],
            &CancelToken::new(),
            &|p| {
                names
                    .lock()
                    .unwrap()
                    .push(p.current.to_string_lossy().into_owned())
            },
        )
        .unwrap();
        assert_eq!((rep.files, rep.skipped), (0, 1));
        // Same size and date means "the same": the target is not rewritten.
        assert_eq!(fs::read_to_string(f.r.join("d/same.txt")).unwrap(), "BBBB");
        assert!(!names
            .into_inner()
            .unwrap()
            .iter()
            .any(|n| n.contains("same.txt")));
    }

    #[test]
    fn a_time_gap_within_two_seconds_counts_as_the_same() {
        let f = fx();
        put(&f.l, "near.txt", "data");
        put(&f.r, "near.txt", "data");
        stamp(&f.l, "near.txt", 3_000_001);
        stamp(&f.r, "near.txt", 3_000_000);
        put(&f.l, "far.txt", "data");
        put(&f.r, "far.txt", "data");
        stamp(&f.l, "far.txt", 3_000_010);
        stamp(&f.r, "far.txt", 3_000_000);
        let plan = plan_copy(
            &f.l,
            &f.r,
            Side::Left,
            &[pb("near.txt"), pb("far.txt")],
            true,
        )
        .unwrap();
        assert_eq!(plan.skipped, 1);
        assert_eq!(plan.actions.len(), 1);
        assert_eq!(plan.actions[0].rel, pb("far.txt"));
        // With skipping off, everything is copied.
        let all = plan_copy(
            &f.l,
            &f.r,
            Side::Left,
            &[pb("near.txt"), pb("far.txt")],
            false,
        )
        .unwrap();
        assert_eq!((all.skipped, all.actions.len()), (0, 2));
    }

    #[test]
    fn a_single_file_that_is_already_there_is_not_copied() {
        let f = fx();
        put(&f.l, "one.txt", "data");
        put(&f.r, "one.txt", "data");
        stamp(&f.l, "one.txt", 4_000_000);
        stamp(&f.r, "one.txt", 4_000_000);
        let rep = copy_items(
            &f.l,
            &f.r,
            Side::Left,
            &[pb("one.txt")],
            &CancelToken::new(),
            &|_| {},
        )
        .unwrap();
        assert_eq!((rep.files, rep.skipped), (0, 1));
    }

    #[test]
    fn moving_removes_the_original_even_when_the_target_already_had_it() {
        let f = fx();
        put(&f.l, "d/same.txt", "same");
        put(&f.r, "d/same.txt", "same");
        stamp(&f.l, "d/same.txt", 6_000_000);
        stamp(&f.r, "d/same.txt", 6_000_000);
        put(&f.l, "d/new.txt", "fresh");
        let rep = move_items(
            &f.l,
            &f.r,
            Side::Left,
            &[pb("d")],
            &CancelToken::new(),
            &|_| {},
        )
        .unwrap();
        assert!(rep.failed.is_empty() && !rep.cancelled, "{rep:?}");
        assert_eq!((rep.files, rep.skipped), (1, 1));
        assert!(!f.l.join("d").exists(), "the folder is moved");
        assert!(f.r.join("d/same.txt").exists() && f.r.join("d/new.txt").exists());
    }

    #[test]
    fn unsafe_paths_are_refused() {
        let f = fx();
        assert!(plan_copy(&f.l, &f.r, Side::Left, &[pb("../x")], true).is_err());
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
    fn progress_names_each_item_as_it_starts_and_ends_complete() {
        let f = fx();
        put(&f.l, "one.txt", "1111");
        put(&f.l, "d/two.txt", "22222222");
        let seen = std::sync::Mutex::new(Vec::<ExecProgress>::new());
        copy_items(
            &f.l,
            &f.r,
            Side::Left,
            &[pb("one.txt"), pb("d")],
            &CancelToken::new(),
            &|p| seen.lock().unwrap().push(p),
        )
        .unwrap();
        let seen = seen.into_inner().unwrap();
        let names: Vec<String> = seen
            .iter()
            .map(|p| p.current.to_string_lossy().replace('\\', "/"))
            .collect();
        assert!(names.contains(&"one.txt".to_string()), "{names:?}");
        assert!(names.contains(&"d/two.txt".to_string()), "{names:?}");
        // Work was reported while it ran, and the last report is 100%.
        assert!(seen.iter().any(|p| p.actions_done < p.actions_total));
        let last = seen.last().unwrap();
        assert_eq!(last.actions_done, last.actions_total);
        assert_eq!(last.bytes_done, last.bytes_total);
        assert_eq!(last.bytes_total, 12);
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
