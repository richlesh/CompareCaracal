//! Build script for the GUI binary (helpers from GlowingCatRustKit).
//!
//! - Compiles the Slint UI with the shared "@glowingcat/…" library.
//! - Writes the git-ignored `src/license.rs` (the license salt) from the
//!   LICENSE_SALT environment variable if it is missing.
//! - On Windows, embeds the icon and version info in the executable.

fn main() {
    glowingcat_rust_kit_build::compile_slint("ui/app.slint");
    glowingcat_rust_kit_build::license_salt_file("src/license.rs");
    glowingcat_rust_kit_build::windows_resources("CompareCaracal", "src/resources/app_icon.ico");
}
