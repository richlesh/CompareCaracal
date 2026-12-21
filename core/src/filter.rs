//! Include/exclude rules applied while scanning.

use crate::{Error, Result};
use globset::{Glob, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// User-facing filter settings. Patterns are globs matched against the path
/// relative to the compare root, using `/` separators. A pattern with no `/`
/// matches a file or folder of that name at any depth (like `.gitignore`).
///
/// Four lists, as in the filter editor:
/// - **include files**: if non-empty, only files matching one of them are
///   compared. Folders are unaffected.
/// - **exclude files**: files matching any of them are skipped.
/// - **include folders**: if non-empty, files are compared only when the folder
///   that holds them matches (or sits inside a matching folder). Files directly
///   in the compare root are never held back by this list.
/// - **exclude folders**: folders matching any of them are skipped along with
///   everything inside.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Filter {
    pub include_files: Vec<String>,
    pub exclude_files: Vec<String>,
    pub include_folders: Vec<String>,
    pub exclude_folders: Vec<String>,
    /// When false (the default), names starting with `.` are skipped.
    pub show_hidden: bool,
}

/// A [`Filter`] with its globs compiled.
#[derive(Clone, Debug)]
pub struct CompiledFilter {
    include_files: Option<GlobSet>,
    exclude_files: GlobSet,
    include_folders: Option<GlobSet>,
    exclude_folders: GlobSet,
    show_hidden: bool,
}

fn build(patterns: &[String]) -> Result<GlobSet> {
    let mut b = GlobSetBuilder::new();
    for p in patterns {
        let p = p.trim().replace('\\', "/");
        if p.is_empty() {
            continue;
        }
        let anchored = p.trim_start_matches('/').to_string();
        let mut add = |pat: &str| -> Result<()> {
            let g = Glob::new(pat).map_err(|e| Error::BadPattern {
                pattern: p.clone(),
                message: e.to_string(),
            })?;
            b.add(g);
            Ok(())
        };
        if p.contains('/') {
            add(&anchored)?;
            // A pattern naming a folder also covers everything beneath it.
            add(&format!("{}/**", anchored.trim_end_matches('/')))?;
        } else {
            add(&p)?;
            add(&format!("**/{p}"))?;
            // Also everything beneath a matching folder.
            add(&format!("**/{p}/**"))?;
        }
    }
    b.build().map_err(|e| Error::Other(e.to_string()))
}

fn is_blank(list: &[String]) -> bool {
    list.iter().all(|s| s.trim().is_empty())
}

impl Filter {
    pub fn compile(&self) -> Result<CompiledFilter> {
        let optional = |list: &[String]| -> Result<Option<GlobSet>> {
            if is_blank(list) {
                Ok(None)
            } else {
                build(list).map(Some)
            }
        };
        Ok(CompiledFilter {
            include_files: optional(&self.include_files)?,
            exclude_files: build(&self.exclude_files)?,
            include_folders: optional(&self.include_folders)?,
            exclude_folders: build(&self.exclude_folders)?,
            show_hidden: self.show_hidden,
        })
    }

    /// True when no pattern is set and hidden files stay hidden.
    pub fn is_empty(&self) -> bool {
        is_blank(&self.include_files)
            && is_blank(&self.exclude_files)
            && is_blank(&self.include_folders)
            && is_blank(&self.exclude_folders)
            && !self.show_hidden
    }
}

impl CompiledFilter {
    /// Whether an entry (relative path, `is_dir`) should be visited at all.
    pub fn accepts(&self, rel: &Path, is_dir: bool) -> bool {
        if !self.show_hidden {
            let hidden = rel
                .file_name()
                .map(|n| n.to_string_lossy().starts_with('.'))
                .unwrap_or(false);
            if hidden {
                return false;
            }
        }
        let rel_s = rel_to_slash(rel);
        // Exclude-folder patterns also match everything beneath a folder, so
        // this prunes folders and rejects files inside excluded folders.
        if self.exclude_folders.is_match(&rel_s) {
            return false;
        }
        if is_dir {
            return true;
        }
        if self.exclude_files.is_match(&rel_s) {
            return false;
        }
        if let Some(inc) = &self.include_files {
            if !inc.is_match(&rel_s) {
                return false;
            }
        }
        if let Some(inc) = &self.include_folders {
            if let Some(parent) = rel.parent() {
                if !parent.as_os_str().is_empty() && !inc.is_match(rel_to_slash(parent)) {
                    return false;
                }
            }
        }
        true
    }
}

