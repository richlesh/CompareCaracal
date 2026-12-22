//! Folder comparison.

use crate::filter::Filter;
use crate::hash::files_equal;
use crate::hashcache::{hash_file_cached, HashCache};
use crate::scan::{meta_of, scan_dir, scan_subtree, EntryKind, Meta, ScanEntry};
use crate::{CancelToken, Error, Result};
use rayon::prelude::*;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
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
    /// Where Hash mode remembers file hashes. `None` always reads the files.
    pub hash_cache: Option<Arc<dyn HashCache>>,
}

impl Default for CompareOptions {
    fn default() -> Self {
        Self {
            mode: CompareMode::Metadata,
            mtime_tolerance: Duration::from_secs(2),
            filter: Filter::default(),
            follow_symlinks: false,
            hash_cache: None,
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

/// One pair of same-size files whose contents still have to be compared.
#[derive(Clone, Debug)]
pub struct ContentJob {
    /// Index of the entry in [`DiffResult::entries`].
    pub index: usize,
    pub rel: PathBuf,
    pub left: PathBuf,
    pub right: PathBuf,
}

impl DiffResult {
    /// The file pairs that need a content check after a quick size/date
    /// comparison: files on both sides with the same size. Those the quick
    /// pass already called different come first, since they are the likeliest
    /// to change.
    pub fn content_jobs(&self) -> Vec<ContentJob> {
        let mut likely: Vec<ContentJob> = Vec::new();
        let mut rest: Vec<ContentJob> = Vec::new();
        for (index, e) in self.entries.iter().enumerate() {
            let (Some(l), Some(r)) = (&e.left, &e.right) else {
                continue;
            };
            let same_size_files =
                l.kind == EntryKind::File && r.kind == EntryKind::File && l.size == r.size;
            if !same_size_files || !matches!(e.status, Status::Identical | Status::Different) {
                continue;
            }
            let job = ContentJob {
                index,
                rel: e.rel.clone(),
                left: self.left_root.join(&e.rel),
                right: self.right_root.join(&e.rel),
            };
            if e.status == Status::Different {
                likely.push(job);
            } else {
                rest.push(job);
            }
        }
        likely.extend(rest);
        likely
    }

    /// Record the outcome of a content check on entry `index`: equal contents
    /// make it identical, different contents make it different (with the newer
    /// side, when the times differ by more than `tolerance`), and a read error
    /// is kept on the entry.
    pub fn apply_content_result(
        &mut self,
        index: usize,
        outcome: std::result::Result<bool, String>,
        tolerance: Duration,
    ) {
        let Some(e) = self.entries.get_mut(index) else {
            return;
        };
        e.newer = None;
        e.error = None;
        match outcome {
            Ok(true) => e.status = Status::Identical,
            Ok(false) => {
                e.status = Status::Different;
                if let (Some(a), Some(b)) = (&e.left, &e.right) {
                    if let Some((d, n)) = mtime_delta(a.mtime, b.mtime) {
                        if d > tolerance {
                            e.newer = Some(n);
                        }
                    }
                }
            }
            Err(msg) => {
                e.status = Status::Error;
                e.error = Some(msg);
            }
        }
    }
}

/// The outcome of [`DiffResult::refresh_entries`].
#[derive(Clone, Debug)]
pub struct Refreshed {
    pub result: DiffResult,
    /// Entries that were added, removed or modified.
    pub changed: Vec<PathBuf>,
    /// Same-size file pairs among `changed` that still need a content check
    /// (Hash and Bytes modes). Pass them to [`DiffResult::content_jobs_for`].
    pub pending: Vec<PathBuf>,
}

fn is_dir_meta(m: &Option<Meta>) -> bool {
    matches!(
        m,
        Some(Meta {
            kind: EntryKind::Dir,
            ..
        })
    )
}

impl DiffResult {
    /// Bring this result up to date after files under `rels` changed, looking
    /// at only those paths (and their parent folders) instead of rescanning
    /// both trees. Entries whose metadata is unchanged keep their previous
    /// state, including a finished content check, so nothing untouched is
    /// scanned, hashed or compared again.
    ///
    /// A folder that appeared, disappeared or changed type brings its whole
    /// subtree into the refresh. `identical` lists files known to be exact
    /// copies of each other (just copied by us); in Hash and Bytes modes they
    /// are marked identical without a content check.
    pub fn refresh_entries(
        &self,
        rels: &[PathBuf],
        identical: &[PathBuf],
        opts: &CompareOptions,
        cancel: &CancelToken,
    ) -> Result<Refreshed> {
        let filter = opts.filter.compile()?;
        let mut map: BTreeMap<PathBuf, DiffEntry> = self
            .entries
            .iter()
            .map(|e| (e.rel.clone(), e.clone()))
            .collect();
        let mut errors = self.errors.clone();
        let mut todo: BTreeSet<PathBuf> = BTreeSet::new();
        for r in rels {
            if r.as_os_str().is_empty() {
                continue;
            }
            todo.insert(r.clone());
            for a in r.ancestors().skip(1) {
                if a.as_os_str().is_empty() {
                    break;
                }
                todo.insert(a.to_path_buf());
            }
        }
        let identical: HashSet<&PathBuf> = identical.iter().collect();
        let mut no_expand: HashSet<PathBuf> = HashSet::new();
        let mut done: HashSet<PathBuf> = HashSet::new();
        let mut changed = Vec::new();
        let mut pending = Vec::new();

        let follow = opts.follow_symlinks;
        let stat = |root: &Path, rel: &Path, errors: &mut Vec<String>| -> Option<Meta> {
            let m = meta_of(&root.join(rel), follow, |e| errors.push(e.to_string()))?;
            let parents_ok = rel
                .ancestors()
                .skip(1)
                .take_while(|a| !a.as_os_str().is_empty())
                .all(|a| filter.accepts(a, true));
            (parents_ok && filter.accepts(rel, m.kind == EntryKind::Dir)).then_some(m)
        };

        while let Some(rel) = todo.pop_first() {
            cancel.check()?;
            if !done.insert(rel.clone()) {
                continue;
            }
            let lm = stat(&self.left_root, &rel, &mut errors);
            let rm = stat(&self.right_root, &rel, &mut errors);
            let prev = map.get(&rel).cloned();

            if !no_expand.contains(&rel) {
                let (pl, pr) = prev
                    .as_ref()
                    .map(|p| (is_dir_meta(&p.left), is_dir_meta(&p.right)))
                    .unwrap_or((false, false));
                if pl != is_dir_meta(&lm) || pr != is_dir_meta(&rm) {
                    let mut below: Vec<PathBuf> = map
                        .range(rel.clone()..)
                        .take_while(|(k, _)| k.starts_with(&rel))
                        .map(|(k, _)| k.clone())
                        .filter(|k| *k != rel)
                        .collect();
                    for (root, meta) in [(&self.left_root, &lm), (&self.right_root, &rm)] {
                        if is_dir_meta(meta) {
                            let found = scan_subtree(root, &rel, &filter, follow, cancel, |e| {
                                errors.push(e.to_string())
                            })?;
                            below.extend(found.into_iter().map(|f| f.rel));
                        }
                    }
                    for b in below {
                        if !done.contains(&b) {
                            no_expand.insert(b.clone());
                            todo.insert(b);
                        }
                    }
                }
            }

            if lm.is_none() && rm.is_none() {
                if map.remove(&rel).is_some() {
                    changed.push(rel);
                }
                continue;
            }
            if let Some(p) = &prev {
                if p.left == lm && p.right == rm {
                    continue;
                }
            }
            let (e, mut needs) = classify(rel.clone(), lm, rm, opts.mtime_tolerance, opts.mode);
            if needs && identical.contains(&rel) {
                needs = false;
            }
            if needs {
                pending.push(rel.clone());
            }
            changed.push(rel.clone());
            map.insert(rel, e);
        }

        Ok(Refreshed {
            result: DiffResult {
                left_root: self.left_root.clone(),
                right_root: self.right_root.clone(),
                entries: map.into_values().collect(),
                errors,
            },
            changed,
            pending,
        })
    }

    /// Content-check jobs for the entries named by `rels` (see
    /// [`Refreshed::pending`]), using indexes into this result.
    pub fn content_jobs_for(&self, rels: &[PathBuf]) -> Vec<ContentJob> {
        let mut jobs = Vec::new();
        for rel in rels {
            let Ok(index) = self.entries.binary_search_by(|e| e.rel.cmp(rel)) else {
                continue;
            };
            let e = &self.entries[index];
            let (Some(l), Some(r)) = (&e.left, &e.right) else {
                continue;
            };
            if l.kind == EntryKind::File
                && r.kind == EntryKind::File
                && l.size == r.size
                && matches!(e.status, Status::Identical | Status::Different)
            {
                jobs.push(ContentJob {
                    index,
                    rel: e.rel.clone(),
                    left: self.left_root.join(&e.rel),
                    right: self.right_root.join(&e.rel),
                });
            }
        }
        jobs
    }
}

/// Compare the contents of each job in parallel. `on_begin` is called as each
/// pair starts (with how many have started so far) and `on_result` as each
/// finishes. Returns `Err(Cancelled)` if stopped early.
pub fn run_content_jobs(
    jobs: &[ContentJob],
    mode: CompareMode,
    cache: Option<&dyn HashCache>,
    cancel: &CancelToken,
    on_begin: &(dyn Fn(&ContentJob, usize) + Sync),
    on_result: &(dyn Fn(&ContentJob, std::result::Result<bool, String>) + Sync),
) -> Result<()> {
    let started = AtomicUsize::new(0);
    jobs.par_iter().for_each(|job| {
        if cancel.is_cancelled() {
            return;
        }
        on_begin(job, started.fetch_add(1, Ordering::Relaxed) + 1);
        let same = match mode {
            CompareMode::Bytes => files_equal(&job.left, &job.right, cancel),
            _ => hash_file_cached(cache, &job.left, cancel)
                .and_then(|a| hash_file_cached(cache, &job.right, cancel).map(|b| a == b)),
        };
        match same {
            Ok(b) => on_result(job, Ok(b)),
            Err(Error::Cancelled) => {}
            Err(e) => on_result(job, Err(e.to_string())),
        }
    });
    if let Some(c) = cache {
        c.flush();
    }
    cancel.check()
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

/// Judge one pair of entries from a quick look at their metadata. The flag is
/// true for same-size files that still need a content check (Hash and Bytes
/// modes); their status is then provisional (`Identical`).
fn classify(
    rel: PathBuf,
    lm: Option<Meta>,
    rm: Option<Meta>,
    tolerance: Duration,
    mode: CompareMode,
) -> (DiffEntry, bool) {
    let mut e = DiffEntry {
        rel,
        left: lm,
        right: rm,
        status: Status::Identical,
        newer: None,
        error: None,
    };
    let mut needs_content = false;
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
                let times_equal = delta.map(|(d, _)| d <= tolerance);
                if a.size != b.size {
                    e.status = Status::Different;
                } else if mode == CompareMode::Metadata {
                    // Unknown times (None) are treated as different.
                    if times_equal != Some(true) {
                        e.status = Status::Different;
                    }
                } else {
                    needs_content = true;
                }
                if e.status == Status::Different {
                    if let Some((d, n)) = delta {
                        if d > tolerance {
                            e.newer = Some(n);
                        }
                    }
                }
            }
        },
        (None, None) => unreachable!("an entry exists on at least one side"),
    }
    (e, needs_content)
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
        let (e, needs_content) = classify(rel, lm, rm, opts.mtime_tolerance, opts.mode);
        if needs_content {
            pending.push(entries.len());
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
    let cache = opts.hash_cache.as_deref();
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
                _ => hash_file_cached(cache, &lp, cancel)
                    .and_then(|a| hash_file_cached(cache, &rp, cancel).map(|b| a == b)),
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
    if let Some(c) = cache {
        c.flush();
    }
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

    /// The quick size/date pass followed by the content jobs must end up with
    /// exactly what a single full content comparison gives.
    fn two_step(l: &Path, r: &Path, mode: CompareMode) -> DiffResult {
        let quick = CompareOptions::default();
        let mut res = run(l, r, &quick);
        let jobs = res.content_jobs();
        let out = std::sync::Mutex::new(Vec::new());
        run_content_jobs(
            &jobs,
            mode,
            None,
            &CancelToken::new(),
            &|_, _| {},
            &|job, r| out.lock().unwrap().push((job.index, r)),
        )
        .unwrap();
        for (i, r) in out.into_inner().unwrap() {
            res.apply_content_result(i, r, quick.mtime_tolerance);
        }
        res
    }

    #[test]
    fn quick_pass_then_content_jobs_matches_a_full_content_compare() {
        for mode in [CompareMode::Hash, CompareMode::Bytes] {
            let (_d, l, r) = setup();
            // Same size and time, different content: the quick pass is fooled.
            write(&l.join("sneaky"), "abcd", 1000);
            write(&r.join("sneaky"), "abce", 1000);
            // Same content, different time: the quick pass says different.
            write(&l.join("moved"), "same", 1000);
            write(&r.join("moved"), "same", 9000);
            // Different size: settled by the quick pass.
            write(&l.join("size"), "aa", 1000);
            write(&r.join("size"), "aaa", 1000);
            write(&l.join("ok"), "x", 1000);
            write(&r.join("ok"), "x", 1000);
            write(&l.join("only_l"), "x", 1000);
            let quick = run(&l, &r, &CompareOptions::default());
            assert_eq!(
                status(&quick, "sneaky"),
                Status::Identical,
                "quick pass is provisional"
            );
            assert_eq!(status(&quick, "moved"), Status::Different);

            let full = run(
                &l,
                &r,
                &CompareOptions {
                    mode,
                    ..Default::default()
                },
            );
            let two = two_step(&l, &r, mode);
            for e in &full.entries {
                assert_eq!(
                    status(&two, e.rel.to_str().unwrap()),
                    e.status,
                    "{:?} {mode:?}",
                    e.rel
                );
            }
            assert_eq!(status(&two, "sneaky"), Status::Different);
            assert_eq!(status(&two, "moved"), Status::Identical);
        }
    }

    #[test]
    fn content_jobs_cover_only_same_size_file_pairs_likely_differences_first() {
        let (_d, l, r) = setup();
        write(&l.join("a_same"), "x", 1000);
        write(&r.join("a_same"), "x", 1000);
        write(&l.join("b_retimed"), "y", 1000);
        write(&r.join("b_retimed"), "y", 5000);
        write(&l.join("c_size"), "1", 1000);
        write(&r.join("c_size"), "22", 1000);
        write(&l.join("d_left_only"), "z", 1000);
        fs::create_dir_all(l.join("e_dir")).unwrap();
        fs::create_dir_all(r.join("e_dir")).unwrap();
        let res = run(&l, &r, &CompareOptions::default());
        let names: Vec<_> = res
            .content_jobs()
            .iter()
            .map(|j| j.rel.to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["b_retimed", "a_same"]);
    }

    #[test]
    fn content_results_set_status_newer_and_errors() {
        let (_d, l, r) = setup();
        write(&l.join("f"), "abcd", 1000);
        write(&r.join("f"), "abce", 9000);
        let mut res = run(&l, &r, &CompareOptions::default());
        let i = res.content_jobs()[0].index;
        res.apply_content_result(i, Ok(false), Duration::from_secs(2));
        assert_eq!(res.entries[i].status, Status::Different);
        assert_eq!(res.entries[i].newer, Some(Newer::Right));
        res.apply_content_result(i, Ok(true), Duration::from_secs(2));
        assert_eq!(res.entries[i].status, Status::Identical);
        assert_eq!(res.entries[i].newer, None);
        res.apply_content_result(i, Err("boom".into()), Duration::from_secs(2));
        assert_eq!(res.entries[i].status, Status::Error);
        assert_eq!(res.entries[i].error.as_deref(), Some("boom"));
    }

    #[test]
    fn content_jobs_report_progress_and_can_be_cancelled() {
        let (_d, l, r) = setup();
        for n in 0..6 {
            write(&l.join(format!("f{n}")), "same", 1000);
            write(&r.join(format!("f{n}")), "same", 1000);
        }
        let res = run(&l, &r, &CompareOptions::default());
        let jobs = res.content_jobs();
        let begun = AtomicUsize::new(0);
        let done = AtomicUsize::new(0);
        run_content_jobs(
            &jobs,
            CompareMode::Hash,
            None,
            &CancelToken::new(),
            &|_, _| {
                begun.fetch_add(1, Ordering::Relaxed);
            },
            &|_, r| {
                assert_eq!(r, Ok(true));
                done.fetch_add(1, Ordering::Relaxed);
            },
        )
        .unwrap();
        assert_eq!(
            (begun.load(Ordering::Relaxed), done.load(Ordering::Relaxed)),
            (6, 6)
        );
        let t = CancelToken::new();
        t.cancel();
        let r = run_content_jobs(&jobs, CompareMode::Hash, None, &t, &|_, _| {}, &|_, _| {});
        assert!(matches!(r, Err(Error::Cancelled)));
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

    // ---- incremental refresh ----

    type Row = (PathBuf, Option<Meta>, Option<Meta>, Status, Option<Newer>);

    /// What a compare result says about each entry. Folder modification times
    /// are left out: they never affect a folder's status, and NTFS updates
    /// them a moment after files inside change, so two scans a few
    /// milliseconds apart can see different values.
    fn view(res: &DiffResult) -> Vec<Row> {
        let meta = |m: &Option<Meta>| {
            m.clone().map(|mut m| {
                if m.kind == EntryKind::Dir {
                    m.mtime = None;
                }
                m
            })
        };
        res.entries
            .iter()
            .map(|e| {
                (
                    e.rel.clone(),
                    meta(&e.left),
                    meta(&e.right),
                    e.status,
                    e.newer,
                )
            })
            .collect()
    }

    /// Refresh `prev` for `rels`, finish any content checks, and require the
    /// outcome to equal a full compare of the same folders.
    fn refresh_matches_full(
        prev: &DiffResult,
        l: &Path,
        r: &Path,
        opts: &CompareOptions,
        rels: &[&str],
        identical: &[&str],
    ) -> Refreshed {
        let rels: Vec<PathBuf> = rels.iter().map(PathBuf::from).collect();
        let identical: Vec<PathBuf> = identical.iter().map(PathBuf::from).collect();
        let mut out = prev
            .refresh_entries(&rels, &identical, opts, &CancelToken::new())
            .unwrap();
        let jobs = out.result.content_jobs_for(&out.pending);
        let mut results = Vec::new();
        let cell = std::sync::Mutex::new(&mut results);
        run_content_jobs(
            &jobs,
            opts.mode,
            None,
            &CancelToken::new(),
            &|_, _| {},
            &|j, o| {
                cell.lock().unwrap().push((j.index, o));
            },
        )
        .unwrap();
        for (i, o) in results {
            out.result.apply_content_result(i, o, opts.mtime_tolerance);
        }
        let full = run(l, r, opts);
        assert_eq!(view(&out.result), view(&full));
        out
    }

    #[test]
    fn refresh_picks_up_new_changed_and_removed_files() {
        let (_d, l, r) = setup();
        write(&l.join("a.txt"), "aa", 1000);
        write(&r.join("a.txt"), "aa", 1000);
        write(&l.join("d/keep.txt"), "k", 1000);
        write(&r.join("d/keep.txt"), "k", 1000);
        write(&l.join("gone.txt"), "g", 1000);
        write(&r.join("gone.txt"), "g", 1000);
        let opts = CompareOptions::default();
        let prev = run(&l, &r, &opts);
        write(&l.join("new.txt"), "n", 1000);
        write(&r.join("a.txt"), "different!", 2000);
        fs::remove_file(r.join("gone.txt")).unwrap();
        let out =
            refresh_matches_full(&prev, &l, &r, &opts, &["new.txt", "a.txt", "gone.txt"], &[]);
        assert!(out.changed.contains(&PathBuf::from("new.txt")));
        assert!(!out.changed.contains(&PathBuf::from("d/keep.txt")));
    }

    #[test]
    fn refresh_brings_in_and_drops_whole_subtrees_from_one_path() {
        let (_d, l, r) = setup();
        write(&l.join("base.txt"), "b", 1000);
        write(&r.join("base.txt"), "b", 1000);
        let opts = CompareOptions::default();
        let prev = run(&l, &r, &opts);

        // A folder with contents appears on the left, then is copied across.
        write(&l.join("tree/a.txt"), "a", 1000);
        write(&l.join("tree/sub/b.txt"), "b", 1000);
        let added = refresh_matches_full(&prev, &l, &r, &opts, &["tree"], &[]);
        assert!(added
            .result
            .entries
            .iter()
            .any(|e| e.rel.ends_with("b.txt")));

        write(&r.join("tree/a.txt"), "a", 1000);
        write(&r.join("tree/sub/b.txt"), "b", 1000);
        let both = refresh_matches_full(&added.result, &l, &r, &opts, &["tree"], &[]);

        // The whole folder is removed on the right; only its top is named.
        fs::remove_dir_all(r.join("tree")).unwrap();
        refresh_matches_full(&both.result, &l, &r, &opts, &["tree"], &[]);
    }

    #[test]
    fn refresh_handles_a_file_replaced_by_a_folder() {
        let (_d, l, r) = setup();
        write(&l.join("x"), "file", 1000);
        write(&r.join("x"), "file", 1000);
        let opts = CompareOptions::default();
        let prev = run(&l, &r, &opts);
        fs::remove_file(r.join("x")).unwrap();
        write(&r.join("x/inner.txt"), "i", 1000);
        refresh_matches_full(&prev, &l, &r, &opts, &["x"], &[]);
    }

    #[test]
    fn refresh_respects_the_filter() {
        let (_d, l, r) = setup();
        let mut opts = CompareOptions::default();
        opts.filter.exclude_folders = vec!["skip".into()];
        let prev = run(&l, &r, &opts);
        write(&l.join(".hidden"), "h", 1000);
        write(&l.join("skip/f.txt"), "s", 1000);
        write(&l.join("ok.txt"), "o", 1000);
        let out = refresh_matches_full(
            &prev,
            &l,
            &r,
            &opts,
            &[".hidden", "skip", "skip/f.txt", "ok.txt"],
            &[],
        );
        assert_eq!(out.result.entries.len(), 1);
    }

    #[test]
    fn refresh_keeps_finished_content_checks_and_rechecks_only_what_changed() {
        let (_d, l, r) = setup();
        // Same size and time, different bytes: only a content check sees it.
        write(&l.join("sneaky.txt"), "AAAA", 1000);
        write(&r.join("sneaky.txt"), "BBBB", 1000);
        write(&l.join("same.txt"), "same", 1000);
        write(&r.join("same.txt"), "same", 1000);
        let opts = CompareOptions {
            mode: CompareMode::Hash,
            ..Default::default()
        };
        let prev = run(&l, &r, &opts);
        assert_eq!(status(&prev, "sneaky.txt"), Status::Different);

        write(&l.join("edit.txt"), "1234", 1000);
        write(&r.join("edit.txt"), "1234", 1000);
        let prev = run(&l, &r, &opts);
        write(&r.join("edit.txt"), "1235", 1001);
        let out = refresh_matches_full(&prev, &l, &r, &opts, &["edit.txt"], &[]);
        assert_eq!(out.pending, vec![PathBuf::from("edit.txt")]);
        assert_eq!(status(&out.result, "sneaky.txt"), Status::Different);
        assert!(!out.changed.contains(&PathBuf::from("sneaky.txt")));
    }

    #[test]
    fn refresh_trusts_files_we_just_copied() {
        let (_d, l, r) = setup();
        let opts = CompareOptions {
            mode: CompareMode::Bytes,
            ..Default::default()
        };
        let prev = run(&l, &r, &opts);
        write(&l.join("c.txt"), "copy", 1000);
        write(&r.join("c.txt"), "copy", 1000);
        let out = prev
            .refresh_entries(
                &[PathBuf::from("c.txt")],
                &[PathBuf::from("c.txt")],
                &opts,
                &CancelToken::new(),
            )
            .unwrap();
        assert!(out.pending.is_empty());
        assert_eq!(status(&out.result, "c.txt"), Status::Identical);
        // Without the hint the pair needs a content check.
        let out = prev
            .refresh_entries(&[PathBuf::from("c.txt")], &[], &opts, &CancelToken::new())
            .unwrap();
        assert_eq!(out.pending.len(), 1);
    }

    #[test]
    fn refresh_cancel_aborts() {
        let (_d, l, r) = setup();
        let opts = CompareOptions::default();
        let prev = run(&l, &r, &opts);
        let t = CancelToken::new();
        t.cancel();
        assert!(matches!(
            prev.refresh_entries(&[PathBuf::from("a")], &[], &opts, &t),
            Err(Error::Cancelled)
        ));
    }

    #[test]
    fn hash_mode_uses_the_cache_on_the_second_run() {
        use crate::hashcache::SqliteHashCache;
        let (d, l, r) = setup();
        for n in 0..4 {
            write(&l.join(format!("f{n}")), "same", 1000);
            write(&r.join(format!("f{n}")), "same", 1000);
        }
        let cache = Arc::new(SqliteHashCache::open(&d.path().join("c.db"), 1000).unwrap());
        let opts = CompareOptions {
            mode: CompareMode::Hash,
            hash_cache: Some(cache.clone()),
            ..Default::default()
        };
        let first = run(&l, &r, &opts);
        assert_eq!((cache.hits(), cache.misses()), (0, 8));
        let second = run(&l, &r, &opts);
        assert_eq!((cache.hits(), cache.misses()), (8, 8));
        assert_eq!(view(&first), view(&second));
        // A changed file is re-hashed and noticed. The time changes too:
        // Windows has no change time to catch a same-size, same-time edit.
        write(&r.join("f0"), "diff", 1001);
        let third = run(&l, &r, &opts);
        assert_eq!(status(&third, "f0"), Status::Different);
        assert_eq!(cache.misses(), 9);
    }
}
