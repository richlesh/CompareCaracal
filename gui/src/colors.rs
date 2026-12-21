//! User-selectable highlight colors.
//!
//! Each theme (light and dark) has its own set of six colors, stored in the
//! settings file as `#RRGGBB` strings. The UI tints (row backgrounds, text
//! colors, diff line backgrounds) are derived from these base colors.

use serde::{Deserialize, Serialize};

/// Number of configurable colors.
pub const COUNT: usize = 7;

/// Labels for the Settings dialog, in storage order.
pub const LABELS: [&str; COUNT] = [
    "Different",
    "Left only",
    "Right only",
    "Type differs",
    "Error",
    "Changed text",
    "Highlight",
];

/// Colors offered in the palette popup.
pub const PRESETS: [&str; 24] = [
    "#E53935", "#F85149", "#F0883E", "#FB8C00", "#F2C200", "#E3B341", "#FDD835", "#C0CA33",
    "#43A047", "#3FB950", "#2DA44E", "#00ACC1", "#58A6FF", "#1E88E5", "#1F6FEB", "#5C6BC0",
    "#8E24AA", "#D81B60", "#6D4C41", "#757575", "#9E9E9E", "#BDBDBD", "#455A64", "#000000",
];

/// The six base colors for one theme. Empty strings mean "use the default".
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HighlightColors {
    pub different: String,
    pub left_only: String,
    pub right_only: String,
    pub type_differs: String,
    pub error: String,
    pub changed_text: String,
    /// The highlight: checked buttons, selected rows and selected text.
    pub button: String,
}

impl HighlightColors {
    pub fn dark() -> Self {
        Self {
            different: "#E3B341".into(),
            left_only: "#58A6FF".into(),
            right_only: "#3FB950".into(),
            type_differs: "#F0883E".into(),
            error: "#F85149".into(),
            changed_text: "#D29922".into(),
            button: "#0000FF".into(),
        }
    }

    pub fn light() -> Self {
        Self {
            different: "#F2C200".into(),
            left_only: "#1F6FEB".into(),
            right_only: "#2DA44E".into(),
            type_differs: "#F97316".into(),
            error: "#DA3633".into(),
            changed_text: "#FFC107".into(),
            button: "#0000FF".into(),
        }
    }

    pub fn defaults(dark: bool) -> Self {
        if dark {
            Self::dark()
        } else {
            Self::light()
        }
    }

    pub fn get(&self, i: usize) -> &str {
        match i {
            0 => &self.different,
            1 => &self.left_only,
            2 => &self.right_only,
            3 => &self.type_differs,
            4 => &self.error,
            5 => &self.changed_text,
            _ => &self.button,
        }
    }

    fn slot(&mut self, i: usize) -> &mut String {
        match i {
            0 => &mut self.different,
            1 => &mut self.left_only,
            2 => &mut self.right_only,
            3 => &mut self.type_differs,
            4 => &mut self.error,
            5 => &mut self.changed_text,
            _ => &mut self.button,
        }
    }

    /// Set color `i` from a hex string. Returns false (changing nothing) when
    /// the text is not a valid color.
    pub fn set(&mut self, i: usize, hex: &str) -> bool {
        match parse_hex(hex) {
            Some(rgb) => {
                *self.slot(i) = to_hex(rgb);
                true
            }
            None => false,
        }
    }

    /// Replace missing or invalid entries with the defaults for the theme and
    /// normalize valid ones to `#RRGGBB`.
    pub fn sanitized(mut self, dark: bool) -> Self {
        let defaults = Self::defaults(dark);
        for i in 0..COUNT {
            let fixed = parse_hex(self.get(i))
                .map(to_hex)
                .unwrap_or_else(|| defaults.get(i).to_string());
            *self.slot(i) = fixed;
        }
        self
    }
}

pub type Rgb = [u8; 3];
pub type Rgba = [u8; 4];

/// Parse `#RRGGBB` or `RRGGBB` (case-insensitive, surrounding spaces ignored).
pub fn parse_hex(s: &str) -> Option<Rgb> {
    let t = s.trim().trim_start_matches('#');
    if t.len() != 6 || !t.is_ascii() {
        return None;
    }
    let v = u32::from_str_radix(t, 16).ok()?;
    Some([(v >> 16) as u8, (v >> 8) as u8, v as u8])
}

pub fn to_hex(c: Rgb) -> String {
    format!("#{:02X}{:02X}{:02X}", c[0], c[1], c[2])
}

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    [m(a[0], b[0]), m(a[1], b[1]), m(a[2], b[2])]
}

fn with_alpha(c: Rgb, a: f32) -> Rgba {
    [c[0], c[1], c[2], (a * 255.0).round() as u8]
}

/// Everything the UI needs, derived from the six base colors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Palette {
    /// Row tints for the folder view: different, left only, right only,
    /// type differs, error.
    pub row_bg: [Rgba; 5],
    /// Status text colors, same order.
    pub fg: [Rgb; 5],
    /// Text-diff line tints: changed, left only, right only.
    pub line_bg: [Rgba; 3],
    /// Highlight for the characters that changed inside a line.
    pub changed_text: Rgba,
    /// The highlight color, and the text color that stays readable on it.
    pub highlight: Rgb,
    pub highlight_text: Rgb,
}

