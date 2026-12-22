//! macOS launcher shim for CompareCaracal: the bundle's executable. It collects the
//! files the app was opened with (Finder "Open With", Dock drops), then runs
//! `comparecaracal-gui` with them. See `glowingcat_rust_kit::launch`.

fn main() {
    glowingcat_rust_kit::launch::run("comparecaracal-gui");
}
