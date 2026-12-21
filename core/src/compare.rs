//! Folder comparison.

use crate::filter::Filter;
use crate::hash::{files_equal, hash_file};
use crate::scan::{scan_dir, EntryKind, Meta, ScanEntry};
use crate::{CancelToken, Error, Result};
use rayon::prelude::*;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

/// How two files with the same relative path are judged equal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum CompareMode {
    /// Same size and modified times within the tolerance. Fast.
    #[default]
    Metadata,
    /// Same size and same BLAKE3 content hash.
    Hash,
    /// Same size and identical bytes.
    Bytes,
}

#[derive(Clone, Debug)]
pub struct CompareOptions {
    pub mode: CompareMode,
    /// Modified times closer than this are treated as equal in `Metadata`
    /// mode. FAT stores 2-second times, so the default is 2 seconds.
    pub mtime_tolerance: Duration,
    pub filter: Filter,
    pub follow_symlinks: bool,
}

impl Default for CompareOptions {
    fn default() -> Self {
        Self {
            mode: CompareMode::Metadata,
            mtime_tolerance: Duration::from_secs(2),
            filter: Filter::default(),
            follow_symlinks: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Identical,
    Different,
    LeftOnly,
    RightOnly,
    /// One side is a file and the other a folder (or link).
    TypeMismatch,
    /// The entry could not be compared; see [`DiffEntry::error`].
    Error,
}

/// For differing files, which side was modified more recently.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Newer {
    Left,
    Right,
}

#[derive(Clone, Debug)]
pub struct DiffEntry {
    /// Path relative to each root.
    pub rel: PathBuf,
    pub left: Option<Meta>,
    pub right: Option<Meta>,
    pub status: Status,
    pub newer: Option<Newer>,
    pub error: Option<String>,
}

impl DiffEntry {
    pub fn is_dir(&self) -> bool {
        matches!(
            (&self.left, &self.right),
            (
                Some(Meta {
                    kind: EntryKind::Dir,
                    ..
                }),
                _
            ) | (
                _,
                Some(Meta {
                    kind: EntryKind::Dir,
                    ..
                })
            )
        )
    }
}

#[derive(Clone, Debug)]
pub struct DiffResult {
    pub left_root: PathBuf,
    pub right_root: PathBuf,
    /// Sorted so a folder precedes its contents.
    pub entries: Vec<DiffEntry>,
    /// Scan errors (unreadable entries). Compare errors are on the entries.
    pub errors: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub identical: usize,
    pub different: usize,
    pub left_only: usize,
    pub right_only: usize,
    pub mismatch: usize,
    pub error: usize,
}

impl DiffResult {
    /// Counts of non-folder entries by status.
    pub fn counts(&self) -> Counts {
        let mut c = Counts::default();
        for e in self.entries.iter().filter(|e| !e.is_dir()) {
            match e.status {
                Status::Identical => c.identical += 1,
                Status::Different => c.different += 1,
                Status::LeftOnly => c.left_only += 1,
                Status::RightOnly => c.right_only += 1,
                Status::TypeMismatch => c.mismatch += 1,
                Status::Error => c.error += 1,
            }
        }
        // Folders that exist on only one side count as differences too.
        for e in self.entries.iter().filter(|e| e.is_dir()) {
            match e.status {
                Status::LeftOnly => c.left_only += 1,
                Status::RightOnly => c.right_only += 1,
                Status::TypeMismatch => c.mismatch += 1,
                _ => {}
            }
        }
        c
    }

    /// True when every entry on both sides matched.
    pub fn is_identical(&self) -> bool {
        let c = self.counts();
        c.different + c.left_only + c.right_only + c.mismatch + c.error == 0
            && self.errors.is_empty()
    }

