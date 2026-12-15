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

use crate::yaml::{parse_str, Node, Value};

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

/// The subset of a project's `.yamllint` file that alint's own `yaml[*]`
/// checks honor. ansible-lint bundles its own yamllint overlay (not
/// vanilla yamllint's defaults) as the baseline every project's
/// `.yamllint` is layered on top of — these defaults mirror that overlay
/// (`ansiblelint/data/.yamllint` upstream), which is why `document_start`
/// is off by default: ansible-lint disables it too.
///
/// Most rules alint implements at the text level (in
/// [`crate::rules::yaml_rules`]) are configurable here; `key-duplicates`,
/// `truthy` and `octal-values` are instead detected during YAML parsing
/// itself (see [`crate::yaml::loader`]) and filtered against `truthy`/
/// `forbid_implicit_octal`/`forbid_explicit_octal` below before
/// `yaml_rules` reports them. `key-duplicates` alone has no
/// configuration alint reads, so it stays unconditionally on — matching
/// yamllint's own default, which ansible-lint's overlay does not touch.
#[derive(Debug, Clone)]
pub struct YamllintConfig {
    pub document_start: bool,
    pub trailing_spaces: bool,
    pub new_line_at_end_of_file: bool,
    /// `None` means the rule is disabled; `Some(max)` is the longest
    /// permitted line width.
    pub line_length: Option<usize>,
    /// `line-length`'s `allow-non-breakable-words`, on by default as in
    /// yamllint: a line that is one word (a URL, say) after its
    /// indentation and a leading `- ` or `# ` may be as long as it is.
    pub line_length_allows_long_words: bool,
    /// Flag a bare leading-zero number (`mode: 0755`) as a forbidden
    /// implicit octal. Unlike most other fields here, this is `true` by
    /// default: vanilla yamllint ships `octal-values: disable`, but
    /// ansible-lint's overlay explicitly turns both `octal-values`
    /// sub-checks on (`forbid-implicit-octal`/`forbid-explicit-octal:
    /// true`), so that — not vanilla yamllint — is the baseline this
    /// mirrors, same as `document_start`/`line_length` above.
    pub forbid_implicit_octal: bool,
    /// Flag an explicit `0o`-prefixed number (`mode: 0o755`) as forbidden.
    pub forbid_explicit_octal: bool,
    /// Consecutive blank line limits. `None` means the rule is disabled.
    pub empty_lines: Option<EmptyLines>,
    /// Comment formatting. `None` means the rule is disabled.
    pub comments: Option<Comments>,
    /// Indentation. `None` means the rule is disabled.
    pub indentation: Option<Indentation>,
    /// Flag a non-canonical truthy spelling (`True`, `yes`, `On`, ...).
    /// Unlike `forbid_implicit_octal`/`forbid_explicit_octal`, yamllint's
    /// *own* default already has this on — ansible-lint's overlay does
    /// not touch it — so `true` is the right default both with and
    /// without a project `.yamllint`.
    pub truthy: bool,
    /// yamllint's own `ignore:`/`ignore-from-file:` — files yamllint
    /// does not check at all, so no `yaml[*]` finding is reported for
    /// them (ansible-lint runs yamllint, which honors this).
    pub ignore: Option<YamllintIgnore>,
}

/// yamllint's `comments` rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Comments {
    /// Spaces required between code and a comment that follows it on the
    /// same line. `None` is yamllint's `-1`: do not check.
    ///
    /// The default is **1**, not yamllint's own 2, because ansible-lint's
    /// overlay lowers it — the baseline alint mirrors throughout. A
    /// project whose `.yamllint` says otherwise gets what it asks for.
    pub min_spaces_from_content: Option<usize>,
    /// Require a space after the `#` (`#comment` → `# comment`).
    pub require_starting_space: bool,
    /// Leave `#!` on the first line alone.
    pub ignore_shebangs: bool,
}

impl Default for Comments {
    fn default() -> Self {
        Comments {
            min_spaces_from_content: Some(1),
            require_starting_space: true,
            ignore_shebangs: true,
        }
    }
}

/// yamllint's `indentation` rule: how many spaces a level takes, and
/// whether a block sequence under a key is indented. Both default to
/// yamllint's own `consistent`/`true`, which ansible-lint's overlay
/// leaves alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Indentation {
    /// `None` is `consistent`: whatever the first indentation uses.
    pub spaces: Option<usize>,
    pub indent_sequences: IndentSequences,
}