/// Black or white, whichever reads better on `bg` (WCAG relative luminance).
pub fn contrast_color(bg: Rgb) -> Rgb {
    let lin = |c: u8| {
        let v = c as f32 / 255.0;
        if v <= 0.03928 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    let l = 0.2126 * lin(bg[0]) + 0.7152 * lin(bg[1]) + 0.0722 * lin(bg[2]);
    // Black text wins when the background is brighter than this midpoint.
    if l > 0.179 {
        [0, 0, 0]
    } else {
        [255, 255, 255]
    }
}

/// Derive the UI palette for a theme. Tints are translucent so they sit well
/// on either background; text colors are lightened on dark themes and
/// darkened on light ones to stay readable.
pub fn palette(c: &HighlightColors, dark: bool) -> Palette {
    let get = |i: usize| parse_hex(c.get(i)).unwrap_or([128, 128, 128]);
    let (row_a, line_a) = if dark { (0.16, 0.28) } else { (0.22, 0.35) };
    let fg = |rgb: Rgb| {
        if dark {
            mix(rgb, [255, 255, 255], 0.25)
        } else {
            mix(rgb, [0, 0, 0], 0.45)
        }
    };
    Palette {
        row_bg: [0, 1, 2, 3, 4].map(|i| with_alpha(get(i), row_a)),
        fg: [0, 1, 2, 3, 4].map(|i| fg(get(i))),
        line_bg: [0, 1, 2].map(|i| with_alpha(get(i), line_a)),
        changed_text: with_alpha(get(5), 0.68),
        highlight: get(6),
        highlight_text: contrast_color(get(6)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trip() {
        assert_eq!(parse_hex("#ff8000"), Some([255, 128, 0]));
        assert_eq!(parse_hex(" 00ff7F "), Some([0, 255, 127]));
        assert_eq!(to_hex([1, 2, 255]), "#0102FF");
        for bad in ["", "#fff", "#12345", "#1234567", "#GGGGGG", "ééé"] {
            assert_eq!(parse_hex(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn set_rejects_invalid_and_normalizes_valid() {
        let mut c = HighlightColors::dark();
        assert!(!c.set(0, "nope"));
        assert_eq!(c.different, "#E3B341");
        assert!(c.set(0, "abcdef"));
        assert_eq!(c.different, "#ABCDEF");
        assert!(c.set(5, "#000000"));
        assert_eq!(c.get(5), "#000000");
    }

    #[test]
    fn sanitize_fills_blanks_and_bad_values_per_theme() {
        let partial = HighlightColors {
            different: "#112233".into(),
            left_only: "bad".into(),
            ..Default::default()
        };
        let d = partial.clone().sanitized(true);
        assert_eq!(d.different, "#112233");
        assert_eq!(d.left_only, HighlightColors::dark().left_only);
        assert_eq!(d.error, HighlightColors::dark().error);
        let l = partial.sanitized(false);
        assert_eq!(l.left_only, HighlightColors::light().left_only);
        // Idempotent.
        assert_eq!(l.clone().sanitized(false), l);
    }

    #[test]
    fn default_highlight_is_blue_in_both_themes() {
        assert_eq!(HighlightColors::dark().button, "#0000FF");
        assert_eq!(HighlightColors::light().button, "#0000FF");
        // White text stays readable on it.
        assert_eq!(contrast_color([0, 0, 255]), [255, 255, 255]);
    }

    #[test]
    fn light_and_dark_defaults_differ_and_are_valid() {
        assert_ne!(HighlightColors::dark(), HighlightColors::light());
        for c in [HighlightColors::dark(), HighlightColors::light()] {
            for i in 0..COUNT {
                assert!(parse_hex(c.get(i)).is_some());
            }
        }
        assert!(PRESETS.iter().all(|p| parse_hex(p).is_some()));
    }

    #[test]
    fn palette_follows_the_chosen_colors_and_theme() {
        let mut c = HighlightColors::dark();
        c.set(1, "#FF0000");
        let dark = palette(&c, true);
        assert_eq!(dark.row_bg[1][..3], [255, 0, 0]);
        assert_eq!(dark.line_bg[1][..3], [255, 0, 0]);
        // Text is lightened on dark themes, darkened on light ones.
        assert!(dark.fg[1][1] > 0);
        let light = palette(&c, false);
        assert!(light.fg[1][0] < 255);
        assert!(light.row_bg[0][3] > dark.row_bg[0][3]);
        assert_eq!(dark.changed_text[3], 173);
    }

    #[test]
    fn highlight_text_contrasts_with_the_highlight() {
        assert_eq!(contrast_color([255, 255, 255]), [0, 0, 0]);
        assert_eq!(contrast_color([0, 0, 0]), [255, 255, 255]);
        assert_eq!(contrast_color([0x3B, 0x6F, 0xD4]), [255, 255, 255]);
        assert_eq!(contrast_color([0xB6, 0xD4, 0xFE]), [0, 0, 0]);
        let mut c = HighlightColors::dark();
        c.set(6, "#FFFF00");
        let p = palette(&c, true);
        assert_eq!(p.highlight, [255, 255, 0]);
        assert_eq!(p.highlight_text, [0, 0, 0]);
    }

    #[test]
    fn serde_fills_missing_fields_with_blanks() {
        let c: HighlightColors = serde_json::from_str(r##"{"different":"#010203"}"##).unwrap();
        assert_eq!(c.different, "#010203");
        assert_eq!(c.error, "");
    }
}
