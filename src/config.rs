//! Configuration: `.ansible-lint` file loading and CLI merging.
//!
//! The subset of ansible-lint's configuration that affects linting is
//! supported: `profile`, `exclude_paths`, `skip_list`, `warn_list`,
//! `enable_list` and `supported_ansible_also`. The file is parsed with our own YAML loader, so no
//! extra deserialization dependency is needed. Unknown keys are ignored,
//! which keeps existing ansible-lint configs usable as-is.

use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use crate::yaml::{parse_str, Node};

mod yamllint;
pub use yamllint::*;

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

/// ansible-lint's own default `warn_list`, applied only when neither the
/// config file nor the CLI specifies one — matching upstream's
/// `merge_config`, where any user-supplied `warn_list` fully replaces this
/// default rather than adding to it.
pub const DEFAULT_WARN_LIST: &[&str] = &["experimental", "jinja[spacing]", "fqcn[deep]"];

/// Settings of individual rules, under the keys ansible-lint reads them
/// from. Every field is optional so the default is a constant the tests
/// and the editor can point at.
#[derive(Debug, Clone)]
pub struct RuleOptions {
    /// `task_name_prefix`, the template `name[prefix]` builds the prefix
    /// of a tasks file's task names from; `None` is upstream's default,
    /// `"{stem} | "`.
    pub task_name_prefix: Option<String>,
    /// Whether `name[prefix]` is in `enable_list`. It decides more than
    /// whether that finding is shown: upstream reports a missing prefix
    /// *instead of* judging the name's casing, but only when the check
    /// is enabled.
    pub name_prefix_enabled: bool,
    /// `mock_modules`: modules upstream pretends are installed, so that
    /// `syntax-check[unknown-module]` does not report them.
    pub mock_modules: Vec<String>,
    /// `mock_roles`: roles upstream pretends are installed, which
    /// `role-not-found` does not report either.
    pub mock_roles: Vec<String>,
    /// `loop_var_prefix`, the regex (`{role}` standing for the role's
    /// name) a role's `loop_var` must match; `loop-var-prefix` checks
    /// nothing without it, as upstream.
    pub loop_var_prefix: Option<String>,
    /// `max_tasks` and `max_block_depth`, `complexity`'s limits.
    pub max_tasks: usize,
    pub max_block_depth: usize,
}

impl Default for RuleOptions {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl RuleOptions {
    pub const DEFAULT: RuleOptions = RuleOptions {
        task_name_prefix: None,
        name_prefix_enabled: false,
        mock_modules: Vec::new(),
        mock_roles: Vec::new(),
        loop_var_prefix: None,
        max_tasks: 100,
        max_block_depth: 20,
    };

