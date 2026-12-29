//! Slint desktop entry point for CompareCaracal.
// On Windows, mark this as a GUI (windows) subsystem binary so launching it
// does not spawn a console window. Only in release builds, so `cargo run` /
// debug builds still show logs in a terminal.
#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

mod app;
mod colors;
mod dnd;
mod filters;
mod license;
mod license_mgr;
#[cfg(target_os = "macos")]
mod menu_macos;
#[cfg(target_os = "macos")]
mod open_macos;
mod selection;

// The OS accent colors and font size come from GlowingCatRustKit.
use glowingcat_rust_kit::sys_colors;

fn main() -> Result<(), slint::PlatformError> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    app::run()
}
