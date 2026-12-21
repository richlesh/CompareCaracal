//! Persistent content-hash cache.
//!
//! Hash mode would otherwise re-read every file on every compare. The cache
//! remembers a file's BLAKE3 hash together with a stamp (size, modified time
//! and, on Unix, inode and change time). A stored hash is reused only when the
//! whole stamp still matches. Nothing is ever written into the user's folders;
//! the database lives in the per-user cache directory.

use crate::hash::hash_file;
use crate::{CancelToken, Error, Result};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashMap;
use std::fmt::Debug;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::SystemTime;

const SCHEMA_VERSION: i64 = 1;
/// Entries kept before the least recently used are pruned.
pub const DEFAULT_MAX_ENTRIES: usize = 500_000;
/// Pending writes that trigger a flush to disk.
const FLUSH_AT: usize = 512;

/// What identifies a file's content without reading it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileStamp {
    pub size: u64,
    pub mtime_ns: i64,
    pub inode: u64,
    pub ctime_ns: i64,
}

fn system_ns(t: SystemTime) -> i64 {
    match t.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_nanos()).unwrap_or(i64::MAX),
        Err(e) => -i64::try_from(e.duration().as_nanos()).unwrap_or(i64::MAX),
    }
}

impl FileStamp {
    pub fn of(path: &Path) -> std::io::Result<Self> {
        let md = std::fs::metadata(path)?;
        let mtime_ns = md.modified().map(system_ns).unwrap_or(0);
        #[cfg(unix)]
        let (inode, ctime_ns) = {
            use std::os::unix::fs::MetadataExt;
            (
                md.ino(),
                md.ctime()
                    .saturating_mul(1_000_000_000)
                    .saturating_add(md.ctime_nsec()),
            )
        };
        #[cfg(not(unix))]
        let (inode, ctime_ns) = (0u64, 0i64);
        Ok(Self {
            size: md.len(),
            mtime_ns,
            inode,
            ctime_ns,
        })
    }
}

/// A store of file hashes keyed by absolute path.
pub trait HashCache: Send + Sync + Debug {
    /// The stored hash for `path`, if its stamp still matches `stamp`.
    fn get(&self, path: &Path, stamp: &FileStamp) -> Option<[u8; 32]>;
    /// Remember `hash` for `path` at `stamp`.
    fn put(&self, path: &Path, stamp: &FileStamp, hash: [u8; 32]);
    /// Write pending changes to disk.
    fn flush(&self);
    /// Lookups answered from the cache since it was opened.
    fn hits(&self) -> u64;
    /// Lookups that needed a fresh hash since it was opened.
    fn misses(&self) -> u64;
}

/// Hash `path`, using `cache` when given. A fresh hash is stored only if the
/// file's stamp is the same before and after reading, so a file that changes
/// while being hashed never poisons the cache.
pub fn hash_file_cached(
    cache: Option<&dyn HashCache>,
    path: &Path,
    cancel: &CancelToken,
) -> Result<[u8; 32]> {
    let Some(cache) = cache else {
        return hash_file(path, cancel);
    };
    let before = FileStamp::of(path).map_err(|e| Error::io(path, e))?;
    if let Some(h) = cache.get(path, &before) {
        return Ok(h);
    }
    let h = hash_file(path, cancel)?;
    if FileStamp::of(path).ok() == Some(before) {
        cache.put(path, &before, h);
    }
    Ok(h)
}

#[derive(Debug)]
struct Inner {
    conn: Connection,
    /// Writes not yet on disk, newest per path.
    pending: HashMap<PathBuf, (FileStamp, [u8; 32])>,
    /// Paths that were hit and need their `last_used` refreshed.
    touched: Vec<PathBuf>,
    clock: i64,
}

/// SQLite-backed [`HashCache`].
#[derive(Debug)]
pub struct SqliteHashCache {
    inner: Mutex<Inner>,
    hits: AtomicU64,
    misses: AtomicU64,
    path: PathBuf,
}

