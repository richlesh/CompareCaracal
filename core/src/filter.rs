//! Include/exclude rules applied while scanning.

use crate::{Error, Result};
use globset::{Glob, GlobSet, GlobSetBuilder};
use std::path::Path;

/// User-facing filter settings. Patterns are globs matched against the path
/// relative to the compare root, using `/` separators. A pattern with no `/`
/// matches a file or folder of that name at any depth (like `.gitignore`).
#[derive(Clone, Debug, Default)]
pub struct Filter {
    /// If non-empty, only files matching at least one pattern are compared.
    /// Folders are never excluded by include patterns.
    pub include: Vec<String>,
    /// Files and folders matching any pattern are skipped (folders are pruned).
    pub exclude: Vec<String>,
    /// When false (the default), names starting with `.` are skipped.
    pub show_hidden: bool,
}

/// A [`Filter`] with its globs compiled.
#[derive(Clone, Debug)]
pub struct CompiledFilter {
    include: Option<GlobSet>,
    exclude: GlobSet,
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

impl Filter {
    pub fn compile(&self) -> Result<CompiledFilter> {
        let include = if self.include.iter().all(|s| s.trim().is_empty()) {
            None
        } else {
            Some(build(&self.include)?)
        };
        Ok(CompiledFilter {
            include,
            exclude: build(&self.exclude)?,
            show_hidden: self.show_hidden,
        })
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
        if self.exclude.is_match(&rel_s) {
            return false;
        }
        if !is_dir {
            if let Some(inc) = &self.include {
                return inc.is_match(&rel_s);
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

    fn f(include: &[&str], exclude: &[&str], hidden: bool) -> CompiledFilter {
        Filter {
            include: include.iter().map(|s| s.to_string()).collect(),
            exclude: exclude.iter().map(|s| s.to_string()).collect(),
            show_hidden: hidden,
        }
        .compile()
        .unwrap()
    }

    #[test]
    fn bare_name_matches_any_depth() {
        let c = f(&[], &["*.o", "target"], true);
        assert!(!c.accepts(Path::new("a/b/x.o"), false));
        assert!(!c.accepts(Path::new("x.o"), false));
        assert!(!c.accepts(Path::new("sub/target"), true));
        assert!(!c.accepts(Path::new("target/debug/x"), false));
        assert!(c.accepts(Path::new("src/main.rs"), false));
    }

    #[test]
    fn slash_patterns_are_anchored() {
        let c = f(&[], &["build/out"], true);
        assert!(!c.accepts(Path::new("build/out"), true));
        assert!(!c.accepts(Path::new("build/out/a.txt"), false));
        assert!(c.accepts(Path::new("x/build/out"), true));
    }

    #[test]
    fn hidden_files_are_skipped_by_default() {
        let c = f(&[], &[], false);
        assert!(!c.accepts(Path::new(".git"), true));
        assert!(!c.accepts(Path::new("a/.env"), false));
        assert!(c.accepts(Path::new("a/env"), false));
    }

    #[test]
    fn include_applies_to_files_only() {
        let c = f(&["*.rs"], &[], true);
        assert!(c.accepts(Path::new("src"), true));
        assert!(c.accepts(Path::new("src/main.rs"), false));
        assert!(!c.accepts(Path::new("src/main.c"), false));
    }

    #[test]
    fn bad_pattern_is_reported() {
        let r = Filter {
            exclude: vec!["[".into()],
            ..Default::default()
        }
        .compile();
        assert!(matches!(r, Err(Error::BadPattern { .. })));
    }
}
