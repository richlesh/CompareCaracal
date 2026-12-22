//! Synchronization: build a plan from a comparison, then execute it.
//!
//! Planning is separate from execution so the UI can show a dry run, let the
//! user deselect items, and so each step is testable.

use crate::compare::{DiffEntry, DiffResult, Newer, Status};
use crate::scan::EntryKind;
use crate::{CancelToken, Error, Result};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Side {
    Left,
    Right,
}

impl Side {
    pub fn other(self) -> Side {
        match self {
            Side::Left => Side::Right,
            Side::Right => Side::Left,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncMode {
    /// Make `to` identical to `from`: copy new and changed items, delete
    /// items that exist only on `to`.
    Mirror { from: Side },
    /// Copy new items and items that are newer on `from`. Never deletes.
    Update { from: Side },
    /// Copy new items both ways and the newer version of changed files.
    /// Never deletes. Files that differ with no clear newer side are skipped.
    TwoWay,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActionKind {
    /// Copy a file (or recreate a symlink) from a side to the other.
    Copy { from: Side },
    /// Create a folder on a side.
    MakeDir { on: Side },
    /// Delete a file or empty folder on a side.
    Delete { on: Side },
    /// Listed for information; does nothing (conflicts, errors).
    Skip,
}

#[derive(Clone, Debug)]
pub struct Action {
    pub kind: ActionKind,
    pub rel: PathBuf,
    pub is_dir: bool,
    /// Bytes to transfer (copies only).
    pub bytes: u64,
    /// Only selected actions run. Skips are never selected.
    pub selected: bool,
    pub note: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlanSummary {
    pub copies: usize,
    pub dirs: usize,
    pub deletes: usize,
    pub skipped: usize,
    pub bytes: u64,
}

pub fn summarize(plan: &[Action]) -> PlanSummary {
    let mut s = PlanSummary::default();
    for a in plan {
        if !a.selected {
            if a.kind == ActionKind::Skip {
                s.skipped += 1;
            }
            continue;
        }
        match a.kind {
            ActionKind::Copy { .. } => {
                s.copies += 1;
                s.bytes += a.bytes;
            }
            ActionKind::MakeDir { .. } => s.dirs += 1,
            ActionKind::Delete { .. } => s.deletes += 1,
            ActionKind::Skip => s.skipped += 1,
        }
    }
    s
}

fn meta_of(e: &DiffEntry, side: Side) -> Option<&crate::scan::Meta> {
    match side {
        Side::Left => e.left.as_ref(),
        Side::Right => e.right.as_ref(),
    }
}

fn newer_side(e: &DiffEntry) -> Option<Side> {
    e.newer.map(|n| match n {
        Newer::Left => Side::Left,
        Newer::Right => Side::Right,
    })
}

fn copy_or_mkdir(e: &DiffEntry, from: Side) -> Action {
    let src = meta_of(e, from);
    if matches!(src.map(|m| m.kind), Some(EntryKind::Dir)) {
        Action {
            kind: ActionKind::MakeDir { on: from.other() },
            rel: e.rel.clone(),
            is_dir: true,
            bytes: 0,
            selected: true,
            note: None,
        }
    } else {
        Action {
            kind: ActionKind::Copy { from },
            rel: e.rel.clone(),
            is_dir: false,
            bytes: src.map(|m| m.size).unwrap_or(0),
            selected: true,
            note: None,
        }
    }
}

fn skip(e: &DiffEntry, why: &str) -> Action {
    Action {
        kind: ActionKind::Skip,
        rel: e.rel.clone(),
        is_dir: e.is_dir(),
        bytes: 0,
        selected: false,
        note: Some(why.to_string()),
    }
}

fn delete(e: &DiffEntry, on: Side) -> Action {
    Action {
        kind: ActionKind::Delete { on },
        rel: e.rel.clone(),
        is_dir: meta_of(e, on)
            .map(|m| m.kind == EntryKind::Dir)
            .unwrap_or(false),
        bytes: 0,
        selected: true,
        note: None,
    }
}

/// Build the list of actions that carry out `mode` for a comparison.
///
/// Order: folder creation and copies in tree order (folders before their
/// contents), then deletions deepest-first, so a folder is emptied before it
/// is removed.
pub fn build_plan(result: &DiffResult, mode: SyncMode) -> Vec<Action> {
    let mut forward: Vec<Action> = Vec::new();
    let mut deletes: Vec<Action> = Vec::new();
    for e in &result.entries {
        match (mode, e.status) {
            (_, Status::Identical) => {}
            (_, Status::Error) => forward.push(skip(
                e,
                e.error.as_deref().unwrap_or("could not be compared"),
            )),

            (SyncMode::Mirror { from }, Status::LeftOnly | Status::RightOnly) => {
                let present = if e.status == Status::LeftOnly {
                    Side::Left
                } else {
                    Side::Right
                };
                if present == from {
                    forward.push(copy_or_mkdir(e, from));
                } else {
                    deletes.push(delete(e, present));
                }
            }
            (SyncMode::Mirror { from }, Status::Different) => {
                forward.push(copy_or_mkdir(e, from));
            }
            (SyncMode::Mirror { from }, Status::TypeMismatch) => {
                deletes.push(delete(e, from.other()));
                forward.push(copy_or_mkdir(e, from));
            }

            (SyncMode::Update { from }, Status::LeftOnly | Status::RightOnly) => {
                let present = if e.status == Status::LeftOnly {
                    Side::Left
                } else {
                    Side::Right
                };
                if present == from {
                    forward.push(copy_or_mkdir(e, from));
                }
            }
            (SyncMode::Update { from }, Status::Different) => {
                if newer_side(e) == Some(from) {
                    forward.push(copy_or_mkdir(e, from));
                } else {
                    forward.push(skip(e, "destination is newer or times are equal"));
                }
            }
            (SyncMode::Update { .. }, Status::TypeMismatch) => {
                forward.push(skip(e, "file and folder with the same name"));
            }

            (SyncMode::TwoWay, Status::LeftOnly) => forward.push(copy_or_mkdir(e, Side::Left)),
            (SyncMode::TwoWay, Status::RightOnly) => forward.push(copy_or_mkdir(e, Side::Right)),
            (SyncMode::TwoWay, Status::Different) => match newer_side(e) {
                Some(s) => forward.push(copy_or_mkdir(e, s)),
                None => forward.push(skip(e, "conflict: contents differ, no newer side")),
            },
            (SyncMode::TwoWay, Status::TypeMismatch) => {
                forward.push(skip(e, "file and folder with the same name"));
            }
        }
    }
    // Deepest first; entries arrive in tree order so reversing does that.
    deletes.reverse();
    // Mirror's type-mismatch delete must precede its copy, so run deletes of
    // mismatched entries first: keep them ahead of the forward list.
    let (mismatch_deletes, tail_deletes): (Vec<_>, Vec<_>) = deletes.into_iter().partition(|d| {
        result
            .entries
            .iter()
            .any(|e| e.rel == d.rel && e.status == Status::TypeMismatch)
    });
    let mut plan = mismatch_deletes;
    plan.extend(forward);
    plan.extend(tail_deletes);
    plan
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum DeleteMode {
    /// Move to the operating system's trash.
    #[default]
    Trash,
    /// Remove permanently.
    Permanent,
}

#[derive(Clone, Debug, Default)]
pub struct ExecOptions {
    pub delete_mode: DeleteMode,
}

#[derive(Clone, Debug)]
pub struct ExecProgress {
    pub actions_done: usize,
    pub actions_total: usize,
    pub bytes_done: u64,
    pub bytes_total: u64,
    /// The item being worked on, relative to the compare roots.
    pub current: PathBuf,
}

#[derive(Debug, Default)]
pub struct Report {
    pub succeeded: usize,
    pub failed: Vec<(PathBuf, String)>,
    pub bytes_copied: u64,
    /// Files (and links) copied.
    pub files: usize,
    /// Folders created or merged into.
    pub folders: usize,
    /// Items deleted.
    pub deleted: usize,
    /// Files left alone because the other side already had the same size and
    /// modification time (set by the copy and move helpers).
    pub skipped: usize,
    /// Stopped by the user before the end; what is counted above was done.
    pub cancelled: bool,
    /// Every path (relative to the roots) that was written, created or
    /// removed, or whose change was attempted. Enough to refresh a compare
    /// result without rescanning.
    pub touched: Vec<PathBuf>,
    /// The files that were copied successfully, so both sides are now known
    /// to hold the same bytes.
    pub copied: Vec<PathBuf>,
}

fn safe_join(root: &Path, rel: &Path) -> Result<PathBuf> {
    for c in rel.components() {
        match c {
            Component::Normal(_) => {}
            _ => {
                return Err(Error::Other(format!(
                    "refusing unsafe relative path {}",
                    rel.display()
                )))
            }
        }
    }
    Ok(root.join(rel))
}

/// Execute the selected actions. A failure is recorded in the report and
/// execution continues with the next action. Cancelling stops between
/// actions (and mid-file, leaving no partial file at the destination) and
/// returns what was done so far, with `cancelled` set.
///
/// Folders this creates get the modification time (and on Unix the
/// permissions) of the matching source folder once everything inside them has
/// been written. Folders that already existed are left as they are.
pub fn execute_partial(
    plan: &[Action],
    left: &Path,
    right: &Path,
    opts: &ExecOptions,
    cancel: &CancelToken,
    progress: &(dyn Fn(ExecProgress) + Sync),
) -> Result<Report> {
    let todo: Vec<&Action> = plan
        .iter()
        .filter(|a| a.selected && a.kind != ActionKind::Skip)
        .collect();
    let bytes_total: u64 = todo.iter().map(|a| a.bytes).sum();
    let mut report = Report::default();
    let mut bytes_done = 0u64;
    let root = |s: Side| if s == Side::Left { left } else { right };
    let mut folders = NewFolders::default();

    for (i, a) in todo.iter().enumerate() {
        if cancel.is_cancelled() {
            report.cancelled = true;
            folders.finish(left, right, &mut report);
            return Ok(report);
        }
        let watched = folders.before(a, left, right);
        // Say which item is starting, before any (possibly long) work on it.
        progress(ExecProgress {
            actions_done: i,
            actions_total: todo.len(),
            bytes_done,
            bytes_total,
            current: a.rel.clone(),
        });
        // A folder that is already there is merged into, not "created".
        let folder_existed = match &a.kind {
            ActionKind::MakeDir { on } => safe_join(root(*on), &a.rel)
                .map(|p| p.is_dir())
                .unwrap_or(false),
            _ => false,
        };
        let res: Result<u64> = (|| match &a.kind {
            ActionKind::MakeDir { on } => {
                let p = safe_join(root(*on), &a.rel)?;
                fs::create_dir_all(&p).map_err(|e| Error::io(&p, e))?;
                Ok(0)
            }
            ActionKind::Copy { from } => {
                let src = safe_join(root(*from), &a.rel)?;
                let dst = safe_join(root(from.other()), &a.rel)?;
                copy_atomic(&src, &dst, cancel, &mut |n| {
                    progress(ExecProgress {
                        actions_done: i,
                        actions_total: todo.len(),
                        bytes_done: bytes_done + n,
                        bytes_total,
                        current: a.rel.clone(),
                    })
                })
            }
            ActionKind::Delete { on } => {
                let p = safe_join(root(*on), &a.rel)?;
                delete_path(&p, a.is_dir, opts.delete_mode)?;
                Ok(0)
            }
            ActionKind::Skip => Ok(0),
        })();
        folders.after(watched, left, right);
        if a.kind != ActionKind::Skip {
            report.touched.push(a.rel.clone());
        }
        match res {
            Ok(n) => {
                report.succeeded += 1;
                report.bytes_copied += n;
                bytes_done += a.bytes;
                match a.kind {
                    ActionKind::Copy { .. } => {
                        report.files += 1;
                        report.copied.push(a.rel.clone());
                    }
                    ActionKind::MakeDir { .. } if !folder_existed => report.folders += 1,
                    ActionKind::MakeDir { .. } => {}
                    ActionKind::Delete { .. } => report.deleted += 1,
                    ActionKind::Skip => {}
                }
            }
            Err(Error::Cancelled) => {
                report.cancelled = true;
                folders.finish(left, right, &mut report);
                return Ok(report);
            }
            Err(e) => report.failed.push((a.rel.clone(), e.to_string())),
        }
        progress(ExecProgress {
            actions_done: i + 1,
            actions_total: todo.len(),
            bytes_done,
            bytes_total,
            current: a.rel.clone(),
        });
    }
    folders.finish(left, right, &mut report);
    Ok(report)
}

/// The folders a run creates, so they can be given their source folder's
/// date and permissions at the end (copying files into a folder changes its
/// modification time, so this has to wait until nothing more is written).
#[derive(Default)]
struct NewFolders {
    /// Folders known to exist on a side, so each is checked only once.
    known: HashSet<(Side, PathBuf)>,
    /// Folders created by this run: (side they were created on, path).
    created: Vec<(Side, PathBuf)>,
}

impl NewFolders {
    /// The folders `a` may create that do not exist yet.
    fn before(&mut self, a: &Action, left: &Path, right: &Path) -> Vec<(Side, PathBuf)> {
        let (side, chain): (Side, Vec<&Path>) = match &a.kind {
            ActionKind::MakeDir { on } => (*on, a.rel.ancestors().collect()),
            ActionKind::Copy { from } => (from.other(), a.rel.ancestors().skip(1).collect()),
            _ => return Vec::new(),
        };
        let root = if side == Side::Left { left } else { right };
        let mut missing = Vec::new();
        for rel in chain {
            if rel.as_os_str().is_empty() {
                break;
            }
            let key = (side, rel.to_path_buf());
            if self.known.contains(&key) {
                // Its parents are known too.
                break;
            }
            match safe_join(root, rel) {
                Ok(p) if p.is_dir() => {
                    self.known.insert(key);
                }
                Ok(_) => missing.push(key),
                Err(_) => break,
            }
        }
        missing
    }

    /// Record which of the watched folders the action created.
    fn after(&mut self, watched: Vec<(Side, PathBuf)>, left: &Path, right: &Path) {
        for (side, rel) in watched {
            let root = if side == Side::Left { left } else { right };
            if root.join(&rel).is_dir() && self.known.insert((side, rel.clone())) {
                self.created.push((side, rel));
            }
        }
    }

    /// Copy the date (and permissions) of each source folder onto the folder
    /// created for it, deepest first. Problems are added to the report.
    fn finish(&mut self, left: &Path, right: &Path, report: &mut Report) {
        let mut created = std::mem::take(&mut self.created);
        created.sort_by_key(|(_, rel)| std::cmp::Reverse(rel.components().count()));
        for (side, rel) in created {
            let (dst_root, src_root) = if side == Side::Left {
                (left, right)
            } else {
                (right, left)
            };
            let (src, dst) = (src_root.join(&rel), dst_root.join(&rel));
            let Ok(md) = fs::metadata(&src) else {
                continue;
            };
            if !md.is_dir() {
                continue;
            }
            let mtime = filetime::FileTime::from_last_modification_time(&md);
            if let Err(e) = filetime::set_file_mtime(&dst, mtime) {
                report.failed.push((
                    rel.clone(),
                    format!("could not set the folder's date: {}", Error::io(&dst, e)),
                ));
            }
            // Windows folders have no read-only meaning worth copying.
            #[cfg(unix)]
            if let Err(e) = fs::set_permissions(&dst, md.permissions()) {
                report.failed.push((
                    rel,
                    format!(
                        "could not set the folder's permissions: {}",
                        Error::io(&dst, e)
                    ),
                ));
            }
        }
    }
}

/// Like [`execute_partial`], but a stop is an `Err(Cancelled)`.
pub fn execute(
    plan: &[Action],
    left: &Path,
    right: &Path,
    opts: &ExecOptions,
    cancel: &CancelToken,
    progress: &(dyn Fn(ExecProgress) + Sync),
) -> Result<Report> {
    let report = execute_partial(plan, left, right, opts, cancel, progress)?;
    if report.cancelled {
        Err(Error::Cancelled)
    } else {
        Ok(report)
    }
}

fn delete_path(p: &Path, is_dir: bool, mode: DeleteMode) -> Result<()> {
    let md = fs::symlink_metadata(p).map_err(|e| Error::io(p, e))?;
    match mode {
        DeleteMode::Trash => {
            trash::delete(p).map_err(|e| Error::Other(format!("{}: {e}", p.display())))
        }
        DeleteMode::Permanent => {
            // Folders are removed only when empty, so a folder holding files
            // that a filter hid is never wiped by accident.
            if md.is_dir() && !md.file_type().is_symlink() {
                debug_assert!(is_dir || md.is_dir());
                fs::remove_dir(p).map_err(|e| Error::io(p, e))
            } else {
                fs::remove_file(p).map_err(|e| Error::io(p, e))
            }
        }
    }
}

/// Copy `src` to `dst` through a temporary file in the destination folder,
/// then rename it into place, so `dst` is never left half-written. Preserves
/// the modification time and permissions. Returns bytes copied.
fn copy_atomic(
    src: &Path,
    dst: &Path,
    cancel: &CancelToken,
    on_bytes: &mut dyn FnMut(u64),
) -> Result<u64> {
    let md = fs::symlink_metadata(src).map_err(|e| Error::io(src, e))?;
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;
    }
    if md.file_type().is_symlink() {
        let target = fs::read_link(src).map_err(|e| Error::io(src, e))?;
        if fs::symlink_metadata(dst).is_ok() {
            fs::remove_file(dst).map_err(|e| Error::io(dst, e))?;
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&target, dst).map_err(|e| Error::io(dst, e))?;
            return Ok(0);
        }
        #[cfg(not(unix))]
        {
            let _ = target;
            return Err(Error::Other(format!(
                "{}: copying symbolic links is not supported on this platform",
                src.display()
            )));
        }
    }

    let name = dst
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = dst.with_file_name(format!(".{name}.cctmp{}", std::process::id()));
    let result = (|| -> Result<u64> {
        let mut input = File::open(src).map_err(|e| Error::io(src, e))?;
        let mut output = File::create(&tmp).map_err(|e| Error::io(&tmp, e))?;
        let mut buf = vec![0u8; 256 * 1024];
        let mut total = 0u64;
        loop {
            cancel.check()?;
            let n = input.read(&mut buf).map_err(|e| Error::io(src, e))?;
            if n == 0 {
                break;
            }
            output
                .write_all(&buf[..n])
                .map_err(|e| Error::io(&tmp, e))?;
            total += n as u64;
            on_bytes(total);
        }
        output.sync_all().map_err(|e| Error::io(&tmp, e))?;
        drop(output);
        fs::set_permissions(&tmp, md.permissions()).map_err(|e| Error::io(&tmp, e))?;
        let mtime = filetime::FileTime::from_last_modification_time(&md);
        filetime::set_file_mtime(&tmp, mtime).map_err(|e| Error::io(&tmp, e))?;
        fs::rename(&tmp, dst).map_err(|e| Error::io(dst, e))?;
        Ok(total)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compare::{compare_dirs, CompareOptions};
    use filetime::{set_file_mtime, FileTime};

    struct Fx {
        _d: tempfile::TempDir,
        l: PathBuf,
        r: PathBuf,
    }

    fn fx() -> Fx {
        let d = tempfile::tempdir().unwrap();
        let l = d.path().join("l");
        let r = d.path().join("r");
        fs::create_dir_all(&l).unwrap();
        fs::create_dir_all(&r).unwrap();
        Fx { _d: d, l, r }
    }

    fn put(root: &Path, rel: &str, body: &str, secs: i64) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, body).unwrap();
        set_file_mtime(&p, FileTime::from_unix_time(secs, 0)).unwrap();
    }

    fn cmp(f: &Fx) -> DiffResult {
        compare_dirs(
            &f.l,
            &f.r,
            &CompareOptions::default(),
            &CancelToken::new(),
            &|_| {},
        )
        .unwrap()
    }

    fn run(f: &Fx, mode: SyncMode) -> Report {
        let plan = build_plan(&cmp(f), mode);
        execute(
            &plan,
            &f.l,
            &f.r,
            &ExecOptions {
                delete_mode: DeleteMode::Permanent,
            },
            &CancelToken::new(),
            &|_| {},
        )
        .unwrap()
    }

    fn read(p: PathBuf) -> String {
        fs::read_to_string(p).unwrap()
    }

    #[test]
    fn mirror_makes_right_match_left() {
        let f = fx();
        put(&f.l, "keep.txt", "L", 2000);
        put(&f.r, "keep.txt", "old", 1000);
        put(&f.l, "new/deep/n.txt", "N", 2000);
        put(&f.r, "gone/g.txt", "G", 1000);
        put(&f.r, "extra.txt", "E", 1000);
        let rep = run(&f, SyncMode::Mirror { from: Side::Left });
        assert!(rep.failed.is_empty(), "{:?}", rep.failed);
        assert_eq!(read(f.r.join("keep.txt")), "L");
        assert_eq!(read(f.r.join("new/deep/n.txt")), "N");
        assert!(!f.r.join("gone").exists());
        assert!(!f.r.join("extra.txt").exists());
        assert!(cmp(&f).is_identical());
    }

    #[test]
    fn mirror_gives_new_folders_their_source_dates() {
        let f = fx();
        put(&f.l, "new/deep/n.txt", "N", 2000);
        filetime::set_file_mtime(f.l.join("new/deep"), FileTime::from_unix_time(1_000_000, 0))
            .unwrap();
        filetime::set_file_mtime(f.l.join("new"), FileTime::from_unix_time(1_100_000, 0)).unwrap();
        let rep = run(&f, SyncMode::Mirror { from: Side::Left });
        assert!(rep.failed.is_empty(), "{:?}", rep.failed);
        let secs = |p: PathBuf| {
            FileTime::from_last_modification_time(&fs::metadata(p).unwrap()).unix_seconds()
        };
        assert_eq!(secs(f.r.join("new/deep")), 1_000_000);
        assert_eq!(secs(f.r.join("new")), 1_100_000);
    }

    #[test]
    fn copy_preserves_mtime_and_leaves_no_temp_files() {
        let f = fx();
        put(&f.l, "a.txt", "data", 123_456);
        run(&f, SyncMode::Mirror { from: Side::Left });
        let md = fs::metadata(f.r.join("a.txt")).unwrap();
        assert_eq!(
            FileTime::from_last_modification_time(&md).unix_seconds(),
            123_456
        );
        let names: Vec<_> = fs::read_dir(&f.r)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["a.txt"]);
    }

    #[test]
    fn update_copies_only_newer_and_never_deletes() {
        let f = fx();
        put(&f.l, "newer.txt", "L-new", 5000);
        put(&f.r, "newer.txt", "R-old", 1000);
        put(&f.l, "older.txt", "L-old", 1000);
        put(&f.r, "older.txt", "R-new", 5000);
        put(&f.r, "only_r.txt", "R", 1000);
        run(&f, SyncMode::Update { from: Side::Left });
        assert_eq!(read(f.r.join("newer.txt")), "L-new");
        assert_eq!(read(f.r.join("older.txt")), "R-new");
        assert!(f.r.join("only_r.txt").exists());
        assert!(!f.l.join("only_r.txt").exists());
    }

    #[test]
    fn two_way_propagates_newest_and_skips_conflicts() {
        let f = fx();
        put(&f.l, "a.txt", "L-new", 5000);
        put(&f.r, "a.txt", "R-old", 1000);
        put(&f.l, "b.txt", "L-old", 1000);
        put(&f.r, "b.txt", "R-new", 5000);
        put(&f.l, "only_l.txt", "L", 1000);
        put(&f.r, "only_r.txt", "R", 1000);
        put(&f.l, "tie.txt", "aaa", 1000);
        put(&f.r, "tie.txt", "bbb", 1000);
        run(&f, SyncMode::TwoWay);
        assert_eq!(read(f.r.join("a.txt")), "L-new");
        assert_eq!(read(f.l.join("b.txt")), "R-new");
        assert_eq!(read(f.r.join("only_l.txt")), "L");
        assert_eq!(read(f.l.join("only_r.txt")), "R");
        assert_eq!(read(f.l.join("tie.txt")), "aaa");
        assert_eq!(read(f.r.join("tie.txt")), "bbb");
    }

    #[test]
    fn mirror_replaces_file_with_folder() {
        let f = fx();
        put(&f.l, "x/inner.txt", "in", 1000);
        put(&f.r, "x", "i am a file", 1000);
        let rep = run(&f, SyncMode::Mirror { from: Side::Left });
        assert!(rep.failed.is_empty(), "{:?}", rep.failed);
        assert_eq!(read(f.r.join("x/inner.txt")), "in");
    }

    #[test]
    fn deselected_actions_do_not_run_and_summary_counts() {
        let f = fx();
        put(&f.l, "a.txt", "A", 1000);
        put(&f.l, "b.txt", "BB", 1000);
        let mut plan = build_plan(&cmp(&f), SyncMode::Mirror { from: Side::Left });
        plan[1].selected = false;
        let s = summarize(&plan);
        assert_eq!((s.copies, s.bytes), (1, 1));
        execute(
            &plan,
            &f.l,
            &f.r,
            &ExecOptions {
                delete_mode: DeleteMode::Permanent,
            },
            &CancelToken::new(),
            &|_| {},
        )
        .unwrap();
        assert!(f.r.join("a.txt").exists());
        assert!(!f.r.join("b.txt").exists());
    }

    #[test]
    fn nonempty_folder_is_not_wiped() {
        let f = fx();
        put(&f.r, "d/hidden_by_filter.o", "x", 1000);
        let mut opts = CompareOptions::default();
        opts.filter.exclude_files.push("*.o".into());
        let res = compare_dirs(&f.l, &f.r, &opts, &CancelToken::new(), &|_| {}).unwrap();
        let plan = build_plan(&res, SyncMode::Mirror { from: Side::Left });
        let rep = execute(
            &plan,
            &f.l,
            &f.r,
            &ExecOptions {
                delete_mode: DeleteMode::Permanent,
            },
            &CancelToken::new(),
            &|_| {},
        )
        .unwrap();
        assert_eq!(rep.failed.len(), 1);
        assert!(f.r.join("d/hidden_by_filter.o").exists());
    }

    #[test]
    fn unsafe_paths_are_rejected() {
        let f = fx();
        let plan = vec![Action {
            kind: ActionKind::Delete { on: Side::Right },
            rel: PathBuf::from("../escape"),
            is_dir: false,
            bytes: 0,
            selected: true,
            note: None,
        }];
        let rep = execute(
            &plan,
            &f.l,
            &f.r,
            &ExecOptions {
                delete_mode: DeleteMode::Permanent,
            },
            &CancelToken::new(),
            &|_| {},
        )
        .unwrap();
        assert_eq!(rep.failed.len(), 1);
    }

    #[test]
    fn cancel_mid_copy_leaves_no_partial_file() {
        let f = fx();
        put(&f.l, "big.bin", &"x".repeat(1_000_000), 1000);
        let plan = build_plan(&cmp(&f), SyncMode::Mirror { from: Side::Left });
        let t = CancelToken::new();
        t.cancel();
        let r = execute(&plan, &f.l, &f.r, &ExecOptions::default(), &t, &|_| {});
        assert!(matches!(r, Err(Error::Cancelled)));
        assert_eq!(fs::read_dir(&f.r).unwrap().count(), 0);
    }
}
