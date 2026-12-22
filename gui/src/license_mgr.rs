//! License-key validation and persisted settings.
//!
//! The license key is derived from the user's email with an HMAC, mirroring the
//! scheme used across the Glowing Cat apps:
//!
//! ```text
//! key = HMAC-SHA256(LICENSE_SALT, email.to_lowercase().trim())
//!         -> hex, first 16 chars, uppercased, grouped as XXXX-XXXX-XXXX-XXXX
//! ```
//!
//! Settings (including the saved license) persist to
//! `~/.config/glowingcat/comparecaracal-settings.json` (migrated from the legacy
//! `~/.comparecaracal-settings.json` on first use).

use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::colors::HighlightColors;
use crate::filters::NamedFilter;
use crate::license::LICENSE_SALT;

type HmacSha256 = Hmac<Sha256>;

/// Compute the expected 16-char (dash-less, uppercase) license key for an
/// email address.
pub fn expected_key(email: &str) -> String {
    let mut mac =
        HmacSha256::new_from_slice(LICENSE_SALT.as_bytes()).expect("HMAC accepts any key length");
    mac.update(email.to_lowercase().trim().as_bytes());
    let digest = mac.finalize().into_bytes();
    // Hex-encode, take the first 16 hex chars, uppercase.
    let hex = digest
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    hex[..16].to_uppercase()
}

/// Format a raw (dash-less) key as `XXXX-XXXX-XXXX-XXXX`.
pub fn format_key(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(16)
        .collect::<String>()
        .to_uppercase();
    clean
        .as_bytes()
        .chunks(4)
        .map(|c| std::str::from_utf8(c).unwrap_or(""))
        .collect::<Vec<_>>()
        .join("-")
}

/// Strip formatting (dashes/spaces) from a key, uppercasing.
pub fn normalize_key(key: &str) -> String {
    key.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_uppercase()
}

/// Whether `key` is a valid license for `email`.
pub fn is_valid(key: &str, email: &str) -> bool {
    let email = email.trim();
    if email.is_empty() {
        return false;
    }
    let clean = normalize_key(key);
    clean.len() == 16 && clean == expected_key(email)
}

/// Persisted user settings, stored as JSON in the home directory.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Settings {
    /// Saved license key (dash-less, uppercase) — empty if unlicensed.
    #[serde(default)]
    pub license_key: String,
    /// Email the license key was issued to.
    #[serde(default)]
    pub license_email: String,
    /// Number of times Compare or Synchronize was pressed; every
    /// [`NAG_EVERY`] presses the donation splash is shown to unlicensed users.
    #[serde(default)]
    pub use_count: u64,
    /// UI theme: "Light" or "Dark". Defaults to Dark (see `default_theme`) so
    /// existing settings files without this field keep the original look.
    #[serde(default = "default_theme")]
    pub theme: String,
    /// UI font size: "System", "Small", "Medium", or "Large". Defaults to
    /// "System" so existing settings files use the OS-defined size.
    #[serde(default = "default_font_size")]
    pub font_size: String,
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

/// Default theme when none is stored: Dark (the app's original appearance).
fn default_theme() -> String {
    "Dark".to_string()
}

/// Default font size when none is stored: follow the OS.
fn default_font_size() -> String {
    "System".to_string()
}

/// Fixed font-size tiers (in logical pixels / points at standard DPI).
pub const SMALL_FONT_PX: f32 = 12.0;
pub const MEDIUM_FONT_PX: f32 = 15.0;
pub const LARGE_FONT_PX: f32 = 18.0;

/// Create `dir` (and parents) and restrict it to the owner (0700 on Unix).
/// Best effort: failures are ignored and surface later as load/save errors.
fn ensure_private_dir(dir: &Path) {
    let _ = std::fs::create_dir_all(dir);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
}

/// Write `data` to `path`, creating it owner-only (0600 on Unix).
fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = f.set_permissions(std::fs::Permissions::from_mode(0o600));
    }
    f.write_all(data)
}

/// One-time migration: if `new` doesn't exist but `legacy` does, move it
/// (rename, falling back to copy + remove) and restrict it to 0600.
fn migrate_legacy(legacy: &Path, new: &Path) {
    if new.exists() || !legacy.is_file() {
        return;
    }
    if std::fs::rename(legacy, new).is_err() {
        if std::fs::copy(legacy, new).is_err() {
            return;
        }
        let _ = std::fs::remove_file(legacy);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(new, std::fs::Permissions::from_mode(0o600));
    }
}