    pub fn left_path(&self, e: &DiffEntry) -> PathBuf {
        self.left_root.join(&e.rel)
    }
    pub fn right_path(&self, e: &DiffEntry) -> PathBuf {
        self.right_root.join(&e.rel)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Scanning,
    Comparing,
}

#[derive(Clone, Copy, Debug)]
pub struct Progress {
    pub phase: Phase,
    pub done: usize,
    pub total: usize,
}

fn mtime_delta(a: Option<SystemTime>, b: Option<SystemTime>) -> Option<(Duration, Newer)> {
    let (a, b) = (a?, b?);
    match a.duration_since(b) {
        Ok(d) => Some((d, Newer::Left)),
        Err(e) => Some((e.duration(), Newer::Right)),
    }
}

/// Compare two folders.
pub fn compare_dirs(
    left: &Path,
    right: &Path,
    opts: &CompareOptions,
    cancel: &CancelToken,
    progress: &(dyn Fn(Progress) + Sync),
) -> Result<DiffResult> {
    let filter = opts.filter.compile()?;
    progress(Progress {
        phase: Phase::Scanning,
        done: 0,
        total: 0,
    });

    let (l, r) = rayon::join(
        || {
            let mut errs = Vec::new();
            let r = scan_dir(left, &filter, opts.follow_symlinks, cancel, |e| {
                errs.push(e.to_string())
            });
            (r, errs)
        },
        || {
            let mut errs = Vec::new();
            let r = scan_dir(right, &filter, opts.follow_symlinks, cancel, |e| {
                errs.push(e.to_string())
            });
            (r, errs)
        },
    );
    let (lres, mut errors) = l;
    let (rres, rerrs) = r;
    errors.extend(rerrs);
    let lentries: Vec<ScanEntry> = lres?;
    let rentries: Vec<ScanEntry> = rres?;

    let mut merged: BTreeMap<PathBuf, (Option<Meta>, Option<Meta>)> = BTreeMap::new();
    for e in lentries {
        merged.entry(e.rel).or_default().0 = Some(e.meta);
    }
    for e in rentries {
        merged.entry(e.rel).or_default().1 = Some(e.meta);
    }

    let mut entries: Vec<DiffEntry> = Vec::with_capacity(merged.len());
    let mut pending: Vec<usize> = Vec::new();
    for (rel, (lm, rm)) in merged {
        let mut e = DiffEntry {
            rel,
            left: lm,
            right: rm,
            status: Status::Identical,
            newer: None,
            error: None,
        };
        match (&e.left, &e.right) {
            (Some(_), None) => e.status = Status::LeftOnly,
            (None, Some(_)) => e.status = Status::RightOnly,
            (Some(a), Some(b)) if a.kind != b.kind => e.status = Status::TypeMismatch,
            (Some(a), Some(b)) => match a.kind {
                EntryKind::Dir => {}
                EntryKind::Symlink => {
                    if a.link_target != b.link_target {
                        e.status = Status::Different;
                    }
                }
                EntryKind::File => {
                    let delta = mtime_delta(a.mtime, b.mtime);
                    let times_equal = delta.map(|(d, _)| d <= opts.mtime_tolerance);
                    if a.size != b.size {
                        e.status = Status::Different;
                    } else if opts.mode == CompareMode::Metadata {
                        // Unknown times (None) are treated as different.
                        if times_equal != Some(true) {
                            e.status = Status::Different;
                        }
                    } else {
                        pending.push(entries.len());
                    }
                    if e.status == Status::Different {
                        if let Some((d, n)) = delta {
                            if d > opts.mtime_tolerance {
                                e.newer = Some(n);
                            }
                        }
                    }
                }
            },
            (None, None) => unreachable!(),
        }
        entries.push(e);
    }

    // Phase 2: content checks for same-size files.
    let total = pending.len();
    let done = AtomicUsize::new(0);
    progress(Progress {
        phase: Phase::Comparing,
        done: 0,
        total,
    });
    let mode = opts.mode;
    let results: Vec<Option<(usize, Result<bool>)>> = pending
        .par_iter()
        .map(|&i| {
            if cancel.is_cancelled() {
                return None;
            }
            let e = &entries[i];
            let lp = left.join(&e.rel);
            let rp = right.join(&e.rel);
            let same = match mode {
                CompareMode::Bytes => files_equal(&lp, &rp, cancel),
                _ => hash_file(&lp, cancel).and_then(|a| hash_file(&rp, cancel).map(|b| a == b)),
            };
            let n = done.fetch_add(1, Ordering::Relaxed) + 1;
            progress(Progress {
                phase: Phase::Comparing,
                done: n,
                total,
            });
            Some((i, same))
        })
        .collect();
    cancel.check()?;
    for item in results.into_iter().flatten() {
        let (i, res) = item;
        let e = &mut entries[i];
        match res {
            Ok(true) => {}
            Ok(false) => {
                e.status = Status::Different;
                if let (Some(a), Some(b)) = (&e.left, &e.right) {
                    if let Some((d, n)) = mtime_delta(a.mtime, b.mtime) {
                        if d > opts.mtime_tolerance {
                            e.newer = Some(n);
                        }
                    }
                }
            }
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(err) => {
                e.status = Status::Error;
                e.error = Some(err.to_string());
            }
        }
    }

    Ok(DiffResult {
        left_root: left.to_path_buf(),
        right_root: right.to_path_buf(),
        entries,
        errors,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use filetime::{set_file_mtime, FileTime};
    use std::fs;
    use tempfile::TempDir;

    fn setup() -> (TempDir, PathBuf, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let l = d.path().join("left");
        let r = d.path().join("right");
        fs::create_dir_all(&l).unwrap();
        fs::create_dir_all(&r).unwrap();
        (d, l, r)
    }

    fn write(p: &Path, s: &str, secs: i64) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, s).unwrap();
        set_file_mtime(p, FileTime::from_unix_time(secs, 0)).unwrap();
    }

    fn run(l: &Path, r: &Path, opts: &CompareOptions) -> DiffResult {
        compare_dirs(l, r, opts, &CancelToken::new(), &|_| {}).unwrap()
    }

    fn status(res: &DiffResult, rel: &str) -> Status {
        res.entries
            .iter()
            .find(|e| e.rel == Path::new(rel))
            .unwrap_or_else(|| panic!("no entry {rel}"))
            .status
    }

    #[test]
    fn classifies_basic_cases() {
        let (_d, l, r) = setup();
        write(&l.join("same.txt"), "hello", 1000);
        write(&r.join("same.txt"), "hello", 1000);
        write(&l.join("size.txt"), "aaaa", 1000);
        write(&r.join("size.txt"), "aaaaa", 1000);
        write(&l.join("only_l.txt"), "x", 1000);
        write(&r.join("only_r.txt"), "x", 1000);
        write(&l.join("sub/a.txt"), "x", 1000);
        write(&r.join("sub/a.txt"), "x", 1000);
        let res = run(&l, &r, &CompareOptions::default());
        assert_eq!(status(&res, "same.txt"), Status::Identical);
        assert_eq!(status(&res, "size.txt"), Status::Different);
        assert_eq!(status(&res, "only_l.txt"), Status::LeftOnly);
        assert_eq!(status(&res, "only_r.txt"), Status::RightOnly);
        assert_eq!(status(&res, "sub"), Status::Identical);
        assert_eq!(status(&res, "sub/a.txt"), Status::Identical);
        let c = res.counts();
        assert_eq!(
            (c.identical, c.different, c.left_only, c.right_only),
            (2, 1, 1, 1)
        );
        assert!(!res.is_identical());
    }

    #[test]
    fn metadata_mode_uses_tolerance_and_reports_newer() {
        let (_d, l, r) = setup();
        write(&l.join("a"), "same", 1000);
        write(&r.join("a"), "same", 1001); // within 2s
        write(&l.join("b"), "same", 1000);
        write(&r.join("b"), "same", 2000); // right newer
        let res = run(&l, &r, &CompareOptions::default());
        assert_eq!(status(&res, "a"), Status::Identical);
        assert_eq!(status(&res, "b"), Status::Different);
        let b = res
            .entries
            .iter()
            .find(|e| e.rel == Path::new("b"))
            .unwrap();
        assert_eq!(b.newer, Some(Newer::Right));
        let strict = CompareOptions {
            mtime_tolerance: Duration::ZERO,
            ..Default::default()
        };
        assert_eq!(status(&run(&l, &r, &strict), "a"), Status::Different);
    }

    #[test]
    fn hash_and_bytes_modes_ignore_mtime_but_see_content() {
        let (_d, l, r) = setup();
        write(&l.join("same"), "abcd", 1000);
        write(&r.join("same"), "abcd", 9000);
        write(&l.join("diff"), "abcd", 1000);
        write(&r.join("diff"), "abce", 1000);
        for mode in [CompareMode::Hash, CompareMode::Bytes] {
            let res = run(
                &l,
                &r,
                &CompareOptions {
                    mode,
                    ..Default::default()
                },
            );
            assert_eq!(status(&res, "same"), Status::Identical, "{mode:?}");
            assert_eq!(status(&res, "diff"), Status::Different, "{mode:?}");
        }
    }

    #[test]
    fn type_mismatch_and_filters() {
        let (_d, l, r) = setup();
        write(&l.join("x"), "file", 1000);
        fs::create_dir_all(r.join("x")).unwrap();
        write(&l.join("skip.o"), "o", 1000);
        write(&l.join(".hidden"), "h", 1000);
        let mut opts = CompareOptions::default();
        opts.filter.exclude_files.push("*.o".into());
        let res = run(&l, &r, &opts);
        assert_eq!(status(&res, "x"), Status::TypeMismatch);
        assert!(res.entries.iter().all(|e| e.rel != Path::new("skip.o")));
        assert!(res.entries.iter().all(|e| e.rel != Path::new(".hidden")));
        opts.filter.show_hidden = true;
        let res = run(&l, &r, &opts);
        assert_eq!(status(&res, ".hidden"), Status::LeftOnly);
    }

    #[test]
    fn folder_precedes_contents_in_order() {
        let (_d, l, r) = setup();
        write(&l.join("a/b.txt"), "x", 1);
        write(&l.join("a.txt"), "x", 1);
        write(&l.join("a-b.txt"), "x", 1);
        let res = run(&l, &r, &CompareOptions::default());
        let names: Vec<_> = res
            .entries
            .iter()
            .map(|e| e.rel.to_string_lossy().replace('\\', "/"))
            .collect();
        let ia = names.iter().position(|n| n == "a").unwrap();
        let iab = names.iter().position(|n| n == "a/b.txt").unwrap();
        assert!(ia < iab);
        assert_eq!(
            iab,
            ia + 1,
            "folder contents must follow the folder: {names:?}"
        );
    }

    #[test]
    fn identical_trees_and_missing_root() {
        let (_d, l, r) = setup();
        write(&l.join("f"), "x", 5);
        write(&r.join("f"), "x", 5);
        assert!(run(&l, &r, &CompareOptions::default()).is_identical());
        let missing = l.join("nope");
        assert!(compare_dirs(
            &missing,
            &r,
            &CompareOptions::default(),
            &CancelToken::new(),
            &|_| {}
        )
        .is_err());
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_compare_by_target() {
        use std::os::unix::fs::symlink;
        let (_d, l, r) = setup();
        symlink("a", l.join("same")).unwrap();
        symlink("a", r.join("same")).unwrap();
        symlink("a", l.join("diff")).unwrap();
        symlink("b", r.join("diff")).unwrap();
        let res = run(&l, &r, &CompareOptions::default());
        assert_eq!(status(&res, "same"), Status::Identical);
        assert_eq!(status(&res, "diff"), Status::Different);
    }

    #[test]
    fn cancel_aborts() {
        let (_d, l, r) = setup();
        write(&l.join("f"), "x", 5);
        let t = CancelToken::new();
        t.cancel();
        let res = compare_dirs(&l, &r, &CompareOptions::default(), &t, &|_| {});
        assert!(matches!(res, Err(Error::Cancelled)));
    }
}
