//! Named filter sets: saved include/exclude rules the user can switch between.

use comparecaracal_core::Filter;
use serde::{Deserialize, Serialize};

/// A filter with a name, as stored in the settings file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NamedFilter {
    pub name: String,
    pub filter: Filter,
}

/// Split a multi-line text box into patterns: one per line, blanks dropped.
pub fn parse_patterns(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

/// Join patterns back into the text of a multi-line box.
pub fn join_patterns(patterns: &[String]) -> String {
    patterns.join("\n")
}

/// Names in menu order: alphabetical, ignoring case.
pub fn sorted_names(filters: &[NamedFilter]) -> Vec<String> {
    let mut names: Vec<String> = filters.iter().map(|f| f.name.clone()).collect();
    names.sort_by_key(|n| n.to_lowercase());
    names
}

/// Check a name for saving. `editing` is the name of the filter being edited
/// (None when adding), which may keep its own name. Returns the trimmed name.
pub fn validate_name(
    raw: &str,
    editing: Option<&str>,
    existing: &[NamedFilter],
) -> Result<String, String> {
    let name = raw.trim();
    if name.is_empty() {
        return Err("Enter a name for the filter.".to_string());
    }
    if name.eq_ignore_ascii_case("none") {
        return Err("\"None\" is reserved. Choose another name.".to_string());
    }
    let clash = existing
        .iter()
        .any(|f| f.name.eq_ignore_ascii_case(name) && Some(f.name.as_str()) != editing);
    if clash {
        return Err(format!("A filter named \"{name}\" already exists."));
    }
    Ok(name.to_string())
}

/// Insert or replace a filter. `editing` is the original name when editing.
pub fn upsert(filters: &mut Vec<NamedFilter>, editing: Option<&str>, new: NamedFilter) {
    let pos = editing.and_then(|e| filters.iter().position(|f| f.name == e));
    match pos {
        Some(i) => filters[i] = new,
        None => filters.push(new),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nf(name: &str) -> NamedFilter {
        NamedFilter {
            name: name.to_string(),
            filter: Filter::default(),
        }
    }

    #[test]
    fn patterns_round_trip_and_drop_blanks() {
        assert_eq!(
            parse_patterns("  *.cpp \n\n.DS_Store\r\n   \n"),
            vec!["*.cpp", ".DS_Store"]
        );
        assert_eq!(join_patterns(&["a".into(), "b".into()]), "a\nb");
        assert!(parse_patterns("").is_empty());
    }

    #[test]
    fn names_sort_ignoring_case() {
        let f = [nf("zebra"), nf("Apple"), nf("mango")];
        assert_eq!(sorted_names(&f), vec!["Apple", "mango", "zebra"]);
    }

    #[test]
    fn name_validation() {
        let existing = [nf("Source"), nf("Docs")];
        assert_eq!(validate_name("  Web  ", None, &existing).unwrap(), "Web");
        assert!(validate_name("   ", None, &existing).is_err());
        assert!(validate_name("None", None, &existing).is_err());
        assert!(validate_name("none", None, &existing).is_err());
        assert!(validate_name("source", None, &existing).is_err());
        // Editing may keep (or re-case) its own name but not take another's.
        assert!(validate_name("Source", Some("Source"), &existing).is_ok());
        assert!(validate_name("SOURCE", Some("Source"), &existing).is_ok());
        assert!(validate_name("Docs", Some("Source"), &existing).is_err());
    }

    #[test]
    fn upsert_adds_or_replaces() {
        let mut f = vec![nf("a"), nf("b")];
        upsert(&mut f, None, nf("c"));
        assert_eq!(f.len(), 3);
        let mut renamed = nf("b2");
        renamed.filter.show_hidden = true;
        upsert(&mut f, Some("b"), renamed);
        assert_eq!(f.len(), 3);
        assert_eq!(f[1].name, "b2");
        assert!(f[1].filter.show_hidden);
    }

    #[test]
    fn settings_shape_deserializes() {
        let json = r#"{"name":"Web","filter":{"include_files":["*.html"],"show_hidden":true}}"#;
        let n: NamedFilter = serde_json::from_str(json).unwrap();
        assert_eq!(n.name, "Web");
        assert_eq!(n.filter.include_files, vec!["*.html"]);
        assert!(n.filter.show_hidden);
        assert!(n.filter.exclude_folders.is_empty());
    }
}
