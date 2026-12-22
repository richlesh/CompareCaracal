//! CompareCaracal's settings and license check, on top of GlowingCatRustKit.
//!
//! The kit keeps the shared part of the settings file (license, use counter,
//! theme, font size) and the license-key scheme; [`Prefs`] holds
//! CompareCaracal's own settings. Both are stored together in
//! `~/.config/glowingcat/comparecaracal-settings.json`.

use glowingcat_rust_kit as kit;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use crate::colors::HighlightColors;
use crate::filters::NamedFilter;
use crate::license::LICENSE_SALT;

/// The settings file: the kit's shared fields plus [`Prefs`].
pub type Settings = kit::Settings<Prefs>;

/// The expected 16-character license key for an email address.
#[cfg(test)]
pub fn expected_key(email: &str) -> String {
    kit::license::expected_key(LICENSE_SALT, email)
}

/// Show a key as `XXXX-XXXX-XXXX-XXXX`.
pub fn format_key(raw: &str) -> String {
    kit::license::format_key(raw)
}

/// A key without dashes or spaces, uppercased.
pub fn normalize_key(key: &str) -> String {
    kit::license::normalize_key(key)
}

/// Whether `key` is a valid CompareCaracal license for `email`.
pub fn is_valid(key: &str, email: &str) -> bool {
    kit::license::is_valid(LICENSE_SALT, key, email)
}

/// CompareCaracal's own settings, stored next to the kit's in the same file.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Prefs {
    /// Default compare method: "Metadata" (size and time), "Hash" or "Bytes".
    #[serde(default = "default_compare_mode")]
    pub compare_mode: String,
    /// The key that, held with a left click, opens the item menu like a right
    /// click: "none", "control", "alt" or "meta" (Option and Command on a Mac).
    #[serde(default = "default_context_modifier")]
    pub context_modifier: String,
    /// Skip the notice that hash and byte-by-byte comparisons can take longer.
    #[serde(default)]
    pub skip_slow_warning: bool,
    /// Move deleted files to the OS trash instead of removing them.
    #[serde(default = "default_true")]
    pub use_trash: bool,
    /// Remember file hashes between comparisons so Hash mode skips unchanged
    /// files. Off means the cache is neither read nor written.
    #[serde(default = "default_true")]
    pub use_hash_cache: bool,
    /// How many file hashes the cache keeps; beyond that the least recently
    /// used are dropped.
    #[serde(default = "default_hash_cache_max")]
    pub hash_cache_max: usize,
    /// Folder view: "Unified" (one tree) or "SideBySide" (left and right panels).
    #[serde(default = "default_view_mode")]
    pub view_mode: String,
    /// Highlight colors for the Light theme (see `colors.rs`).
    #[serde(default)]
    pub highlight_light: HighlightColors,
    /// Highlight colors for the Dark theme.
    #[serde(default)]
    pub highlight_dark: HighlightColors,
    /// Last folders compared, restored at startup.
    #[serde(default)]
    pub last_left: String,
    #[serde(default)]
    pub last_right: String,
    /// Saved named filter sets.
    #[serde(default)]
    pub filters: Vec<NamedFilter>,
    /// Name of the filter in use; empty means none.
    #[serde(default)]
    pub active_filter: String,
    /// Most recent comparisons, newest first (left, right).
    #[serde(default)]
    pub recent: Vec<(String, String)>,
}

impl kit::AppSettings for Prefs {
    const SLUG: &'static str = "comparecaracal";
    const LICENSE_SALT: &'static str = LICENSE_SALT;

    /// Fill in default highlight colors for blank or invalid entries.
    fn sanitize(&mut self) {
        self.highlight_light = std::mem::take(&mut self.highlight_light).sanitized(false);
        self.highlight_dark = std::mem::take(&mut self.highlight_dark).sanitized(true);
    }
}

fn default_compare_mode() -> String {
    "Metadata".to_string()
}

/// A Mac's one-button mouse opens menus with Control-click, so that is the
/// default there; elsewhere there is a right button.
fn default_context_modifier() -> String {
    if cfg!(target_os = "macos") {
        "control"
    } else {
        "none"
    }
    .to_string()
}

fn default_view_mode() -> String {
    "Unified".to_string()
}

fn default_true() -> bool {
    true
}

fn default_hash_cache_max() -> usize {
    comparecaracal_core::hashcache::DEFAULT_MAX_ENTRIES
}

/// Smallest and largest number of hashes the Settings dialog accepts.
pub const HASH_CACHE_MIN: usize = 1_000;
pub const HASH_CACHE_MAX: usize = 100_000_000;

/// Read the "Hashes to remember" field: digits, optionally grouped with
/// commas, periods, spaces or underscores. Returns why it is not acceptable.
pub fn parse_hash_cache_max(text: &str) -> Result<usize, String> {
    let digits: String = text
        .chars()
        .filter(|c| !matches!(c, ',' | '.' | ' ' | '_' | '\u{a0}'))
        .collect();
    let range = format!(
        "Hashes to remember must be a whole number from {} to {}.",
        group_digits(HASH_CACHE_MIN),
        group_digits(HASH_CACHE_MAX)
    );
    let n: usize = digits.parse().map_err(|_| range.clone())?;
    if (HASH_CACHE_MIN..=HASH_CACHE_MAX).contains(&n) {
        Ok(n)
    } else {
        Err(range)
    }
}