impl Default for Indentation {
    fn default() -> Self {
        Indentation {
            spaces: None,
            indent_sequences: IndentSequences::True,
        }
    }
}

/// yamllint's `indent-sequences`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndentSequences {
    True,
    False,
    Whatever,
    Consistent,
}

/// yamllint's `empty-lines` limits. `max_start`/`max_end` take precedence
/// over `max` for a run of blank lines that touches the top or the bottom
/// of the file, which is why they are separate numbers rather than one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmptyLines {
    pub max: usize,
    pub max_start: usize,
    pub max_end: usize,
}

impl Default for EmptyLines {
    /// yamllint's own defaults, which ansible-lint's overlay leaves alone:
    /// two blank lines in the body, none at either end.
    fn default() -> Self {
        EmptyLines {
            max: 2,
            max_start: 0,
            max_end: 0,
        }
    }
}

impl Default for YamllintConfig {
    fn default() -> Self {
        YamllintConfig {
            document_start: false,
            trailing_spaces: true,
            new_line_at_end_of_file: true,
            line_length: Some(160),
            line_length_allows_long_words: true,
            forbid_implicit_octal: true,
            forbid_explicit_octal: true,
            empty_lines: Some(EmptyLines::default()),
            comments: Some(Comments::default()),
            indentation: Some(Indentation::default()),
            truthy: true,
            ignore: None,
        }
    }
}

impl YamllintConfig {
    /// Whether yamllint's `ignore:` excludes the file at `rel_path`.
    pub fn ignores(&self, rel_path: &str) -> bool {
        self.ignore
            .as_ref()
            .is_some_and(|ignore| ignore.matches(Path::new(rel_path)))
    }
}

/// yamllint's ignore patterns, with the directory they are relative to.
#[derive(Debug, Clone)]
pub struct YamllintIgnore {
    matcher: ignore::gitignore::Gitignore,
    /// The config's directory, absolute, for paths given absolutely.
    root: Option<PathBuf>,
}

