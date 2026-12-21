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
    mut on_error: impl FnMut(&Error),
) -> Result<Vec<ScanEntry>> {
    let md = std::fs::metadata(root).map_err(|e| Error::io(root, e))?;
    if !md.is_dir() {
        return Err(Error::Other(format!("{} is not a folder", root.display())));
    }
    let mut out = Vec::new();
    let walker = WalkDir::new(root)
        .follow_links(follow_symlinks)
        .sort_by_file_name()
        .min_depth(1)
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
