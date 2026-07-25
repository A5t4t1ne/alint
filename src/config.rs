//! Configuration: `.ansible-lint` file loading and CLI merging.
//!
//! The subset of ansible-lint's configuration that affects linting is
//! supported: `profile`, `exclude_paths`, `skip_list`, `warn_list` and
//! `enable_list`. The file is parsed with our own YAML loader, so no
//! extra deserialization dependency is needed. Unknown keys are ignored,
//! which keeps existing ansible-lint configs usable as-is.

use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use crate::yaml::{parse_str, Node};

/// Rule profiles, ordered by strictness. Mirrors ansible-lint: selecting a
/// profile enables every rule assigned to it *and* to all weaker profiles.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Profile {
    Min,
    Basic,
    Moderate,
    Safety,
    Shared,
    Production,
}

impl FromStr for Profile {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "min" => Ok(Profile::Min),
            "basic" => Ok(Profile::Basic),
            "moderate" => Ok(Profile::Moderate),
            "safety" => Ok(Profile::Safety),
            "shared" => Ok(Profile::Shared),
            "production" => Ok(Profile::Production),
            other => Err(format!(
                "unknown profile '{other}' (expected min, basic, moderate, safety, shared or production)"
            )),
        }
    }
}

impl fmt::Display for Profile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Profile::Min => "min",
            Profile::Basic => "basic",
            Profile::Moderate => "moderate",
            Profile::Safety => "safety",
            Profile::Shared => "shared",
            Profile::Production => "production",
        };
        f.write_str(name)
    }
}

/// Fully resolved configuration the runner works from (file + CLI merged;
/// CLI wins where both specify a value, lists are concatenated).
#[derive(Debug, Default)]
pub struct Config {
    /// `None` means "no profile filter": all stable rules run.
    pub profile: Option<Profile>,
    pub exclude_paths: Vec<String>,
    pub skip_list: Vec<String>,
    pub warn_list: Vec<String>,
    pub enable_list: Vec<String>,
}

/// Match a single pattern against a rule/violation. A pattern matches a
/// full id (`name[missing]`), a base id (`name`, matching all its
/// variants) or a rule tag. Shared by `skip_list`/`warn_list`/
/// `enable_list` matching here and by `# noqa` comment matching in
/// [`crate::noqa`], so the two suppression mechanisms agree on syntax.
pub fn id_matches(pattern: &str, full_id: &str, base_id: &str, tags: &[&str]) -> bool {
    pattern == full_id
        || pattern == base_id
        || full_id
            .strip_prefix(pattern)
            .is_some_and(|rest| rest.starts_with('['))
        || tags.contains(&pattern)
}

impl Config {
    fn list_matches(list: &[String], full_id: &str, base_id: &str, tags: &[&str]) -> bool {
        list.iter().any(|pat| id_matches(pat, full_id, base_id, tags))
    }

    pub fn is_skipped(&self, full_id: &str, base_id: &str, tags: &[&str]) -> bool {
        Self::list_matches(&self.skip_list, full_id, base_id, tags)
    }

    pub fn is_warning(&self, full_id: &str, base_id: &str, tags: &[&str]) -> bool {
        Self::list_matches(&self.warn_list, full_id, base_id, tags)
    }

    pub fn is_enabled_extra(&self, full_id: &str, base_id: &str, tags: &[&str]) -> bool {
        Self::list_matches(&self.enable_list, full_id, base_id, tags)
    }
}

/// Locations probed when no `--config` is given, in ansible-lint's order.
const DEFAULT_CONFIG_NAMES: [&str; 5] = [
    ".ansible-lint",
    ".ansible-lint.yml",
    ".ansible-lint.yaml",
    ".config/ansible-lint.yml",
    ".config/ansible-lint.yaml",
];

/// Find the default config file under `dir`, if any.
pub fn discover_config(dir: &Path) -> Option<PathBuf> {
    DEFAULT_CONFIG_NAMES
        .iter()
        .map(|name| dir.join(name))
        .find(|p| p.is_file())
}

#[derive(Debug)]
pub enum ConfigError {
    Io(PathBuf, std::io::Error),
    Parse(PathBuf, String),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::Io(p, e) => write!(f, "cannot read config {}: {e}", p.display()),
            ConfigError::Parse(p, e) => write!(f, "cannot parse config {}: {e}", p.display()),
        }
    }
}

impl std::error::Error for ConfigError {}

pub fn load_config(path: &Path) -> Result<Config, ConfigError> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| ConfigError::Io(path.to_path_buf(), e))?;
    let parsed =
        parse_str(&text).map_err(|e| ConfigError::Parse(path.to_path_buf(), e.to_string()))?;
    let mut config = Config::default();
    let Some(root) = parsed.docs.first() else {
        return Ok(config);
    };

    if let Some(profile) = root.get("profile").and_then(Node::as_str) {
        config.profile = Some(
            profile
                .parse()
                .map_err(|e: String| ConfigError::Parse(path.to_path_buf(), e))?,
        );
    }
    config.exclude_paths = string_list(root.get("exclude_paths"));
    config.skip_list = string_list(root.get("skip_list"));
    config.warn_list = string_list(root.get("warn_list"));
    config.enable_list = string_list(root.get("enable_list"));
    Ok(config)
}

fn string_list(node: Option<&Node>) -> Vec<String> {
    node.and_then(Node::as_seq)
        .map(|items| {
            items
                .iter()
                .filter_map(|n| n.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pattern_matching_covers_full_base_and_tags() {
        let config = Config {
            skip_list: vec!["name".into(), "yaml[trailing-spaces]".into(), "risk".into()],
            ..Config::default()
        };
        assert!(config.is_skipped("name[missing]", "name", &[]));
        assert!(config.is_skipped("name", "name", &[]));
        assert!(config.is_skipped("yaml[trailing-spaces]", "yaml", &[]));
        assert!(!config.is_skipped("yaml[key-duplicates]", "yaml", &[]));
        assert!(config.is_skipped("risky-shell-pipe", "risky-shell-pipe", &["risk"]));
        // "name" must not match "names[x]" by accident.
        assert!(!config.is_skipped("names[x]", "names", &[]));
    }

    #[test]
    fn profile_ordering() {
        assert!(Profile::Min < Profile::Basic);
        assert!(Profile::Safety < Profile::Production);
        assert_eq!("moderate".parse::<Profile>().unwrap(), Profile::Moderate);
        assert!("bogus".parse::<Profile>().is_err());
    }
}
