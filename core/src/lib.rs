//! CompareCaracal core: the compare, diff and sync engine.
//!
//! This crate has no UI dependencies so it can be tested on its own and shared
//! by the GUI and the command-line tool.

pub mod collect;
pub mod compare;
pub mod fileops;
pub mod filter;
pub mod hash;
pub mod hashcache;
pub mod merge;
pub mod merge3;
pub mod pick;
pub mod quickaction;
pub mod scan;
pub mod sync;
pub mod textdiff;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub use compare::{
    compare_dirs, run_content_jobs, CompareMode, CompareOptions, ContentJob, DiffEntry, DiffResult,
    Newer, Progress, Status,
};
pub use filter::Filter;
pub use scan::{EntryKind, Meta};

/// Errors produced by the core engine.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("operation cancelled")]
    Cancelled,
    #[error("{path}: {source}")]
    Io {
        path: std::path::PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid filter pattern '{pattern}': {message}")]
    BadPattern { pattern: String, message: String },
    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub(crate) fn io(path: impl Into<std::path::PathBuf>, source: std::io::Error) -> Self {
        Error::Io {
            path: path.into(),
            source,
        }
    }
}

/// A cheap, cloneable flag used to cancel long-running operations.
#[derive(Clone, Debug, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
    pub(crate) fn check(&self) -> Result<()> {
        if self.is_cancelled() {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    }
}