/// 500000 -> "500,000".
pub fn group_digits(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// The donation splash appears on every Nth press of Compare or Synchronize.
pub const NAG_EVERY: u64 = 5;

/// Maximum remembered comparisons.
pub const MAX_RECENT: usize = 20;

/// Where the hash cache database lives.
pub fn hash_cache_path() -> Option<PathBuf> {
    if let Some(h) = kit::paths::home_override() {
        return Some(
            h.join(".cache")
                .join("glowingcat")
                .join("comparecaracal-hashes.sqlite3"),
        );
    }
    comparecaracal_core::hashcache::SqliteHashCache::default_path()
}

impl Prefs {
    /// Index of the compare method in the UI combo (0 size+time, 1 hash, 2 bytes).
    pub fn mode_index(&self) -> i32 {
        match self.compare_mode.to_ascii_lowercase().as_str() {
            "hash" => 1,
            "bytes" => 2,
            _ => 0,
        }
    }

    pub fn mode_from_index(i: i32) -> String {
        match i {
            1 => "Hash",
            2 => "Bytes",
            _ => "Metadata",
        }
        .to_string()
    }

    /// Menu-key choice as the UI index: 0 none, 1 control, 2 alt/option,
    /// 3 meta (Windows key or Command). Unknown values fall back to the default.
    pub fn context_modifier_index(&self) -> i32 {
        match self.context_modifier.to_ascii_lowercase().as_str() {
            "none" => 0,
            "control" => 1,
            "alt" => 2,
            "meta" => 3,
            _ => match default_context_modifier().as_str() {
                "control" => 1,
                _ => 0,
            },
        }
    }

    pub fn context_modifier_from_index(i: i32) -> String {
        match i {
            1 => "control",
            2 => "alt",
            3 => "meta",
            _ => "none",
        }
        .to_string()
    }

    /// View mode index: 0 = Unified, 1 = Side-by-Side.
    pub fn view_mode_index(&self) -> i32 {
        if self.view_mode.eq_ignore_ascii_case("SideBySide") {
            1
        } else {
            0
        }
    }

    pub fn view_mode_from_index(i: i32) -> String {
        if i == 1 { "SideBySide" } else { "Unified" }.to_string()
    }

    /// Remember a comparison (moves it to the front, dedupes, caps the list).
    pub fn remember(&mut self, left: &str, right: &str) {
        self.last_left = left.to_string();
        self.last_right = right.to_string();
        let pair = (left.to_string(), right.to_string());
        self.recent.retain(|p| p != &pair);
        self.recent.insert(0, pair);
        self.recent.truncate(MAX_RECENT);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kit::AppSettings as _;

    #[test]
    fn splash_is_due_every_fifth_press_for_unlicensed_users() {
        let mut s = Settings::default();
        let due: Vec<bool> = (0..12).map(|_| s.register_use(NAG_EVERY)).collect();
        assert_eq!(
            due,
            vec![false, false, false, false, true, false, false, false, false, true, false, false]
        );
        assert_eq!(s.use_count, 12);
    }

    #[test]
    fn licensed_users_are_never_nagged_but_presses_still_count() {
        let email = "a@example.com";
        let mut s = Settings {
            license_email: email.to_string(),
            license_key: expected_key(email),
            ..Settings::default()
        };
        assert!(s.is_licensed());
        assert!(is_valid(&format_key(&s.license_key), "  A@Example.com "));
        assert!((0..20).all(|_| !s.register_use(NAG_EVERY)));
        assert_eq!(s.use_count, 20);
    }

    #[test]
    fn menu_key_setting_maps_to_the_ui_and_back() {
        let default = Settings::default();
        let want = if cfg!(target_os = "macos") { 1 } else { 0 };
        assert_eq!(
            default.context_modifier_index(),
            want,
            "Control on a Mac, off elsewhere"
        );
        for i in 0..4 {
            let s = Settings {
                app: Prefs {
                    context_modifier: Prefs::context_modifier_from_index(i),
                    ..Prefs::defaults()
                },
                ..Settings::default()
            };
            assert_eq!(s.context_modifier_index(), i);
        }
        assert_eq!(Prefs::context_modifier_from_index(1), "control");
        assert_eq!(Prefs::context_modifier_from_index(2), "alt");
        assert_eq!(Prefs::context_modifier_from_index(3), "meta");
        assert_eq!(Prefs::context_modifier_from_index(99), "none");
        // An unrecognized value in the file falls back to the default.
        let bogus = Settings {
            app: Prefs {
                context_modifier: "sideways".into(),
                ..Prefs::defaults()
            },
            ..Settings::default()
        };
        assert_eq!(bogus.context_modifier_index(), want);
        // Old settings files without the field get the default.
        let old = Settings::from_json("{}");
        assert_eq!(old.context_modifier_index(), want);
    }

    #[test]
    fn a_settings_file_from_1_1_0_loads_and_saves_unchanged() {
        // Written by CompareCaracal 1.1.0, before the kit.
        let old = include_str!("../tests/fixtures/settings-1.1.0.json");
        let s = Settings::from_json(old);
        assert_eq!(s.compare_mode, "Hash");
        assert_eq!(s.filters.len(), 1);
        assert_eq!(s.filters[0].name, "Source code");
        let as_value = |t: &str| serde_json::from_str::<serde_json::Value>(t).unwrap();
        assert_eq!(as_value(&s.to_json().unwrap()), as_value(old));
    }

    #[test]
    fn settings_are_kept_in_the_glowingcat_config_folder() {
        let home = tempfile::tempdir().unwrap();
        kit::paths::set_home_for_thread(Some(home.path().to_path_buf()));
        assert_eq!(
            Settings::path(),
            home.path()
                .join(".config/glowingcat/comparecaracal-settings.json")
        );
        assert_eq!(
            hash_cache_path().unwrap(),
            home.path()
                .join(".cache/glowingcat/comparecaracal-hashes.sqlite3")
        );
        kit::paths::set_home_for_thread(None);
    }
}
