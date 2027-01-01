//! Two-step "pick, then compare" selection for file managers that cannot hand
//! over two selected items at once (Windows Explorer verbs, single-item menus).
//!
//! The first item is remembered in a small text file; when a second item
//! arrives, the pair is returned and the file is removed.

use std::path::{Path, PathBuf};

/// What happened to a picked path.
#[derive(Debug, PartialEq, Eq)]
pub enum PickOutcome {
    /// Remembered as the left side; waiting for a second item.
    Stored,
    /// A left item was waiting: compare `left` with `right`.
    Compare { left: PathBuf, right: PathBuf },
}

/// Where the first selection is remembered. `COMPARECARACAL_PICK_FILE`
/// overrides it (tests and portable setups); otherwise
/// `<local data dir>/CompareCaracal/pick.txt`, which is
/// `%LOCALAPPDATA%\CompareCaracal\pick.txt` on Windows.
pub fn default_state_file() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("COMPARECARACAL_PICK_FILE") {
        return Some(PathBuf::from(p));
    }
    dirs::data_local_dir().map(|d| d.join("CompareCaracal").join("pick.txt"))
}

/// The remembered left item, if there is one and it still exists.
pub fn stored_left(state: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(state).ok()?;
    let p = PathBuf::from(text.trim_end_matches(['\r', '\n']));
    (!p.as_os_str().is_empty() && p.symlink_metadata().is_ok()).then_some(p)
}

/// Remember `path` as the left item, replacing any earlier one.
pub fn select_left(state: &Path, path: &Path) -> std::io::Result<()> {
    if let Some(dir) = state.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(state, path.to_string_lossy().as_bytes())
}

/// Forget the remembered item. Not an error when none is remembered.
pub fn clear(state: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(state) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Pick `path` as the second item. With a remembered left item (other than
/// `path` itself) the state is cleared and the pair returned; otherwise `path`
/// is remembered as the left item.
pub fn pick_second(state: &Path, path: &Path) -> std::io::Result<PickOutcome> {
    match stored_left(state) {
        Some(left) if left != path => {
            clear(state)?;
            Ok(PickOutcome::Compare {
                left,
                right: path.to_path_buf(),
            })
        }
        _ => {
            select_left(state, path)?;
            Ok(PickOutcome::Stored)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let a = d.path().join("a.txt");
        let b = d.path().join("b.txt");
        std::fs::write(&a, "a").unwrap();
        std::fs::write(&b, "b").unwrap();
        let state = d.path().join("sub").join("pick.txt");
        (d, a, b, state)
    }

    #[test]
    fn first_pick_is_stored_second_compares_and_clears() {
        let (_d, a, b, state) = setup();
        assert_eq!(pick_second(&state, &a).unwrap(), PickOutcome::Stored);
        assert_eq!(stored_left(&state), Some(a.clone()));
        assert_eq!(
            pick_second(&state, &b).unwrap(),
            PickOutcome::Compare { left: a, right: b }
        );
        assert_eq!(stored_left(&state), None);
    }

    #[test]
    fn same_item_twice_stays_stored() {
        let (_d, a, _b, state) = setup();
        pick_second(&state, &a).unwrap();
        assert_eq!(pick_second(&state, &a).unwrap(), PickOutcome::Stored);
        assert_eq!(stored_left(&state), Some(a));
    }

    #[test]
    fn select_left_replaces_and_vanished_left_is_dropped() {
        let (_d, a, b, state) = setup();
        select_left(&state, &a).unwrap();
        select_left(&state, &b).unwrap();
        assert_eq!(stored_left(&state), Some(b.clone()));
        std::fs::remove_file(&b).unwrap();
        assert_eq!(stored_left(&state), None);
        // A missing left means the next pick starts over.
        assert_eq!(pick_second(&state, &a).unwrap(), PickOutcome::Stored);
    }

    #[test]
    fn clear_without_state_is_ok() {
        let (_d, _a, _b, state) = setup();
        clear(&state).unwrap();
    }
}