impl YamllintIgnore {
    fn matches(&self, path: &Path) -> bool {
        // The matcher only takes paths under its root (it panics on
        // anything else), so an absolute path is made relative to the
        // config's directory first, and one outside it keeps just its
        // components — a slash-free pattern like `vault.yml` still
        // matches it by name, as yamllint's would.
        let relative: PathBuf = if path.has_root() {
            match self
                .root
                .as_deref()
                .and_then(|root| path.strip_prefix(root).ok())
            {
                Some(inside) => inside.to_path_buf(),
                None => path
                    .components()
                    .filter(|part| matches!(part, std::path::Component::Normal(_)))
                    .collect(),
            }
        } else {
            path.components()
                .filter(|part| matches!(part, std::path::Component::Normal(_)))
                .collect()
        };
        !relative.as_os_str().is_empty()
            && self
                .matcher
                .matched_path_or_any_parents(&relative, false)
                .is_ignore()
    }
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

/// Load a project's `.yamllint`, applying only the deltas it specifies on
/// top of ansible-lint's own baseline overlay (see [`YamllintConfig`]).
/// The `extends:` key is not resolved — real-world Ansible `.yamllint`
/// files extend `default` and list a handful of overrides, which is
/// exactly the shape `YamllintConfig::default()` already represents, so
/// only the `rules:` map needs to be read. Rules alint doesn't implement
/// are ignored, the same way unknown `.ansible-lint` keys are.
pub fn load_yamllint(path: &Path) -> Result<YamllintConfig, ConfigError> {
    let text = std::fs::read_to_string(path).map_err(|e| ConfigError::Io(path.to_path_buf(), e))?;
    let parsed =
        parse_str(&text).map_err(|e| ConfigError::Parse(path.to_path_buf(), e.to_string()))?;
    let mut config = YamllintConfig::default();
    let Some(root) = parsed.docs.first() else {
        return Ok(config);
    };

    // `extends:` chains are not resolved in general (see the README's
    // Known limitations), but this one case is worth getting right on
    // its own: yamllint's own bundled `default` preset (and `relaxed`,
    // which itself extends `default`) sets `octal-values: disable`. A
    // project's `.yamllint` inherits that as a plain boolean, and
    // ansible-lint's own config merge (`YamlLintConfig.extend`) gives a
    // non-dict rule value from the project's file priority over
    // whatever ansible-lint's bundled overlay says — so it *replaces*
    // the overlay's `octal-values: {forbid-implicit-octal: true, ...}`
    // outright, rather than leaving it in place. Concretely: almost
    // every real `.yamllint` starts `extends: default`, and unless that
    // project file itself reconfigures `octal-values`, the effective
    // setting is *disabled* — the opposite of what a bare "the overlay
    // wins by default" reading of `.yamllint` would suggest, and the
    // reason alint used to report octal findings a real ansible-lint
    // run does not.
    if matches!(
        root.get("extends").and_then(Node::as_str),
        Some("default") | Some("relaxed")
    ) {
        config.forbid_implicit_octal = false;
        config.forbid_explicit_octal = false;
    }

    config.ignore = yamllint_ignore(root, path);
    let Some(rules) = root.get("rules").and_then(Node::as_map) else {
        return Ok(config);
    };
    for (key, value) in rules {
        match key.as_str() {
            Some("document-start") => apply_toggle(value, &mut config.document_start),
            Some("trailing-spaces") => apply_toggle(value, &mut config.trailing_spaces),
            Some("new-line-at-end-of-file") => {
                apply_toggle(value, &mut config.new_line_at_end_of_file)
            }
            Some("line-length") => apply_line_length(
                value,
                &mut config.line_length,
                &mut config.line_length_allows_long_words,
            ),
            Some("empty-lines") => apply_empty_lines(value, &mut config.empty_lines),
            Some("comments") => apply_comments(value, &mut config.comments),
            Some("indentation") => apply_indentation(value, &mut config.indentation),
            Some("octal-values") => apply_octal_values(
                value,
                &mut config.forbid_implicit_octal,
                &mut config.forbid_explicit_octal,
            ),
            Some("truthy") => apply_toggle(value, &mut config.truthy),
            _ => {}
        }
    }
    Ok(config)
}

/// yamllint's `ignore` (patterns as one multi-line string or a list) or
/// `ignore-from-file` (one file name or a list, each holding patterns),
/// as gitignore patterns. Files are matched relative to the directory the
/// config sits in, which is the project root alint reads it from.
fn yamllint_ignore(root: &Node, config_path: &Path) -> Option<YamllintIgnore> {
    let base = config_path.parent().unwrap_or_else(|| Path::new("."));
    let strings = |node: &Node| -> Vec<String> {
        match &node.value {
            Value::Str(text) => vec![text.clone()],
            Value::Seq(items) => items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect(),
            _ => Vec::new(),
        }
    };
    let texts: Vec<String> = match root.get("ignore") {
        Some(ignore) => strings(ignore),
        None => strings(root.get("ignore-from-file")?)
            .iter()
            .filter_map(|file| std::fs::read_to_string(base.join(file)).ok())
            .collect(),
    };
    let lines: Vec<&str> = texts.iter().flat_map(|text| text.lines()).collect();
    // Patterns are matched against paths relative to `base`; giving the
    // builder an empty root keeps it from stripping anything itself.
    let mut builder = ignore::gitignore::GitignoreBuilder::new("");
    for line in &lines {
        let _ = builder.add_line(None, line);
    }
    Some(YamllintIgnore {
        matcher: builder.build().ok()?,
        root: std::fs::canonicalize(base).ok(),
    })
}

/// Apply a yamllint rule value (`false`/`disable`, `true`/`enable`, or a
/// settings map — which counts as enabled, since alint doesn't model any
/// sub-options for these particular rules) to a plain on/off rule.
fn apply_toggle(value: &Node, flag: &mut bool) {
    match &value.value {
        Value::Bool(b) => *flag = *b,
        Value::Str(s) if s == "disable" => *flag = false,
        Value::Str(s) if s == "enable" => *flag = true,
        Value::Map(_) => *flag = true,
        _ => {}
    }
}

/// `octal-values:` takes either a plain `enable`/`disable`/bool (applied to
/// both sub-checks at once) or a settings map with `forbid-implicit-octal`/
/// `forbid-explicit-octal` keys, each toggled independently.
fn apply_octal_values(value: &Node, implicit: &mut bool, explicit: &mut bool) {
    match &value.value {
        Value::Bool(b) => {
            *implicit = *b;
            *explicit = *b;
        }
        Value::Str(s) if s == "disable" => {
            *implicit = false;
            *explicit = false;
        }
        Value::Str(s) if s == "enable" => {
            *implicit = true;
            *explicit = true;
        }
        Value::Map(entries) => {
            for (key, val) in entries {
                match key.as_str() {
                    Some("forbid-implicit-octal") => apply_toggle(val, implicit),
                    Some("forbid-explicit-octal") => apply_toggle(val, explicit),
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

/// `empty-lines:` takes `enable`/`disable`/a bool, or a settings map with
/// any of `max`, `max-start` and `max-end`. Keys the map leaves out keep
/// the current value, matching yamllint's own partial-override semantics.
fn apply_comments(value: &Node, comments: &mut Option<Comments>) {
    match &value.value {
        Value::Bool(false) => *comments = None,
        Value::Str(s) if s == "disable" => *comments = None,
        Value::Bool(true) => *comments = Some(comments.unwrap_or_default()),
        Value::Str(s) if s == "enable" => *comments = Some(comments.unwrap_or_default()),
        Value::Map(entries) => {
            let mut current = comments.unwrap_or_default();
            for (key, val) in entries {
                match key.as_str() {
                    Some("min-spaces-from-content") => {
                        // yamllint spells "do not check" as -1.
                        current.min_spaces_from_content =
                            val.as_int().and_then(|n| usize::try_from(n).ok());
                    }
                    Some("require-starting-space") => {
                        if let Some(flag) = val.as_bool() {
                            current.require_starting_space = flag;
                        }
                    }
                    Some("ignore-shebangs") => {
                        if let Some(flag) = val.as_bool() {
                            current.ignore_shebangs = flag;
                        }
                    }
                    _ => {}
                }
            }
            *comments = Some(current);
        }
        _ => {}
    }
}

fn apply_indentation(value: &Node, indentation: &mut Option<Indentation>) {
    match &value.value {
        Value::Bool(false) => *indentation = None,
        Value::Str(s) if s == "disable" => *indentation = None,
        Value::Bool(true) => *indentation = Some(indentation.unwrap_or_default()),
        Value::Str(s) if s == "enable" => *indentation = Some(indentation.unwrap_or_default()),
        Value::Map(entries) => {
            let mut current = indentation.unwrap_or_default();
            for (key, val) in entries {
                match (key.as_str(), &val.value) {
                    (Some("spaces"), Value::Int(n)) => current.spaces = usize::try_from(*n).ok(),
                    (Some("spaces"), Value::Str(s)) if s == "consistent" => current.spaces = None,
                    (Some("indent-sequences"), Value::Bool(b)) => {
                        current.indent_sequences = if *b {
                            IndentSequences::True
                        } else {
                            IndentSequences::False
                        };
                    }
                    (Some("indent-sequences"), Value::Str(s)) if s == "whatever" => {
                        current.indent_sequences = IndentSequences::Whatever;
                    }
                    (Some("indent-sequences"), Value::Str(s)) if s == "consistent" => {
                        current.indent_sequences = IndentSequences::Consistent;
                    }
                    _ => {}
                }
            }
            *indentation = Some(current);
        }
        _ => {}
    }
}

fn apply_empty_lines(value: &Node, limits: &mut Option<EmptyLines>) {
    match &value.value {
        Value::Bool(false) => *limits = None,
        Value::Str(s) if s == "disable" => *limits = None,
        Value::Bool(true) => *limits = Some(limits.unwrap_or_default()),
        Value::Str(s) if s == "enable" => *limits = Some(limits.unwrap_or_default()),
        Value::Map(entries) => {
            let mut current = limits.unwrap_or_default();
            for (key, val) in entries {
                let Some(count) = val.as_int().and_then(|n| usize::try_from(n).ok()) else {
                    continue;
                };
                match key.as_str() {
                    Some("max") => current.max = count,
                    Some("max-start") => current.max_start = count,
                    Some("max-end") => current.max_end = count,
                    _ => {}
                }
            }
            *limits = Some(current);
        }
        _ => {}
    }
}

fn apply_line_length(value: &Node, max: &mut Option<usize>, long_words: &mut bool) {
    match &value.value {
        Value::Bool(false) => *max = None,
        Value::Bool(true) => *max = Some(max.unwrap_or(160)),
        Value::Str(s) if s == "disable" => *max = None,
        Value::Str(s) if s == "enable" => *max = Some(max.unwrap_or(160)),
        Value::Map(entries) => {
            let configured_max = entries
                .iter()
                .find(|(k, _)| k.as_str() == Some("max"))
                .and_then(|(_, v)| v.as_int())
                .and_then(|n| usize::try_from(n).ok());
            *max = Some(configured_max.unwrap_or_else(|| max.unwrap_or(160)));
            if let Some(allowed) = entries
                .iter()
                .find(|(k, _)| k.as_str() == Some("allow-non-breakable-words"))
                .and_then(|(_, v)| v.as_bool())
            {
                *long_words = allowed;
            }
        }
        _ => {}
    }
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

    fn load_yamllint_text(text: &str) -> YamllintConfig {
        let path = std::env::temp_dir().join(format!(
            "alint-test-yamllint-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::write(&path, text).unwrap();
        let result = load_yamllint(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        result
    }

    /// `extends: default` inherits yamllint's own `octal-values: disable`
    /// (see `yamllint/conf/default.yaml`), which — per
    /// `YamlLintConfig.extend()` — replaces ansible-lint's overlay
    /// setting outright rather than leaving it in place. Verified
    /// against a real project's `.yamllint` (AWX) that reproduces
    /// exactly this shape.
    #[test]
    fn line_length_reads_allow_non_breakable_words() {
        assert!(
            load_yamllint_text("rules:\n  line-length:\n    max: 120\n")
                .line_length_allows_long_words
        );
        let off = load_yamllint_text(
            "rules:\n  line-length:\n    max: 120\n    allow-non-breakable-words: false\n",
        );
        assert_eq!(off.line_length, Some(120));
        assert!(!off.line_length_allows_long_words);
    }

    #[test]
    fn extends_default_turns_octal_values_off_unless_reconfigured() {
        let config = load_yamllint_text("extends: default\nrules:\n  line-length: disable\n");
        assert!(!config.forbid_implicit_octal);
        assert!(!config.forbid_explicit_octal);

        // `relaxed` itself extends `default`, so the same applies.
        let config = load_yamllint_text("extends: relaxed\n");
        assert!(!config.forbid_implicit_octal);

        // An explicit setting in the project's own file still wins.
        let config = load_yamllint_text(
            "extends: default\nrules:\n  octal-values:\n    forbid-implicit-octal: true\n",
        );
        assert!(config.forbid_implicit_octal);
        assert!(!config.forbid_explicit_octal);

        // Extending anything else is outside what alint models; the
        // ansible-lint baseline (forced on) is left alone.
        let config = load_yamllint_text("rules:\n  line-length: disable\n");
        assert!(config.forbid_implicit_octal);
    }

    #[test]
    fn yamllint_truthy_is_configurable() {
        let config = load_yamllint_text("rules:\n  truthy: disable\n");
        assert!(!config.truthy);

        let config = load_yamllint_text("rules:\n  truthy:\n    level: warning\n");
        assert!(config.truthy);

        // Untouched, truthy stays on — matching yamllint's own default,
        // which ansible-lint's overlay does not change.
        let config = load_yamllint_text("rules:\n  line-length: disable\n");
        assert!(config.truthy);
    }

    #[test]
    fn yamllint_octal_values_bool_toggles_both_subchecks() {
        let config = load_yamllint_text("rules:\n  octal-values: disable\n");
        assert!(!config.forbid_implicit_octal);
        assert!(!config.forbid_explicit_octal);
    }

    #[test]
    fn yamllint_octal_values_map_toggles_independently() {
        let config = load_yamllint_text(
            "rules:\n  octal-values:\n    forbid-implicit-octal: true\n    forbid-explicit-octal: false\n",
        );
        assert!(config.forbid_implicit_octal);
        assert!(!config.forbid_explicit_octal);
    }

    #[test]
    fn yamllint_indentation_is_configurable() {
        let config = load_yamllint_text("rules:\n  line-length: disable\n");
        let defaults = config.indentation.unwrap();
        assert_eq!(defaults.spaces, None);
        assert!(matches!(defaults.indent_sequences, IndentSequences::True));

        let config = load_yamllint_text("rules:\n  indentation: disable\n");
        assert!(config.indentation.is_none());

        let config = load_yamllint_text(
            "rules:\n  indentation:\n    spaces: 4\n    indent-sequences: consistent\n",
        );
        let set = config.indentation.unwrap();
        assert_eq!(set.spaces, Some(4));
        assert!(matches!(set.indent_sequences, IndentSequences::Consistent));
    }
}