fn rel_to_slash(p: &Path) -> String {
    p.components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    fn f(
        include_files: &[&str],
        exclude_files: &[&str],
        include_folders: &[&str],
        exclude_folders: &[&str],
        hidden: bool,
    ) -> CompiledFilter {
        Filter {
            include_files: v(include_files),
            exclude_files: v(exclude_files),
            include_folders: v(include_folders),
            exclude_folders: v(exclude_folders),
            show_hidden: hidden,
        }
        .compile()
        .unwrap()
    }

    #[test]
    fn exclude_files_match_any_depth_but_not_folders() {
        let c = f(&[], &["*.o", ".DS_Store"], &[], &[], true);
        assert!(!c.accepts(Path::new("a/b/x.o"), false));
        assert!(!c.accepts(Path::new("x.o"), false));
        assert!(!c.accepts(Path::new("sub/.DS_Store"), false));
        assert!(c.accepts(Path::new("src/main.rs"), false));
        // A folder named like a file pattern is not pruned by it.
        assert!(c.accepts(Path::new("weird.o"), true));
    }

    #[test]
    fn exclude_folders_prune_contents() {
        let c = f(&[], &[], &[], &["target", "build/out"], true);
        assert!(!c.accepts(Path::new("sub/target"), true));
        assert!(!c.accepts(Path::new("target/debug/x"), false));
        assert!(!c.accepts(Path::new("build/out"), true));
        assert!(!c.accepts(Path::new("build/out/a.txt"), false));
        assert!(
            c.accepts(Path::new("x/build/out"), true),
            "slash patterns are anchored"
        );
        assert!(c.accepts(Path::new("src/main.rs"), false));
    }

    #[test]
    fn include_files_apply_to_files_only() {
        let c = f(&["*.rs"], &[], &[], &[], true);
        assert!(c.accepts(Path::new("src"), true));
        assert!(c.accepts(Path::new("src/main.rs"), false));
        assert!(!c.accepts(Path::new("src/main.c"), false));
    }

    #[test]
    fn include_folders_hold_back_files_in_other_folders() {
        let c = f(&[], &[], &["src"], &[], true);
        assert!(
            c.accepts(Path::new("top.txt"), false),
            "root files are never held back"
        );
        assert!(c.accepts(Path::new("src/a.rs"), false));
        assert!(
            c.accepts(Path::new("src/deep/b.rs"), false),
            "inside a matching folder"
        );
        assert!(
            c.accepts(Path::new("lib/src/c.rs"), false),
            "bare names match at any depth"
        );
        assert!(!c.accepts(Path::new("docs/readme.md"), false));
        assert!(
            c.accepts(Path::new("docs"), true),
            "folders themselves are still visited"
        );
    }

    #[test]
    fn star_for_include_folders_matches_everything() {
        let c = f(&["*.cpp"], &[".DS_Store"], &["*"], &[], true);
        assert!(c.accepts(Path::new("a/b/c.cpp"), false));
        assert!(c.accepts(Path::new("c.cpp"), false));
        assert!(!c.accepts(Path::new("a/c.h"), false));
        assert!(!c.accepts(Path::new("a/.DS_Store"), false));
    }

    #[test]
    fn hidden_files_are_skipped_by_default() {
        let c = f(&[], &[], &[], &[], false);
        assert!(!c.accepts(Path::new(".git"), true));
        assert!(!c.accepts(Path::new("a/.env"), false));
        assert!(c.accepts(Path::new("a/env"), false));
    }

    #[test]
    fn blank_lines_are_ignored_and_bad_patterns_reported() {
        let c = f(&["  ", ""], &[], &[], &[], true);
        assert!(c.accepts(Path::new("anything.txt"), false));
        let r = Filter {
            exclude_files: v(&["["]),
            ..Default::default()
        }
        .compile();
        assert!(matches!(r, Err(Error::BadPattern { .. })));
    }

    #[test]
    fn emptiness_and_serde_defaults() {
        assert!(Filter::default().is_empty());
        assert!(!Filter {
            show_hidden: true,
            ..Default::default()
        }
        .is_empty());
        let parsed: Filter = serde_json::from_str(r#"{"exclude_files":["*.o"]}"#).unwrap();
        assert_eq!(parsed.exclude_files, v(&["*.o"]));
        assert!(parsed.include_folders.is_empty());
    }
}
