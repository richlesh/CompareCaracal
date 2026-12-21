//! Content hashing and byte-for-byte comparison.
//!
//! Callers go through these functions (rather than using `blake3` directly) so
//! a persistent hash cache can be added later without touching them.

use crate::{CancelToken, Error, Result};
use std::fs::File;
use std::io::Read;
use std::path::Path;

const BUF: usize = 256 * 1024;

/// BLAKE3 hash of a file's contents.
pub fn hash_file(path: &Path, cancel: &CancelToken) -> Result<[u8; 32]> {
    let mut f = File::open(path).map_err(|e| Error::io(path, e))?;
    let mut h = blake3::Hasher::new();
    let mut buf = vec![0u8; BUF];
    loop {
        cancel.check()?;
        let n = f.read(&mut buf).map_err(|e| Error::io(path, e))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(*h.finalize().as_bytes())
}

/// Whether two files have identical contents, comparing byte by byte.
pub fn files_equal(a: &Path, b: &Path, cancel: &CancelToken) -> Result<bool> {
    let mut fa = File::open(a).map_err(|e| Error::io(a, e))?;
    let mut fb = File::open(b).map_err(|e| Error::io(b, e))?;
    let mut ba = vec![0u8; BUF];
    let mut bb = vec![0u8; BUF];
    loop {
        cancel.check()?;
        let na = read_full(&mut fa, &mut ba).map_err(|e| Error::io(a, e))?;
        let nb = read_full(&mut fb, &mut bb).map_err(|e| Error::io(b, e))?;
        if na != nb || ba[..na] != bb[..nb] {
            return Ok(false);
        }
        if na == 0 {
            return Ok(true);
        }
    }
}

fn read_full(r: &mut impl Read, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut total = 0;
    while total < buf.len() {
        let n = r.read(&mut buf[total..])?;
        if n == 0 {
            break;
        }
        total += n;
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn hash_and_equality_agree() {
        let d = tempfile::tempdir().unwrap();
        let (a, b, c) = (d.path().join("a"), d.path().join("b"), d.path().join("c"));
        fs::write(&a, vec![7u8; 600_000]).unwrap();
        fs::write(&b, vec![7u8; 600_000]).unwrap();
        let mut v = vec![7u8; 600_000];
        v[599_999] = 8;
        fs::write(&c, v).unwrap();
        let t = CancelToken::new();
        assert_eq!(hash_file(&a, &t).unwrap(), hash_file(&b, &t).unwrap());
        assert_ne!(hash_file(&a, &t).unwrap(), hash_file(&c, &t).unwrap());
        assert!(files_equal(&a, &b, &t).unwrap());
        assert!(!files_equal(&a, &c, &t).unwrap());
    }

    #[test]
    fn cancelled_hash_stops() {
        let d = tempfile::tempdir().unwrap();
        let a = d.path().join("a");
        fs::write(&a, b"x").unwrap();
        let t = CancelToken::new();
        t.cancel();
        assert!(matches!(hash_file(&a, &t), Err(Error::Cancelled)));
    }
}
