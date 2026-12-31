//! The macOS Finder Quick Action ("Compare with CompareCaracal").
//!
//! The workflow bundle lives in `packaging/macos/`; its two files are embedded
//! here so the app and the command-line tool can install it without depending
//! on how the app bundle was assembled. Installing is a plain user-level copy
//! into `~/Library/Services`.

use std::path::{Path, PathBuf};

/// Folder name of the workflow bundle.
pub const WORKFLOW_NAME: &str = "Compare with CompareCaracal.workflow";

const INFO_PLIST: &str =
    include_str!("../../packaging/macos/Compare with CompareCaracal.workflow/Contents/Info.plist");
const DOCUMENT_WFLOW: &str = include_str!(
    "../../packaging/macos/Compare with CompareCaracal.workflow/Contents/document.wflow"
);

/// `~/Library/Services`.
pub fn services_dir() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join("Library").join("Services"))
}

/// Write the workflow bundle into `services_dir`, replacing an older copy.
/// Returns the bundle path.
pub fn install(services_dir: &Path) -> std::io::Result<PathBuf> {
    let bundle = services_dir.join(WORKFLOW_NAME);
    let contents = bundle.join("Contents");
    std::fs::create_dir_all(&contents)?;
    std::fs::write(contents.join("Info.plist"), INFO_PLIST)?;
    std::fs::write(contents.join("document.wflow"), DOCUMENT_WFLOW)?;
    Ok(bundle)
}

/// Remove the workflow bundle. Returns whether one was there.
pub fn uninstall(services_dir: &Path) -> std::io::Result<bool> {
    let bundle = services_dir.join(WORKFLOW_NAME);
    if !bundle.join("Contents").join("document.wflow").is_file() {
        return Ok(false);
    }
    // Only our own two files and folders are removed; anything else the user
    // put in the bundle keeps the folder alive.
    let contents = bundle.join("Contents");
    for f in ["Info.plist", "document.wflow"] {
        let _ = std::fs::remove_file(contents.join(f));
    }
    let _ = std::fs::remove_dir(&contents);
    let _ = std::fs::remove_dir(&bundle);
    Ok(true)
}

/// Whether the workflow is installed in `services_dir`.
pub fn is_installed(services_dir: &Path) -> bool {
    services_dir
        .join(WORKFLOW_NAME)
        .join("Contents")
        .join("document.wflow")
        .is_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_and_uninstall_round_trip() {
        let d = tempfile::tempdir().unwrap();
        let s = d.path().join("Library").join("Services");
        assert!(!is_installed(&s));
        assert!(!uninstall(&s).unwrap());
        let b = install(&s).unwrap();
        assert!(is_installed(&s));
        let info = std::fs::read_to_string(b.join("Contents/Info.plist")).unwrap();
        assert!(info.contains("NSSendFileTypes") && info.contains("public.folder"));
        // Installing again over an existing copy works.
        install(&s).unwrap();
        assert!(uninstall(&s).unwrap());
        assert!(!b.exists());
        assert!(!is_installed(&s));
    }

    #[test]
    fn embedded_script_handles_exactly_two_items() {
        assert!(DOCUMENT_WFLOW.contains("-ne 2"));
        assert!(DOCUMENT_WFLOW.contains("open -n -a CompareCaracal --args"));
    }
}