fn path_key(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

fn init(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         CREATE TABLE IF NOT EXISTS meta (version INTEGER NOT NULL);
         CREATE TABLE IF NOT EXISTS hashes (
             path TEXT PRIMARY KEY,
             size INTEGER NOT NULL,
             mtime_ns INTEGER NOT NULL,
             inode INTEGER NOT NULL,
             ctime_ns INTEGER NOT NULL,
             hash BLOB NOT NULL,
             last_used INTEGER NOT NULL
         ) WITHOUT ROWID;
         CREATE INDEX IF NOT EXISTS hashes_used ON hashes(last_used);",
    )?;
    let v: Option<i64> = conn
        .query_row("SELECT version FROM meta LIMIT 1", [], |r| r.get(0))
        .optional()?;
    match v {
        None => {
            conn.execute("INSERT INTO meta(version) VALUES (?1)", [SCHEMA_VERSION])?;
        }
        Some(v) if v == SCHEMA_VERSION => {}
        Some(_) => return Err(rusqlite::Error::InvalidQuery),
    }
    // Reading everything proves the file is a sound database.
    conn.query_row("SELECT COUNT(*) FROM hashes", [], |r| r.get::<_, i64>(0))?;
    Ok(())
}

fn open_conn(path: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open(path)?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    init(&conn)?;
    Ok(conn)
}

impl SqliteHashCache {
    /// Default database location in the per-user cache directory.
    pub fn default_path() -> Option<PathBuf> {
        dirs::cache_dir().map(|d| d.join("glowingcat").join("comparecaracal-hashes.sqlite3"))
    }

    /// Open (creating if needed) the database at `path`. An unreadable or
    /// incompatible database is deleted and recreated, since it only holds
    /// values that can be recomputed.
    pub fn open(path: &Path, max_entries: usize) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| Error::io(dir, e))?;
        }
        let conn = match open_conn(path) {
            Ok(c) => c,
            Err(_) => {
                for suffix in ["", "-wal", "-shm"] {
                    let mut p = path.as_os_str().to_owned();
                    p.push(suffix);
                    let _ = std::fs::remove_file(PathBuf::from(p));
                }
                open_conn(path).map_err(|e| Error::Other(format!("hash cache: {e}")))?
            }
        };
        let clock: i64 = conn
            .query_row("SELECT COALESCE(MAX(last_used), 0) FROM hashes", [], |r| {
                r.get(0)
            })
            .unwrap_or(0);
        let cache = Self {
            inner: Mutex::new(Inner {
                conn,
                pending: HashMap::new(),
                touched: Vec::new(),
                clock,
            }),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            path: path.to_path_buf(),
        };
        cache.prune(max_entries);
        Ok(cache)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Number of stored hashes (including unflushed ones).
    pub fn len(&self) -> usize {
        let mut g = self.inner.lock().unwrap();
        Self::flush_inner(&mut g);
        g.conn
            .query_row("SELECT COUNT(*) FROM hashes", [], |r| r.get::<_, i64>(0))
            .unwrap_or(0) as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Delete every stored hash.
    pub fn clear(&self) {
        let mut g = self.inner.lock().unwrap();
        g.pending.clear();
        g.touched.clear();
        let _ = g.conn.execute("DELETE FROM hashes", []);
    }

    /// Keep at most `max` entries, dropping the least recently used.
    pub fn prune(&self, max: usize) {
        let mut g = self.inner.lock().unwrap();
        Self::flush_inner(&mut g);
        let n: i64 = g
            .conn
            .query_row("SELECT COUNT(*) FROM hashes", [], |r| r.get(0))
            .unwrap_or(0);
        if n as usize <= max {
            return;
        }
        // Drop down to 90% so pruning does not run on every open.
        let keep = (max * 9 / 10) as i64;
        let _ = g.conn.execute(
            "DELETE FROM hashes WHERE path IN
             (SELECT path FROM hashes ORDER BY last_used ASC LIMIT ?1)",
            [n - keep],
        );
    }

    fn flush_inner(g: &mut Inner) {
        if g.pending.is_empty() && g.touched.is_empty() {
            return;
        }
        let pending = std::mem::take(&mut g.pending);
        let touched = std::mem::take(&mut g.touched);
        g.clock += 1;
        let clock = g.clock;
        let Ok(tx) = g.conn.transaction() else {
            return;
        };
        {
            if let Ok(mut up) = tx.prepare_cached(
                "INSERT INTO hashes(path,size,mtime_ns,inode,ctime_ns,hash,last_used)
                 VALUES (?1,?2,?3,?4,?5,?6,?7)
                 ON CONFLICT(path) DO UPDATE SET size=?2, mtime_ns=?3, inode=?4,
                   ctime_ns=?5, hash=?6, last_used=?7",
            ) {
                for (p, (s, h)) in &pending {
                    let _ = up.execute(params![
                        path_key(p),
                        s.size as i64,
                        s.mtime_ns,
                        s.inode as i64,
                        s.ctime_ns,
                        &h[..],
                        clock
                    ]);
                }
            }
            if let Ok(mut t) = tx.prepare_cached("UPDATE hashes SET last_used=?1 WHERE path=?2") {
                for p in &touched {
                    let _ = t.execute(params![clock, path_key(p)]);
                }
            }
        }
        let _ = tx.commit();
    }
}