    pub fn task_name_prefix(&self) -> &str {
        self.task_name_prefix.as_deref().unwrap_or("{stem} | ")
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
    /// Extra ansible-core branch prefixes (`"2.20."`) that
    /// `meta-runtime[unsupported-version]` should accept, from
    /// `supported_ansible_also`. The built-in list ages; this is how a
    /// project stays ahead of it.
    pub supported_ansible_also: Vec<String>,
    pub yamllint: YamllintConfig,
    /// Report everything alint can rather than only what ansible-lint
    /// would (`--extra`, or `extra_checks: true`).
    ///
    /// alint knows a few things upstream does not — that `firewall-cmd`
    /// has a module, that a play keyword is holding the wrong type, that
    /// free-form syntax is avoidable even when no parameters ride along
    /// with it. Those are worth having, and worth *not* having on by
    /// default: a run whose findings ansible-lint cannot reproduce is a
    /// run you can no longer diff against it. So they live here, one
    /// switch, off unless asked for.
    pub extra_checks: bool,
    /// Where to read third-party modules' argument specs from, for the
    /// `args` rule. `None` — the default, and what tests get — checks
    /// `ansible.builtin` only; the command line and the language server
    /// set it, so what is installed on the machine never leaks into a
    /// test's result.
    pub collections: Option<std::sync::Arc<crate::ansible::collections::Collections>>,
    /// The directory of the config file this came from: `exclude_paths`
    /// are relative to it, not to where alint runs.
    pub config_dir: Option<PathBuf>,
    /// Settings individual rules take from `.ansible-lint`.
    pub rule_options: RuleOptions,
    /// The ansible-lint release whose findings to match. Not a key of
    /// `.ansible-lint`: ansible-lint validates that file against its own
    /// schema and would reject it. See [`crate::upstream`].
    pub upstream: crate::upstream::Upstream,
}

/// Match a single pattern against a rule/violation. A pattern matches a
/// full id (`name[missing]`), a base id (`name`, matching all its
/// variants) or a rule tag. Shared by `skip_list`/`warn_list`/
/// `enable_list` matching here and by `# noqa` comment matching in
/// [`crate::noqa`], so the two suppression mechanisms agree on syntax.
///
/// ansible-lint's own ids are honored where alint splits one of them:
/// upstream's single `args[module]` is alint's `args[unknown]`,
/// `args[choice]`, `args[type]` and `args[missing]`, so a `# noqa:
/// args[module]` or `skip_list: [args[module]]` written for ansible-lint
/// covers all four here too.
pub fn id_matches(pattern: &str, full_id: &str, base_id: &str, tags: &[&str]) -> bool {
    pattern == full_id
        || pattern == base_id
        || full_id
            .strip_prefix(pattern)
            .is_some_and(|rest| rest.starts_with('['))
        || tags.contains(&pattern)
        || (pattern == "args[module]" && base_id == "args")
}

impl Config {
    fn list_matches(list: &[String], full_id: &str, base_id: &str, tags: &[&str]) -> bool {
        list.iter()
            .any(|pat| id_matches(pat, full_id, base_id, tags))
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

    /// Fold CLI-provided overrides onto a config already loaded from file
    /// (or the default). `profile_override` replaces the file's profile;
    /// the list options are appended to the file's lists. If the result
    /// has no `warn_list` at all, ansible-lint's own default is used —
    /// matching upstream's `merge_config`, a user-supplied `warn_list`
    /// (file or CLI) replaces the default rather than adding to it.
    pub fn merge_cli(
        mut self,
        profile_override: Option<Profile>,
        skip_list: &[String],
        warn_list: &[String],
        enable_list: &[String],
    ) -> Self {
        if let Some(profile) = profile_override {
            self.profile = Some(profile);
        }
        self.skip_list.extend(skip_list.iter().cloned());
        self.warn_list.extend(warn_list.iter().cloned());
        self.enable_list.extend(enable_list.iter().cloned());
        if self.warn_list.is_empty() {
            self.warn_list = DEFAULT_WARN_LIST.iter().map(|s| s.to_string()).collect();
        }
        // Retired ids keep meaning the rules they were renamed to.
        for list in [
            &mut self.skip_list,
            &mut self.warn_list,
            &mut self.enable_list,
        ] {
            for id in list.iter_mut() {
                if let Some(current) = crate::noqa::current_tag(id) {
                    *id = current.to_string();
                }
            }
        }
        self.rule_options.name_prefix_enabled =
            self.enable_list.iter().any(|id| id == "name[prefix]");
        self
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

/// The same for ansible-lint 6.x, which did not look for
/// `.ansible-lint.yml` or `.ansible-lint.yaml` yet.
const V6_CONFIG_NAMES: [&str; 3] = [
    ".ansible-lint",
    ".config/ansible-lint.yml",
    ".config/ansible-lint.yaml",
];

/// Find the config file the way ansible-lint does: in `dir`, else in
/// each parent directory in turn — but not past the root of the git
/// checkout `dir` is in, so a project without a config never picks up
/// one belonging to some enclosing project.
pub fn discover_config(dir: &Path) -> Option<PathBuf> {
    discover_config_for(dir, crate::upstream::Upstream::Latest)
}

/// [`discover_config`] under the names the given ansible-lint release
/// looks for.
pub fn discover_config_for(dir: &Path, upstream: crate::upstream::Upstream) -> Option<PathBuf> {
    // `.ansible-lint.y*ml` came with 24.12.
    let names: &[&str] = if upstream < crate::upstream::Upstream::V24 {
        &V6_CONFIG_NAMES
    } else {
        &DEFAULT_CONFIG_NAMES
    };
    let start = std::env::current_dir()
        .map(|cwd| cwd.join(dir))
        .unwrap_or_else(|_| dir.to_path_buf());
    for dir in start.ancestors() {
        if let Some(found) = names
            .iter()
            .map(|name| dir.join(name))
            .find(|p| p.is_file())
        {
            return Some(found);
        }
        if dir.join(".git").exists() {
            return None;
        }
    }
    None
}

/// Locations probed for a project `.yamllint`, matching ansible-lint's own
/// search order (a flat check of the given directory, no walking upward).
const DEFAULT_YAMLLINT_NAMES: [&str; 3] = [".yamllint", ".yamllint.yml", ".yamllint.yaml"];

/// Find the default yamllint config file under `dir`, if any.
pub fn discover_yamllint(dir: &Path) -> Option<PathBuf> {
    DEFAULT_YAMLLINT_NAMES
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
    let text = std::fs::read_to_string(path).map_err(|e| ConfigError::Io(path.to_path_buf(), e))?;
    let parsed =
        parse_str(&text).map_err(|e| ConfigError::Parse(path.to_path_buf(), e.to_string()))?;
    let mut config = Config {
        config_dir: path
            .parent()
            .and_then(|dir| std::env::current_dir().ok().map(|cwd| cwd.join(dir))),
        ..Config::default()
    };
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
    config.supported_ansible_also = string_list(root.get("supported_ansible_also"));
    config.rule_options.mock_modules = string_list(root.get("mock_modules"));
    config.rule_options.mock_roles = string_list(root.get("mock_roles"));
    config.rule_options.task_name_prefix = root
        .get("task_name_prefix")
        .and_then(Node::as_str)
        .map(str::to_string);
    config.rule_options.loop_var_prefix = root
        .get("loop_var_prefix")
        .and_then(Node::as_str)
        .map(str::to_string);
    let limit = |key: &str, default: usize| {
        root.get(key)
            .and_then(Node::as_int)
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(default)
    };
    config.rule_options.max_tasks = limit("max_tasks", 100);
    config.rule_options.max_block_depth = limit("max_block_depth", 20);
    // alint's own key: ansible-lint ignores unknown keys, so a shared
    // config file stays valid for both tools.
    config.extra_checks = root
        .get("extra_checks")
        .and_then(crate::yaml::Node::as_bool)
        .unwrap_or(false);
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

    /// 6.x looked for `.ansible-lint` and `.config/ansible-lint.y*ml`
    /// only.
    #[test]
    fn ansible_lint_6_did_not_look_for_ansible_lint_yml() {
        let dir = std::env::temp_dir().join(format!("alint-config-names-{}", std::process::id()));
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::write(dir.join(".ansible-lint.yml"), "---\n").unwrap();
        let latest = discover_config_for(&dir, crate::upstream::Upstream::Latest);
        let v6 = discover_config_for(&dir, crate::upstream::Upstream::V6);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(latest, Some(dir.join(".ansible-lint.yml")));
        assert_eq!(v6, None);
    }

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

    /// yamllint's `ignore:`, as a list or a multi-line string; absolute
    /// paths outside the config's directory must not panic.
    #[test]
    fn yamllint_ignore_patterns_are_honored() {
        let dir = std::env::temp_dir().join(format!("alint-yl-ignore-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(".yamllint");
        for config in [
            "extends: default\nignore:\n  - vault.yml\n  - /generated/\n",
            "extends: default\nignore: |\n  vault.yml\n  /generated/\n",
        ] {
            std::fs::write(&path, config).unwrap();
            let loaded = load_yamllint(&path).unwrap();
            assert!(loaded.ignores("inventory/group_vars/all/vault.yml"));
            assert!(loaded.ignores("vault.yml"));
            assert!(loaded.ignores("generated/x.yml"));
            assert!(!loaded.ignores("sub/generated/x.yml"));
            assert!(!loaded.ignores("site.yml"));
            assert!(loaded.ignores("/somewhere/else/vault.yml"));
            assert!(!loaded.ignores("/somewhere/else/site.yml"));
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn merge_cli_falls_back_to_default_warn_list_when_unset() {
        let config = Config::default().merge_cli(None, &[], &[], &[]);
        assert_eq!(config.warn_list, DEFAULT_WARN_LIST);
    }

    #[test]
    fn merge_cli_user_warn_list_replaces_the_default() {
        let config = Config::default().merge_cli(None, &[], &["fqcn".to_string()], &[]);
        assert_eq!(config.warn_list, vec!["fqcn".to_string()]);
    }

    #[test]
    fn merge_cli_file_warn_list_also_replaces_the_default() {
        let file_config = Config {
            warn_list: vec!["no-changed-when".to_string()],
            ..Config::default()
        };
        let config = file_config.merge_cli(None, &[], &[], &[]);
        assert_eq!(config.warn_list, vec!["no-changed-when".to_string()]);
    }

    #[test]
    fn merge_cli_appends_skip_and_enable_lists_and_overrides_profile() {
        let file_config = Config {
            profile: Some(Profile::Moderate),
            skip_list: vec!["yaml".to_string()],
            ..Config::default()
        };
        let config = file_config.merge_cli(
            Some(Profile::Production),
            &["name".to_string()],
            &[],
            &["only-builtins".to_string()],
        );
        assert_eq!(config.profile, Some(Profile::Production));
        assert_eq!(
            config.skip_list,
            vec!["yaml".to_string(), "name".to_string()]
        );
        assert_eq!(config.enable_list, vec!["only-builtins".to_string()]);
    }

    #[test]
    fn profile_ordering() {
        assert!(Profile::Min < Profile::Basic);
        assert!(Profile::Safety < Profile::Production);
        assert_eq!("moderate".parse::<Profile>().unwrap(), Profile::Moderate);
        assert!("bogus".parse::<Profile>().is_err());
    }
}
