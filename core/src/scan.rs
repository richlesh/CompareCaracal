//! Directory scanning.

use crate::filter::CompiledFilter;
use crate::{CancelToken, Error, Result};
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use walkdir::WalkDir;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Dir,
    Symlink,
}

/// Metadata captured during a scan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Meta {
    pub kind: EntryKind,
    pub size: u64,
    pub mtime: Option<SystemTime>,
    /// Target of a symlink (compared in place of content).
    pub link_target: Option<PathBuf>,
}

/// One scanned entry: path relative to the scan root plus its metadata.
#[derive(Clone, Debug)]
pub struct ScanEntry {
    pub rel: PathBuf,
    pub meta: Meta,
}

/// Recursively scan `root`. Entries are returned in walk order with
/// directories before their contents. Unreadable entries are skipped and
/// reported through `on_error`.
pub fn scan_dir(
    root: &Path,
    filter: &CompiledFilter,
    follow_symlinks: bool,
    cancel: &CancelToken,
    on_error: impl FnMut(&Error),
) -> Result<Vec<ScanEntry>> {
    let md = std::fs::metadata(root).map_err(|e| Error::io(root, e))?;
    if !md.is_dir() {
        return Err(Error::Other(format!("{} is not a folder", root.display())));
    }
    walk(root, root, 1, filter, follow_symlinks, cancel, on_error)
}

/// Scan only what lies under `root/rel` (not `rel` itself). Entry paths are
/// still relative to `root`. A missing or non-folder `rel` yields nothing.
pub fn scan_subtree(
    root: &Path,
    rel: &Path,
    filter: &CompiledFilter,
    follow_symlinks: bool,
    cancel: &CancelToken,
    on_error: impl FnMut(&Error),
) -> Result<Vec<ScanEntry>> {
    let start = root.join(rel);
    if !std::fs::metadata(&start)
        .map(|m| m.is_dir())
        .unwrap_or(false)
    {
        return Ok(Vec::new());
    }
    walk(root, &start, 1, filter, follow_symlinks, cancel, on_error)
}

/// Metadata of one path, in the form a scan would record it. `None` when the
/// path does not exist or cannot be read; unreadable (as opposed to missing)
/// paths are also reported through `on_error`.
pub fn meta_of(path: &Path, follow_symlinks: bool, on_error: impl FnOnce(&Error)) -> Option<Meta> {
    let md = if follow_symlinks {
        std::fs::metadata(path)
    } else {
        std::fs::symlink_metadata(path)
    };
    let md = match md {
        Ok(m) => m,
        Err(e) => {
            if !matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) {
                on_error(&Error::io(path, e));
            }
            return None;
        }
    };
    let ft = md.file_type();
    let (kind, link_target) = if ft.is_symlink() {
        (EntryKind::Symlink, std::fs::read_link(path).ok())
    } else if ft.is_dir() {
        (EntryKind::Dir, None)
    } else {
        (EntryKind::File, None)
    };
    Some(Meta {
        kind,
        size: if kind == EntryKind::File { md.len() } else { 0 },
        mtime: md.modified().ok(),
        link_target,
    })
}

fn walk(
    root: &Path,
    start: &Path,
    min_depth: usize,
    filter: &CompiledFilter,
    follow_symlinks: bool,
    cancel: &CancelToken,
    mut on_error: impl FnMut(&Error),
) -> Result<Vec<ScanEntry>> {
    let mut out = Vec::new();
    let walker = WalkDir::new(start)
        .follow_links(follow_symlinks)
        .sort_by_file_name()
        .min_depth(min_depth)
        .into_iter()
        .filter_entry(|e| {
            let rel = e.path().strip_prefix(root).unwrap_or(e.path());
            filter.accepts(rel, e.file_type().is_dir())
        });
    for item in walker {
        cancel.check()?;
        let entry = match item {
            Ok(e) => e,
            Err(err) => {
                let path = err.path().unwrap_or(root).to_path_buf();
                let io = err
                    .into_io_error()
                    .unwrap_or_else(|| std::io::Error::other("directory loop"));
                on_error(&Error::io(path, io));
                continue;
            }
        };
        let rel = entry.path().strip_prefix(root).unwrap().to_path_buf();
        let ft = entry.file_type();
        let md = match entry.metadata() {
            Ok(m) => m,
            Err(err) => {
                let io = err
                    .into_io_error()
                    .unwrap_or_else(|| std::io::Error::other("metadata error"));
                on_error(&Error::io(entry.path(), io));
                continue;
            }
        };
        let (kind, link_target) = if ft.is_symlink() {
            (EntryKind::Symlink, std::fs::read_link(entry.path()).ok())
        } else if ft.is_dir() {
            (EntryKind::Dir, None)
        } else {
            (EntryKind::File, None)
        };
        out.push(ScanEntry {
            rel,
            meta: Meta {
                kind,
                size: if kind == EntryKind::File { md.len() } else { 0 },
                mtime: md.modified().ok(),
                link_target,
            },
        });
    }
    Ok(out)
}