impl HashCache for SqliteHashCache {
    fn get(&self, path: &Path, stamp: &FileStamp) -> Option<[u8; 32]> {
        let mut g = self.inner.lock().unwrap();
        let found = if let Some((s, h)) = g.pending.get(path) {
            (s == stamp).then_some(*h)
        } else {
            let row: Option<(i64, i64, i64, i64, Vec<u8>)> = g
                .conn
                .query_row(
                    "SELECT size,mtime_ns,inode,ctime_ns,hash FROM hashes WHERE path=?1",
                    [path_key(path)],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()
                .ok()
                .flatten();
            row.and_then(|(size, m, ino, c, blob)| {
                let ok = size as u64 == stamp.size
                    && m == stamp.mtime_ns
                    && ino as u64 == stamp.inode
                    && c == stamp.ctime_ns;
                let h: Option<[u8; 32]> = blob.try_into().ok();
                if ok {
                    h
                } else {
                    None
                }
            })
        };
        match found {
            Some(h) => {
                self.hits.fetch_add(1, Ordering::Relaxed);
                if !g.pending.contains_key(path) {
                    g.touched.push(path.to_path_buf());
                    if g.touched.len() >= FLUSH_AT {
                        Self::flush_inner(&mut g);
                    }
                }
                Some(h)
            }
            None => {
                self.misses.fetch_add(1, Ordering::Relaxed);
                None
            }
        }
    }

    fn put(&self, path: &Path, stamp: &FileStamp, hash: [u8; 32]) {
        let mut g = self.inner.lock().unwrap();
        g.pending.insert(path.to_path_buf(), (*stamp, hash));
        if g.pending.len() >= FLUSH_AT {
            Self::flush_inner(&mut g);
        }
    }

    fn flush(&self) {
        let mut g = self.inner.lock().unwrap();
        Self::flush_inner(&mut g);
    }

    fn hits(&self) -> u64 {
        self.hits.load(Ordering::Relaxed)
    }

    fn misses(&self) -> u64 {
        self.misses.load(Ordering::Relaxed)
    }
}

impl Drop for SqliteHashCache {
    fn drop(&mut self) {
        if let Ok(mut g) = self.inner.lock() {
            Self::flush_inner(&mut g);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use filetime::{set_file_mtime, FileTime};
    use std::fs;

    fn db() -> (tempfile::TempDir, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("cache").join("h.sqlite3");
        (d, p)
    }

    fn file(d: &Path, name: &str, body: &[u8]) -> PathBuf {
        let p = d.join(name);
        fs::write(&p, body).unwrap();
        p
    }

    #[test]
    fn second_lookup_is_a_hit_and_matches_a_fresh_hash() {
        let (d, p) = db();
        let c = SqliteHashCache::open(&p, 100).unwrap();
        let f = file(d.path(), "a", b"hello");
        let t = CancelToken::new();
        let h1 = hash_file_cached(Some(&c), &f, &t).unwrap();
        assert_eq!((c.hits(), c.misses()), (0, 1));
        let h2 = hash_file_cached(Some(&c), &f, &t).unwrap();
        assert_eq!((c.hits(), c.misses()), (1, 1));
        assert_eq!(h1, h2);
        assert_eq!(h1, hash_file(&f, &t).unwrap());
    }

    #[test]
    fn changed_size_or_time_invalidates() {
        let (d, p) = db();
        let c = SqliteHashCache::open(&p, 100).unwrap();
        let t = CancelToken::new();
        let f = file(d.path(), "a", b"hello");
        let h1 = hash_file_cached(Some(&c), &f, &t).unwrap();
        fs::write(&f, b"hellO!").unwrap();
        let h2 = hash_file_cached(Some(&c), &f, &t).unwrap();
        assert_ne!(h1, h2);
        assert_eq!(c.hits(), 0);
        // Same size, different time and content.
        fs::write(&f, b"HELLO!").unwrap();
        set_file_mtime(&f, FileTime::from_unix_time(1_000_000, 0)).unwrap();
        let h3 = hash_file_cached(Some(&c), &f, &t).unwrap();
        assert_ne!(h2, h3);
        assert_eq!(c.hits(), 0);
    }

    /// An edit that keeps both size and modified time is still noticed on
    /// Unix, where the stamp includes the change time.
    #[cfg(unix)]
    #[test]
    fn same_size_same_time_edit_is_noticed_by_the_change_time() {
        let (d, p) = db();
        let c = SqliteHashCache::open(&p, 100).unwrap();
        let t = CancelToken::new();
        let f = file(d.path(), "a", b"aaaa");
        set_file_mtime(&f, FileTime::from_unix_time(1_000_000, 0)).unwrap();
        let h1 = hash_file_cached(Some(&c), &f, &t).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(&f, b"bbbb").unwrap();
        set_file_mtime(&f, FileTime::from_unix_time(1_000_000, 0)).unwrap();
        let h2 = hash_file_cached(Some(&c), &f, &t).unwrap();
        assert_ne!(h1, h2);
        assert_eq!(c.hits(), 0);
    }

    #[test]
    fn persists_across_reopen() {
        let (d, p) = db();
        let f = file(d.path(), "a", b"persist");
        let t = CancelToken::new();
        let h = {
            let c = SqliteHashCache::open(&p, 100).unwrap();
            hash_file_cached(Some(&c), &f, &t).unwrap()
        };
        let c = SqliteHashCache::open(&p, 100).unwrap();
        assert_eq!(c.len(), 1);
        assert_eq!(hash_file_cached(Some(&c), &f, &t).unwrap(), h);
        assert_eq!((c.hits(), c.misses()), (1, 0));
    }

    #[test]
    fn batches_many_writes() {
        let (d, p) = db();
        let c = SqliteHashCache::open(&p, 10_000).unwrap();
        let t = CancelToken::new();
        for i in 0..(FLUSH_AT * 2 + 5) {
            let f = file(d.path(), &format!("f{i}"), format!("{i}").as_bytes());
            hash_file_cached(Some(&c), &f, &t).unwrap();
        }
        assert_eq!(c.len(), FLUSH_AT * 2 + 5);
    }

    #[test]
    fn prunes_least_recently_used() {
        let (d, p) = db();
        let t = CancelToken::new();
        let files: Vec<PathBuf> = (0..20)
            .map(|i| file(d.path(), &format!("f{i}"), format!("{i}").as_bytes()))
            .collect();
        {
            let c = SqliteHashCache::open(&p, 1000).unwrap();
            for f in &files[..10] {
                hash_file_cached(Some(&c), f, &t).unwrap();
            }
            c.flush();
            for f in &files[10..] {
                hash_file_cached(Some(&c), f, &t).unwrap();
            }
            c.flush();
            // Touch the oldest ten so the newer ten become the oldest.
            for f in &files[..10] {
                hash_file_cached(Some(&c), f, &t).unwrap();
            }
            c.flush();
            c.prune(15);
            assert_eq!(c.len(), 13);
        }
        let c = SqliteHashCache::open(&p, 1000).unwrap();
        for f in &files[..10] {
            assert!(c.get(f, &FileStamp::of(f).unwrap()).is_some(), "{f:?}");
        }
        let kept = files[10..]
            .iter()
            .filter(|f| c.get(f, &FileStamp::of(f).unwrap()).is_some())
            .count();
        assert_eq!(kept, 3);
    }

    #[test]
    fn corrupt_database_is_recreated() {
        let (d, p) = db();
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, vec![0xABu8; 5000]).unwrap();
        let c = SqliteHashCache::open(&p, 100).unwrap();
        let f = file(d.path(), "a", b"x");
        let t = CancelToken::new();
        hash_file_cached(Some(&c), &f, &t).unwrap();
        assert_eq!(c.len(), 1);
    }

    #[test]
    fn clear_empties_the_cache() {
        let (d, p) = db();
        let c = SqliteHashCache::open(&p, 100).unwrap();
        let f = file(d.path(), "a", b"x");
        hash_file_cached(Some(&c), &f, &CancelToken::new()).unwrap();
        assert_eq!(c.len(), 1);
        c.clear();
        assert!(c.is_empty());
    }

    #[test]
    fn no_cache_just_hashes() {
        let d = tempfile::tempdir().unwrap();
        let f = file(d.path(), "a", b"x");
        let t = CancelToken::new();
        assert_eq!(
            hash_file_cached(None, &f, &t).unwrap(),
            hash_file(&f, &t).unwrap()
        );
    }

    #[test]
    fn trait_object_has_debug() {
        let (_d, p) = db();
        let c: std::sync::Arc<dyn HashCache> =
            std::sync::Arc::new(SqliteHashCache::open(&p, 10).unwrap());
        assert!(format!("{c:?}").contains("SqliteHashCache"));
    }
}
