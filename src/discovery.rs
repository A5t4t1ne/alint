//! File discovery: which YAML files get linted.
//!
//! Directories are walked with the `ignore` crate, so `.gitignore` rules
//! and hidden directories (`.git`, `.github`, ...) are respected the same
//! way ripgrep does it. Files passed explicitly on the command line are
//! always linted, whatever their name.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use ignore::WalkBuilder;

/// A file selected for linting.
pub struct Candidate {
    pub path: PathBuf,
    /// Normalized display path (relative, `/`-separated).
    pub rel_path: String,
}

/// Expand CLI paths into the list of files to lint. `excludes` are
/// path prefixes from `exclude_paths` config.
pub fn discover(paths: &[PathBuf], excludes: &[String]) -> Vec<Candidate> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<Candidate> = Vec::new();

    let mut push = |path: PathBuf, force: bool| {
        let rel = display_path(&path);
        if !force && is_excluded(&rel, excludes) {
            return;
        }
        if seen.insert(rel.clone()) {
            out.push(Candidate {
                path,
                rel_path: rel,
            });
        }
    };

    for path in paths {
        if path.is_file() {
            // Explicit files are linted even if excluded or non-.yml.
            push(path.clone(), true);
            continue;
        }
        let walker = WalkBuilder::new(path).follow_links(false).build();
        for entry in walker.flatten() {
            if !entry.file_type().is_some_and(|t| t.is_file()) {
                continue;
            }
            if !has_yaml_extension(entry.path()) {
                continue;
            }
            push(entry.into_path(), false);
        }
    }

    // Deterministic input order (also gives deterministic output order).
    out.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    out
}

fn has_yaml_extension(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|e| e.to_str()),
        Some("yml") | Some("yaml")
    )
}

/// Normalize a path for display and exclude matching: strip a leading
/// `./` and use forward slashes.
pub fn display_path(path: &Path) -> String {
    let s = path.to_string_lossy();
    let s = s.strip_prefix("./").unwrap_or(&s);
    if std::path::MAIN_SEPARATOR == '/' {
        s.to_string()
    } else {
        s.replace(std::path::MAIN_SEPARATOR, "/")
    }
}

fn is_excluded(rel_path: &str, excludes: &[String]) -> bool {
    excludes.iter().any(|ex| {
        let ex = ex.trim_end_matches('/');
        rel_path == ex || rel_path.starts_with(&format!("{ex}/"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exclusion_is_prefix_based() {
        let excludes = vec!["vendor".to_string(), "roles/legacy/".to_string()];
        assert!(is_excluded("vendor/x.yml", &excludes));
        assert!(is_excluded("roles/legacy/tasks/main.yml", &excludes));
        assert!(!is_excluded("vendored/x.yml", &excludes));
        assert!(!is_excluded("roles/new/tasks/main.yml", &excludes));
    }
}