#[cfg(test)]
thread_local! {
    /// Where a test thread keeps its settings instead of the user's home.
    pub static TEST_HOME: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// The folder whose `.config/glowingcat` holds the settings file.
fn settings_home() -> PathBuf {
    #[cfg(test)]
    if let Some(h) = TEST_HOME.with(|t| t.borrow().clone()) {
        return h;
    }
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

/// Where the hash cache database lives.
pub fn hash_cache_path() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(h) = TEST_HOME.with(|t| t.borrow().clone()) {
        return Some(
            h.join(".cache")
                .join("glowingcat")
                .join("comparecaracal-hashes.sqlite3"),
        );
    }
    comparecaracal_core::hashcache::SqliteHashCache::default_path()
}

impl Default for Settings {
    fn default() -> Self {
        // Deserializing an empty object applies every field's serde default.
        let s: Settings = serde_json::from_str("{}").expect("empty settings deserialize");
        s.sanitized()
    }
}

impl Settings {
    /// Fill in default highlight colors for blank or invalid entries.
    pub fn sanitized(mut self) -> Self {
        self.highlight_light = std::mem::take(&mut self.highlight_light).sanitized(false);
        self.highlight_dark = std::mem::take(&mut self.highlight_dark).sanitized(true);
        self
    }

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

    /// Path to `~/.config/glowingcat/comparecaracal-settings.json` (falls back to the
    /// current dir if the home directory can't be resolved). Creates the config
    /// dir (0700 on Unix) and migrates the legacy `~/.comparecaracal-settings.json`
    /// the first time it is resolved.
    pub fn path() -> PathBuf {
        let home = settings_home();
        let dir = home.join(".config").join("glowingcat");
        ensure_private_dir(&dir);
        let p = dir.join("comparecaracal-settings.json");
        migrate_legacy(&home.join(".comparecaracal-settings.json"), &p);
        p
    }

    /// Load settings, returning defaults if the file is missing or unreadable.
    pub fn load() -> Self {
        match std::fs::read_to_string(Self::path()) {
            Ok(s) => serde_json::from_str::<Settings>(&s)
                .map(Settings::sanitized)
                .unwrap_or_default(),
            Err(_) => Self::default(),
        }
    }

    /// Persist settings to disk (best-effort; returns any IO/serialize error).
    pub fn save(&self) -> std::io::Result<()> {
        let json = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        write_private(&Self::path(), json.as_bytes())
    }

    /// Count one press of Compare or Synchronize. Returns true when the
    /// donation splash is due: every `every`th press, never for licensed users.
    pub fn register_use(&mut self, every: u64) -> bool {
        self.use_count = self.use_count.wrapping_add(1);
        every > 0 && self.use_count % every == 0 && !self.is_licensed()
    }

    /// Whether the saved license is currently valid.
    pub fn is_licensed(&self) -> bool {
        is_valid(&self.license_key, &self.license_email)
    }

    /// Whether the UI theme is Dark. Treats any value other than "Light" as
    /// Dark, so a missing/empty field (older settings, `Default`) is Dark.
    pub fn theme_is_dark(&self) -> bool {
        !self.theme.eq_ignore_ascii_case("Light")
    }

    /// Resolve the configured font size to pixels. "System" uses the provided
    /// OS size; the fixed tiers are Small = 12, Medium = 15, Large = 18.
    pub fn font_size_px(&self, system_px: f32) -> f32 {
        match self.font_size.to_ascii_lowercase().as_str() {
            "small" => SMALL_FONT_PX,
            "medium" => MEDIUM_FONT_PX,
            "large" => LARGE_FONT_PX,
            // "system" and anything unrecognized fall back to the OS size.
            _ => system_px,
        }
    }

    /// The Font Size combo index: 0 = System, 1 = Small, 2 = Medium, 3 = Large.
    /// Unrecognized values map to System.
    pub fn font_size_index(&self) -> i32 {
        match self.font_size.to_ascii_lowercase().as_str() {
            "small" => 1,
            "medium" => 2,
            "large" => 3,
            _ => 0,
        }
    }

    /// Map a Font Size combo index back to its stored string.
    pub fn font_size_from_index(index: i32) -> String {
        match index {
            1 => "Small",
            2 => "Medium",
            3 => "Large",
            _ => "System",
        }
        .to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
                context_modifier: Settings::context_modifier_from_index(i),
                ..Settings::default()
            };
            assert_eq!(s.context_modifier_index(), i);
        }
        assert_eq!(Settings::context_modifier_from_index(1), "control");
        assert_eq!(Settings::context_modifier_from_index(2), "alt");
        assert_eq!(Settings::context_modifier_from_index(3), "meta");
        assert_eq!(Settings::context_modifier_from_index(99), "none");
        // An unrecognized value in the file falls back to the default.
        let bogus = Settings {
            context_modifier: "sideways".into(),
            ..Settings::default()
        };
        assert_eq!(bogus.context_modifier_index(), want);
        // Old settings files without the field get the default.
        let old: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(old.context_modifier_index(), want);
    }

    #[test]
    fn expected_key_is_16_upper_hex() {
        let k = expected_key("user@example.com");
        assert_eq!(k.len(), 16);
        assert!(k
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_lowercase()));
    }

    #[test]
    fn validation_is_case_and_dash_insensitive_and_email_normalized() {
        let email = "User@Example.com";
        let raw = expected_key(email); // 16 upper hex
        let dashed = format_key(&raw);
        // Exact.
        assert!(is_valid(&raw, email));
        // Dashed form accepted.
        assert!(is_valid(&dashed, email));
        // Lowercased key accepted.
        assert!(is_valid(&raw.to_lowercase(), email));
        // Email case/whitespace normalized.
        assert!(is_valid(&raw, "  user@example.com  "));
    }

    #[test]
    fn rejects_bad_key_or_empty_email() {
        let email = "user@example.com";
        assert!(!is_valid("0000-0000-0000-0000", email));
        assert!(!is_valid(&expected_key(email), ""));
        assert!(!is_valid("", email));
        // Wrong email -> different key.
        assert!(!is_valid(&expected_key("a@b.com"), "c@d.com"));
    }

    #[test]
    fn format_key_groups_in_fours() {
        assert_eq!(format_key("ABCDEF0123456789"), "ABCD-EF01-2345-6789");
        assert_eq!(format_key("abcd1234"), "ABCD-1234");
    }

    #[test]
    fn theme_defaults_to_dark_and_is_backward_compatible() {
        // A settings file predating the theme field deserializes to Dark.
        let s: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(s.theme, "Dark");
        assert!(s.theme_is_dark());

        // Explicit values are honored (case-insensitive).
        let light: Settings = serde_json::from_str(r#"{"theme":"Light"}"#).unwrap();
        assert!(!light.theme_is_dark());
        let dark: Settings = serde_json::from_str(r#"{"theme":"Dark"}"#).unwrap();
        assert!(dark.theme_is_dark());

        // Default::default() has an empty theme, which counts as Dark.
        assert!(Settings::default().theme_is_dark());
    }

    #[test]
    fn font_size_defaults_to_system_and_maps_to_pixels() {
        // A settings file predating the font_size field defaults to "System".
        let s: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(s.font_size, "System");
        assert_eq!(s.font_size_index(), 0);
        // System uses the provided OS size verbatim.
        assert_eq!(s.font_size_px(17.0), 17.0);

        let small: Settings = serde_json::from_str(r#"{"font_size":"Small"}"#).unwrap();
        assert_eq!(small.font_size_index(), 1);
        assert_eq!(small.font_size_px(17.0), SMALL_FONT_PX);
        assert_eq!(small.font_size_px(17.0), 12.0);

        let medium: Settings = serde_json::from_str(r#"{"font_size":"Medium"}"#).unwrap();
        assert_eq!(medium.font_size_index(), 2);
        assert_eq!(medium.font_size_px(17.0), MEDIUM_FONT_PX);
        assert_eq!(medium.font_size_px(17.0), 15.0);

        let large: Settings = serde_json::from_str(r#"{"font_size":"Large"}"#).unwrap();
        assert_eq!(large.font_size_index(), 3);
        assert_eq!(large.font_size_px(17.0), LARGE_FONT_PX);
        assert_eq!(large.font_size_px(17.0), 18.0);

        // Index round-trips through the string mapping.
        for i in 0..=3 {
            let name = Settings::font_size_from_index(i);
            let s = Settings {
                font_size: name,
                ..Default::default()
            };
            assert_eq!(s.font_size_index(), i);
        }
    }

    #[cfg(unix)]
    #[test]
    fn legacy_settings_migrate_with_private_perms() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("comparecaracal-mig-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let legacy = root.join(".comparecaracal-settings.json");
        std::fs::write(&legacy, b"{\"theme\":\"Light\"}").unwrap();
        std::fs::set_permissions(&legacy, std::fs::Permissions::from_mode(0o644)).unwrap();

        let dir = root.join(".config").join("glowingcat");
        ensure_private_dir(&dir);
        let new = dir.join("comparecaracal-settings.json");
        migrate_legacy(&legacy, &new);

        assert!(!legacy.exists());
        assert_eq!(std::fs::read(&new).unwrap(), b"{\"theme\":\"Light\"}");
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&new), 0o600);

        // An existing new file is never overwritten by a legacy one.
        std::fs::write(&legacy, b"old").unwrap();
        migrate_legacy(&legacy, &new);
        assert_eq!(std::fs::read(&new).unwrap(), b"{\"theme\":\"Light\"}");

        write_private(&new, b"{}").unwrap();
        assert_eq!(mode(&new), 0o600);
        let _ = std::fs::remove_dir_all(&root);
    }
}
