//! A project's `.yamllint`, merged the way ansible-lint merges it.
//!
//! ansible-lint runs yamllint with its own configuration: yamllint's
//! `default` preset with a few changes on top ([`OVERLAY`], from
//! `ansiblelint/data/.yamllint`). A project's `.yamllint` is loaded as
//! yamllint loads any configuration, `extends:` and all, and then laid
//! over that: each rule the project's file ends up listing replaces the
//! overlay's, and a rule it does not list keeps the overlay's settings.
//!
//! Two things follow that are easy to get wrong. A file that starts
//! `extends: default` lists every rule, so it replaces the whole overlay:
//! it gets yamllint's own `document-start` and `braces`, not
//! ansible-lint's. And a rule a file sets without extending anything gets
//! yamllint's defaults for the options it leaves out, not the overlay's:
//! `line-length: {allow-non-breakable-words: false}` means 80 columns.
//!
//! So this module does what yamllint does, step for step — `parse`,
//! `extend`, `validate` — on rule settings held as yamllint holds them,
//! and only then reads them into a [`YamllintConfig`].

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::ConfigError;
use crate::yaml::{parse_str, Node, Value};

/// yamllint's `conf/default.yaml`.
const DEFAULT_PRESET: &str = "\
rules:
  anchors: enable
  braces: enable
  brackets: enable
  colons: enable
  commas: enable
  comments:
    level: warning
  comments-indentation:
    level: warning
  document-end: disable
  document-start:
    level: warning
  empty-lines: enable
  empty-values: disable
  float-values: disable
  hyphens: enable
  indentation: enable
  key-duplicates: enable
  key-ordering: disable
  line-length: enable
  new-line-at-end-of-file: enable
  new-lines: enable
  octal-values: disable
  quoted-strings: disable
  trailing-spaces: enable
  truthy:
    level: warning
";

/// yamllint's `conf/relaxed.yaml`.
const RELAXED_PRESET: &str = "\
extends: default
rules:
  braces:
    level: warning
    max-spaces-inside: 1
  brackets:
    level: warning
    max-spaces-inside: 1
  colons:
    level: warning
  commas:
    level: warning
  comments: disable
  comments-indentation: disable
  document-start: disable
  empty-lines:
    level: warning
  hyphens:
    level: warning
  indentation:
    level: warning
    indent-sequences: consistent
  line-length:
    level: warning
    allow-non-breakable-inline-mappings: true
  truthy: disable
";

/// ansible-lint's own configuration (`ansiblelint/data/.yamllint`; 6.x
/// had the same rules inline).
const OVERLAY: &str = "\
extends: default
rules:
  comments:
    min-spaces-from-content: 1
  comments-indentation: false
  document-start: disable
  line-length:
    max: 160
  braces:
    min-spaces-inside: 0
    max-spaces-inside: 1
  octal-values:
    forbid-implicit-octal: true
    forbid-explicit-octal: true
";

/// What alint's `yaml[*]` checks need of the effective yamllint
/// configuration. A rule that is off is `None` (or `false`).
#[derive(Debug, Clone)]
pub struct YamllintConfig {
    pub anchors: Option<Anchors>,
    pub braces: Option<FlowSpacing>,
    pub brackets: Option<FlowSpacing>,
    pub colons: Option<Colons>,
    pub commas: Option<Commas>,
    pub comments: Option<Comments>,
    pub comments_indentation: bool,
    /// `Some(present)`.
    pub document_end: Option<bool>,
    /// `Some(present)`.
    pub document_start: Option<bool>,
    pub empty_lines: Option<EmptyLines>,
    pub empty_values: Option<EmptyValues>,
    pub float_values: Option<FloatValues>,
    /// `hyphens`' `max-spaces-after`.
    pub hyphens: Option<i64>,
    pub indentation: Option<Indentation>,
    /// `Some(forbid-duplicated-merge-keys)`.
    pub key_duplicates: Option<bool>,
    /// `Some(ignored-keys)`.
    pub key_ordering: Option<Vec<String>>,
    /// The longest line allowed; `None` when the rule is off.
    pub line_length: Option<usize>,
    /// `allow-non-breakable-words`: a line that is one word (a URL, say)
    /// after its indentation and a leading `- ` or `# ` may be as long as
    /// it is.
    pub line_length_allows_long_words: bool,
    /// `allow-non-breakable-inline-mappings`: the same for `key: word`.
    pub line_length_allows_inline_mappings: bool,
    pub new_line_at_end_of_file: bool,
    pub new_lines: Option<NewLines>,
    pub forbid_implicit_octal: bool,
    pub forbid_explicit_octal: bool,
    pub quoted_strings: Option<QuotedStrings>,
    pub trailing_spaces: bool,
    pub truthy: Option<Truthy>,
    /// yamllint's own `ignore:`/`ignore-from-file:` — files yamllint
    /// does not check at all, so no `yaml[*]` finding is reported for
    /// them (ansible-lint runs yamllint, which honors this).
    pub ignore: Option<YamllintIgnore>,
    /// A rule's own `ignore:`: files that rule does not check.
    pub rule_ignores: Vec<(String, YamllintIgnore)>,
}

impl Default for YamllintConfig {
    /// ansible-lint's configuration, for a project without a `.yamllint`.
    fn default() -> Self {
        let overlay = load_text(OVERLAY, None, 0).expect("the overlay is valid");
        typed(overlay)
    }
}

impl YamllintConfig {
    /// Whether yamllint's `ignore:` excludes the file at `rel_path`.
    pub fn ignores(&self, rel_path: &str) -> bool {
        self.ignore
            .as_ref()
            .is_some_and(|ignore| ignore.matches(Path::new(rel_path)))
    }

    /// Whether the rule's own `ignore:` excludes the file at `rel_path`.
    pub fn rule_ignores(&self, rule: &str, rel_path: &str) -> bool {
        self.rule_ignores
            .iter()
            .any(|(id, ignore)| id == rule && ignore.matches(Path::new(rel_path)))
    }
}

/// yamllint's `anchors`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Anchors {
    pub forbid_undeclared_aliases: bool,
    pub forbid_duplicated_anchors: bool,
    pub forbid_unused_anchors: bool,
}

/// yamllint's `braces` and `brackets`. `-1` turns a limit off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlowSpacing {
    pub forbid: Forbid,
    pub min_spaces_inside: i64,
    pub max_spaces_inside: i64,
    pub min_spaces_inside_empty: i64,
    pub max_spaces_inside_empty: i64,
}

/// `forbid:` of `braces` and `brackets`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Forbid {
    No,
    Yes,
    NonEmpty,
}

/// yamllint's `colons`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Colons {
    pub max_spaces_before: i64,
    pub max_spaces_after: i64,
}

/// yamllint's `commas`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Commas {
    pub max_spaces_before: i64,
    pub min_spaces_after: i64,
    pub max_spaces_after: i64,
}

/// yamllint's `comments` rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Comments {
    /// Spaces required between code and a comment that follows it on the
    /// same line. `None` is yamllint's `-1`: do not check.
    pub min_spaces_from_content: Option<usize>,
    /// Require a space after the `#` (`#comment` → `# comment`).
    pub require_starting_space: bool,
    /// Leave `#!` on the first line alone.
    pub ignore_shebangs: bool,
}

impl Default for Comments {
    /// What ansible-lint runs with: one space from content, not two.
    fn default() -> Self {
        Comments {
            min_spaces_from_content: Some(1),
            require_starting_space: true,
            ignore_shebangs: true,
        }
    }
}

/// yamllint's `empty-values`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmptyValues {
    pub forbid_in_block_mappings: bool,
    pub forbid_in_flow_mappings: bool,
    pub forbid_in_block_sequences: bool,
}

/// yamllint's `float-values`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FloatValues {
    pub require_numeral_before_decimal: bool,
    pub forbid_scientific_notation: bool,
    pub forbid_nan: bool,
    pub forbid_inf: bool,
}

/// yamllint's `indentation` rule: how many spaces a level takes, and
/// whether a block sequence under a key is indented.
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
    fn default() -> Self {
        EmptyLines {
            max: 2,
            max_start: 0,
            max_end: 0,
        }
    }
}

/// yamllint's `new-lines` `type`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewLines {
    Unix,
    Dos,
    Platform,
}

/// yamllint's `quoted-strings`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuotedStrings {
    /// `any`, `single`, `double` or `consistent`.
    pub quote_type: String,
    pub required: Required,
    pub extra_required: Vec<String>,
    pub extra_allowed: Vec<String>,
    pub allow_quoted_quotes: bool,
    pub check_keys: bool,
}

/// `required:` of `quoted-strings`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Required {
    Yes,
    No,
    OnlyWhenNeeded,
}

/// yamllint's `truthy`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Truthy {
    pub allowed_values: Vec<String>,
    pub check_keys: bool,
}

/// yamllint's ignore patterns, with the directory they are relative to.
#[derive(Debug, Clone)]
pub struct YamllintIgnore {
    matcher: ignore::gitignore::Gitignore,
    /// The config's directory, absolute, as given and resolved.
    root: Option<PathBuf>,
    canonical_root: Option<PathBuf>,
}

impl YamllintIgnore {
    fn matches(&self, path: &Path) -> bool {
        // Patterns are relative to the config's directory (yamllint takes
        // them relative to where it runs, which is the same directory
        // when it runs from the project's root). The matcher only takes
        // paths under its root (it panics on anything else), so a path is
        // made relative to the config's directory first, and one outside
        // it keeps just its components — a slash-free pattern like
        // `vault.yml` still matches it by name, as yamllint's would.
        let absolute = if path.has_root() {
            path.to_path_buf()
        } else {
            std::env::current_dir()
                .map(|cwd| cwd.join(path))
                .unwrap_or_else(|_| path.to_path_buf())
        };
        let inside = self
            .root
            .as_deref()
            .and_then(|root| absolute.strip_prefix(root).ok())
            .or_else(|| {
                self.canonical_root
                    .as_deref()
                    .and_then(|root| absolute.strip_prefix(root).ok())
            });
        let relative: PathBuf = inside
            .unwrap_or(path)
            .components()
            .filter(|part| matches!(part, std::path::Component::Normal(_)))
            .collect();
        !relative.as_os_str().is_empty()
            && self
                .matcher
                .matched_path_or_any_parents(&relative, false)
                .is_ignore()
    }
}

/// Load a project's `.yamllint` and lay it over ansible-lint's own
/// configuration, as ansible-lint does.
pub fn load_yamllint(path: &Path) -> Result<YamllintConfig, ConfigError> {
    let text = std::fs::read_to_string(path).map_err(|e| ConfigError::Io(path.to_path_buf(), e))?;
    let project =
        load_text(&text, Some(path), 0).map_err(|e| ConfigError::Parse(path.to_path_buf(), e))?;
    let overlay = load_text(OVERLAY, None, 0).expect("the overlay is valid");
    Ok(typed(extend(project, overlay)))
}

/// An option's value, as yamllint holds it.
#[derive(Debug, Clone)]
enum Opt {
    Bool(bool),
    Int(i64),
    Str(String),
    List(Vec<String>),
    Ignore(YamllintIgnore),
    Other,
}

/// A rule's settings; `None` when it is disabled.
type RuleConf = Option<BTreeMap<String, Opt>>;

/// One loaded configuration file.
struct Loaded {
    rules: BTreeMap<String, RuleConf>,
    ignore: Option<YamllintIgnore>,
}

/// yamllint's `YamlLintConfig(content)`: parse (resolving `extends:`),
/// then validate, which fills in each listed rule's defaults.
fn load_text(text: &str, path: Option<&Path>, depth: usize) -> Result<Loaded, String> {
    let parsed = parse_str(text).map_err(|e| e.to_string())?;
    let root = parsed
        .docs
        .first()
        .filter(|root| root.as_map().is_some())
        .ok_or("invalid config: not a mapping")?;
    let base = path
        .and_then(Path::parent)
        .unwrap_or_else(|| Path::new("."));
    let mut rules: BTreeMap<String, RuleConf> = BTreeMap::new();
    if let Some(entries) = root.get("rules").and_then(Node::as_map) {
        for (key, value) in entries {
            let Some(id) = key.as_str() else { continue };
            let conf = match &value.value {
                Value::Str(s) if s == "enable" => Some(BTreeMap::new()),
                Value::Str(s) if s == "disable" => None,
                Value::Bool(false) => None,
                // yamllint rejects anything else that is not a mapping.
                Value::Bool(true) => Some(BTreeMap::new()),
                Value::Map(options) => Some(
                    options
                        .iter()
                        .filter_map(|(k, v)| Some((k.as_str()?.to_string(), option(k, v, base))))
                        .collect(),
                ),
                _ => continue,
            };
            rules.insert(id.to_string(), conf);
        }
    }
    let mut loaded = Loaded {
        rules,
        ignore: None,
    };
    if let Some(name) = root.get("extends").and_then(Node::as_str) {
        if depth > 8 {
            return Err("invalid config: extends nests too deeply".into());
        }
        let parent = match name {
            "default" => load_text(DEFAULT_PRESET, None, depth + 1)?,
            "relaxed" => load_text(RELAXED_PRESET, None, depth + 1)?,
            file => {
                let file = base.join(file);
                let text = std::fs::read_to_string(&file)
                    .map_err(|e| format!("cannot read {}: {e}", file.display()))?;
                load_text(&text, Some(&file), depth + 1)?
            }
        };
        loaded = extend(loaded, parent);
    }
    if let Some(path) = path {
        if let Some(ignore) = yamllint_ignore(root, path) {
            loaded.ignore = Some(ignore);
        }
    }
    for (id, conf) in &mut loaded.rules {
        if let Some(options) = conf {
            for (key, value) in defaults(id) {
                options.entry(key.to_string()).or_insert(value);
            }
        }
    }
    Ok(loaded)
}

/// yamllint's `extend`: `child`'s rules over `parent`'s. A rule `child`
/// configures keeps the options of `parent`'s it does not set, unless
/// `parent` has the rule off.
fn extend(child: Loaded, mut parent: Loaded) -> Loaded {
    for (id, conf) in child.rules {
        match (conf, parent.rules.get_mut(&id)) {
            (Some(options), Some(Some(base))) => base.extend(options),
            (conf, _) => {
                parent.rules.insert(id, conf);
            }
        }
    }
    Loaded {
        rules: parent.rules,
        ignore: parent.ignore.or(child.ignore),
    }
}

/// One option's value; a rule's own `ignore:` becomes its patterns.
fn option(key: &Node, value: &Node, base: &Path) -> Opt {
    let strings = |node: &Node| -> Vec<String> {
        match &node.value {
            Value::Str(text) => vec![text.clone()],
            Value::Seq(items) => items
                .iter()
                .filter_map(|item| match &item.value {
                    Value::Str(s) => Some(s.clone()),
                    // yamllint wants these quoted; be lenient.
                    Value::Bool(b) => Some(b.to_string()),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        }
    };
    match key.as_str() {
        Some("ignore") => {
            return ignore_patterns(&strings(value).join("\n"), base)
                .map_or(Opt::Other, Opt::Ignore)
        }
        Some("ignore-from-file") => {
            let text: Vec<String> = strings(value)
                .iter()
                .filter_map(|file| std::fs::read_to_string(base.join(file)).ok())
                .collect();
            return ignore_patterns(&text.join("\n"), base).map_or(Opt::Other, Opt::Ignore);
        }
        _ => {}
    }
    match &value.value {
        Value::Bool(b) => Opt::Bool(*b),
        Value::Int(n) => Opt::Int(*n),
        Value::Str(s) => Opt::Str(s.clone()),
        Value::Seq(_) => Opt::List(strings(value)),
        _ => Opt::Other,
    }
}

/// Each rule's `DEFAULT`, which yamllint fills in for the options a
/// configuration leaves out.
fn defaults(rule: &str) -> Vec<(&'static str, Opt)> {
    let list = |items: &[&str]| Opt::List(items.iter().map(|s| s.to_string()).collect());
    match rule {
        "anchors" => vec![
            ("forbid-undeclared-aliases", Opt::Bool(true)),
            ("forbid-duplicated-anchors", Opt::Bool(false)),
            ("forbid-unused-anchors", Opt::Bool(false)),
        ],
        "braces" | "brackets" => vec![
            ("forbid", Opt::Bool(false)),
            ("min-spaces-inside", Opt::Int(0)),
            ("max-spaces-inside", Opt::Int(0)),
            ("min-spaces-inside-empty", Opt::Int(-1)),
            ("max-spaces-inside-empty", Opt::Int(-1)),
        ],
        "colons" => vec![
            ("max-spaces-before", Opt::Int(0)),
            ("max-spaces-after", Opt::Int(1)),
        ],
        "commas" => vec![
            ("max-spaces-before", Opt::Int(0)),
            ("min-spaces-after", Opt::Int(1)),
            ("max-spaces-after", Opt::Int(1)),
        ],
        "comments" => vec![
            ("require-starting-space", Opt::Bool(true)),
            ("ignore-shebangs", Opt::Bool(true)),
            ("min-spaces-from-content", Opt::Int(2)),
        ],
        "document-end" | "document-start" => vec![("present", Opt::Bool(true))],
        "empty-lines" => vec![
            ("max", Opt::Int(2)),
            ("max-start", Opt::Int(0)),
            ("max-end", Opt::Int(0)),
        ],
        "empty-values" => vec![
            ("forbid-in-block-mappings", Opt::Bool(true)),
            ("forbid-in-flow-mappings", Opt::Bool(true)),
            ("forbid-in-block-sequences", Opt::Bool(true)),
        ],
        "float-values" => vec![
            ("require-numeral-before-decimal", Opt::Bool(false)),
            ("forbid-scientific-notation", Opt::Bool(false)),
            ("forbid-nan", Opt::Bool(false)),
            ("forbid-inf", Opt::Bool(false)),
        ],
        "hyphens" => vec![("max-spaces-after", Opt::Int(1))],
        "indentation" => vec![
            ("spaces", Opt::Str("consistent".into())),
            ("indent-sequences", Opt::Bool(true)),
            ("check-multi-line-strings", Opt::Bool(false)),
        ],
        "key-duplicates" => vec![("forbid-duplicated-merge-keys", Opt::Bool(false))],
        "key-ordering" => vec![("ignored-keys", list(&[]))],
        "line-length" => vec![
            ("max", Opt::Int(80)),
            ("allow-non-breakable-words", Opt::Bool(true)),
            ("allow-non-breakable-inline-mappings", Opt::Bool(false)),
        ],
        "new-lines" => vec![("type", Opt::Str("unix".into()))],
        "octal-values" => vec![
            ("forbid-implicit-octal", Opt::Bool(true)),
            ("forbid-explicit-octal", Opt::Bool(true)),
        ],
        "quoted-strings" => vec![
            ("quote-type", Opt::Str("any".into())),
            ("required", Opt::Bool(true)),
            ("extra-required", list(&[])),
            ("extra-allowed", list(&[])),
            ("allow-quoted-quotes", Opt::Bool(false)),
            ("check-keys", Opt::Bool(false)),
        ],
        "truthy" => vec![
            ("allowed-values", list(&["true", "false"])),
            ("check-keys", Opt::Bool(true)),
        ],
        _ => Vec::new(),
    }
}

/// Read the merged settings.
fn typed(loaded: Loaded) -> YamllintConfig {
    let rules = &loaded.rules;
    let on = |id: &str| rules.get(id).and_then(Option::as_ref);
    let get = |id: &str, key: &str| on(id).and_then(|options| options.get(key)).cloned();
    let int = |id: &str, key: &str| match get(id, key) {
        Some(Opt::Int(n)) => n,
        _ => match defaults(id).into_iter().find(|(k, _)| *k == key) {
            Some((_, Opt::Int(n))) => n,
            _ => 0,
        },
    };
    let flag = |id: &str, key: &str| match get(id, key) {
        Some(Opt::Bool(b)) => b,
        _ => matches!(
            defaults(id).into_iter().find(|(k, _)| *k == key),
            Some((_, Opt::Bool(true)))
        ),
    };
    let strings = |id: &str, key: &str| match get(id, key) {
        Some(Opt::List(items)) => items,
        _ => Vec::new(),
    };
    let text = |id: &str, key: &str| match get(id, key) {
        Some(Opt::Str(s)) => Some(s),
        _ => None,
    };
    let spacing = |id: &str| {
        on(id).map(|_| FlowSpacing {
            forbid: match get(id, "forbid") {
                Some(Opt::Bool(true)) => Forbid::Yes,
                Some(Opt::Str(s)) if s == "non-empty" => Forbid::NonEmpty,
                _ => Forbid::No,
            },
            min_spaces_inside: int(id, "min-spaces-inside"),
            max_spaces_inside: int(id, "max-spaces-inside"),
            min_spaces_inside_empty: int(id, "min-spaces-inside-empty"),
            max_spaces_inside_empty: int(id, "max-spaces-inside-empty"),
        })
    };
    let usize_of = |n: i64| usize::try_from(n).ok();
    YamllintConfig {
        anchors: on("anchors").map(|_| Anchors {
            forbid_undeclared_aliases: flag("anchors", "forbid-undeclared-aliases"),
            forbid_duplicated_anchors: flag("anchors", "forbid-duplicated-anchors"),
            forbid_unused_anchors: flag("anchors", "forbid-unused-anchors"),
        }),
        braces: spacing("braces"),
        brackets: spacing("brackets"),
        colons: on("colons").map(|_| Colons {
            max_spaces_before: int("colons", "max-spaces-before"),
            max_spaces_after: int("colons", "max-spaces-after"),
        }),
        commas: on("commas").map(|_| Commas {
            max_spaces_before: int("commas", "max-spaces-before"),
            min_spaces_after: int("commas", "min-spaces-after"),
            max_spaces_after: int("commas", "max-spaces-after"),
        }),
        comments: on("comments").map(|_| Comments {
            min_spaces_from_content: usize_of(int("comments", "min-spaces-from-content")),
            require_starting_space: flag("comments", "require-starting-space"),
            ignore_shebangs: flag("comments", "ignore-shebangs"),
        }),
        comments_indentation: on("comments-indentation").is_some(),
        document_end: on("document-end").map(|_| flag("document-end", "present")),
        document_start: on("document-start").map(|_| flag("document-start", "present")),
        empty_lines: on("empty-lines").map(|_| EmptyLines {
            max: usize_of(int("empty-lines", "max")).unwrap_or(0),
            max_start: usize_of(int("empty-lines", "max-start")).unwrap_or(0),
            max_end: usize_of(int("empty-lines", "max-end")).unwrap_or(0),
        }),
        empty_values: on("empty-values").map(|_| EmptyValues {
            forbid_in_block_mappings: flag("empty-values", "forbid-in-block-mappings"),
            forbid_in_flow_mappings: flag("empty-values", "forbid-in-flow-mappings"),
            forbid_in_block_sequences: flag("empty-values", "forbid-in-block-sequences"),
        }),
        float_values: on("float-values").map(|_| FloatValues {
            require_numeral_before_decimal: flag("float-values", "require-numeral-before-decimal"),
            forbid_scientific_notation: flag("float-values", "forbid-scientific-notation"),
            forbid_nan: flag("float-values", "forbid-nan"),
            forbid_inf: flag("float-values", "forbid-inf"),
        }),
        hyphens: on("hyphens").map(|_| int("hyphens", "max-spaces-after")),
        indentation: on("indentation").map(|_| Indentation {
            spaces: match get("indentation", "spaces") {
                Some(Opt::Int(n)) => usize_of(n),
                _ => None,
            },
            indent_sequences: match get("indentation", "indent-sequences") {
                Some(Opt::Bool(false)) => IndentSequences::False,
                Some(Opt::Str(s)) if s == "whatever" => IndentSequences::Whatever,
                Some(Opt::Str(s)) if s == "consistent" => IndentSequences::Consistent,
                _ => IndentSequences::True,
            },
        }),
        key_duplicates: on("key-duplicates")
            .map(|_| flag("key-duplicates", "forbid-duplicated-merge-keys")),
        key_ordering: on("key-ordering").map(|_| strings("key-ordering", "ignored-keys")),
        line_length: on("line-length").and_then(|_| usize_of(int("line-length", "max"))),
        line_length_allows_long_words: flag("line-length", "allow-non-breakable-words"),
        line_length_allows_inline_mappings: flag(
            "line-length",
            "allow-non-breakable-inline-mappings",
        ),
        new_line_at_end_of_file: on("new-line-at-end-of-file").is_some(),
        new_lines: on("new-lines").map(|_| match text("new-lines", "type").as_deref() {
            Some("dos") => NewLines::Dos,
            Some("platform") => NewLines::Platform,
            _ => NewLines::Unix,
        }),
        forbid_implicit_octal: on("octal-values").is_some()
            && flag("octal-values", "forbid-implicit-octal"),
        forbid_explicit_octal: on("octal-values").is_some()
            && flag("octal-values", "forbid-explicit-octal"),
        quoted_strings: on("quoted-strings").map(|_| QuotedStrings {
            quote_type: text("quoted-strings", "quote-type").unwrap_or_else(|| "any".into()),
            required: match get("quoted-strings", "required") {
                Some(Opt::Bool(false)) => Required::No,
                Some(Opt::Str(s)) if s == "only-when-needed" => Required::OnlyWhenNeeded,
                _ => Required::Yes,
            },
            extra_required: strings("quoted-strings", "extra-required"),
            extra_allowed: strings("quoted-strings", "extra-allowed"),
            allow_quoted_quotes: flag("quoted-strings", "allow-quoted-quotes"),
            check_keys: flag("quoted-strings", "check-keys"),
        }),
        trailing_spaces: on("trailing-spaces").is_some(),
        truthy: on("truthy").map(|_| Truthy {
            allowed_values: match get("truthy", "allowed-values") {
                Some(Opt::List(items)) => items,
                _ => vec!["true".into(), "false".into()],
            },
            check_keys: flag("truthy", "check-keys"),
        }),
        rule_ignores: rules
            .iter()
            .filter_map(|(id, conf)| match conf.as_ref()?.get("ignore")? {
                Opt::Ignore(ignore) => Some((id.clone(), ignore.clone())),
                _ => None,
            })
            .collect(),
        ignore: loaded.ignore,
    }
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
    ignore_patterns(&texts.join("\n"), base)
}

fn ignore_patterns(text: &str, base: &Path) -> Option<YamllintIgnore> {
    // Patterns are matched against paths relative to `base`; giving the
    // builder an empty root keeps it from stripping anything itself.
    let mut builder = ignore::gitignore::GitignoreBuilder::new("");
    for line in text.lines() {
        let _ = builder.add_line(None, line);
    }
    Some(YamllintIgnore {
        matcher: builder.build().ok()?,
        root: std::env::current_dir().ok().map(|cwd| cwd.join(base)),
        canonical_root: std::fs::canonicalize(base).ok(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load_yamllint_text(text: &str) -> YamllintConfig {
        let project = load_text(text, None, 0).unwrap();
        let overlay = load_text(OVERLAY, None, 0).unwrap();
        typed(extend(project, overlay))
    }

    #[test]
    fn without_a_yamllint_file_ansible_lints_settings_apply() {
        let config = YamllintConfig::default();
        assert_eq!(config.document_start, None);
        assert_eq!(config.line_length, Some(160));
        assert_eq!(config.braces.unwrap().max_spaces_inside, 1);
        assert_eq!(config.comments.unwrap().min_spaces_from_content, Some(1));
        assert!(!config.comments_indentation);
        assert!(config.forbid_implicit_octal && config.forbid_explicit_octal);
        assert_eq!(config.brackets.unwrap().max_spaces_inside, 0);
        assert_eq!(config.truthy.unwrap().allowed_values, ["true", "false"]);
        assert_eq!(config.document_end, None);
        assert!(config.quoted_strings.is_none());
    }

    /// `extends: default` lists every rule, so none of ansible-lint's
    /// settings survive: verified with ansible-lint itself.
    #[test]
    fn extends_default_replaces_the_whole_overlay() {
        let config = load_yamllint_text("extends: default\nrules:\n  line-length: disable\n");
        assert_eq!(config.document_start, Some(true));
        assert_eq!(config.braces.unwrap().max_spaces_inside, 0);
        assert_eq!(config.comments.unwrap().min_spaces_from_content, Some(2));
        assert!(config.comments_indentation);
        assert!(!config.forbid_implicit_octal && !config.forbid_explicit_octal);
        assert_eq!(config.line_length, None);

        let relaxed = load_yamllint_text("extends: relaxed\n");
        assert_eq!(relaxed.document_start, None);
        assert!(relaxed.truthy.is_none() && relaxed.comments.is_none());
        assert_eq!(relaxed.brackets.unwrap().max_spaces_inside, 1);
        assert!(relaxed.line_length_allows_inline_mappings);
        assert_eq!(
            relaxed.indentation.unwrap().indent_sequences,
            IndentSequences::Consistent
        );

        // Options a file sets on top of a preset keep the preset's others.
        let config = load_yamllint_text(
            "extends: default\nrules:\n  octal-values:\n    forbid-implicit-octal: true\n  braces:\n    max-spaces-inside: 1\n",
        );
        assert!(config.forbid_implicit_octal);
        // yamllint's DEFAULT for forbid-explicit-octal is true too.
        assert!(config.forbid_explicit_octal);
        assert_eq!(config.braces.unwrap().max_spaces_inside, 1);
    }

    /// Without `extends:`, a rule the file sets gets yamllint's defaults
    /// for what it leaves out, and every other rule keeps the overlay's.
    #[test]
    fn a_rule_set_without_extends_starts_from_yamllints_defaults() {
        let config =
            load_yamllint_text("rules:\n  line-length:\n    allow-non-breakable-words: false\n");
        assert_eq!(config.line_length, Some(80));
        assert!(!config.line_length_allows_long_words);
        assert_eq!(config.document_start, None);
        assert_eq!(config.braces.unwrap().max_spaces_inside, 1);

        let config = load_yamllint_text("rules:\n  comments: enable\n");
        assert_eq!(config.comments.unwrap().min_spaces_from_content, Some(2));

        let config = load_yamllint_text(
            "rules:\n  truthy:\n    allowed-values: ['yes', 'no']\n    check-keys: false\n",
        );
        let truthy = config.truthy.unwrap();
        assert_eq!(truthy.allowed_values, ["yes", "no"]);
        assert!(!truthy.check_keys);
    }

    #[test]
    fn rules_switch_on_and_off() {
        let config = load_yamllint_text("rules:\n  truthy: disable\n  octal-values: disable\n  indentation: disable\n  document-end: enable\n  key-ordering: enable\n");
        assert!(config.truthy.is_none());
        assert!(!config.forbid_implicit_octal && !config.forbid_explicit_octal);
        assert!(config.indentation.is_none());
        assert_eq!(config.document_end, Some(true));
        assert_eq!(config.key_ordering, Some(Vec::new()));

        let config = load_yamllint_text(
            "rules:\n  octal-values:\n    forbid-implicit-octal: true\n    forbid-explicit-octal: false\n",
        );
        assert!(config.forbid_implicit_octal && !config.forbid_explicit_octal);

        let config = load_yamllint_text(
            "rules:\n  indentation:\n    spaces: 4\n    indent-sequences: consistent\n",
        );
        let set = config.indentation.unwrap();
        assert_eq!(set.spaces, Some(4));
        assert_eq!(set.indent_sequences, IndentSequences::Consistent);
    }

    #[test]
    fn a_rule_can_ignore_files() {
        let config =
            load_yamllint_text("rules:\n  line-length:\n    ignore: |\n      generated/\n");
        assert!(config.rule_ignores("line-length", "generated/x.yml"));
        assert!(!config.rule_ignores("line-length", "site.yml"));
        assert!(!config.rule_ignores("truthy", "generated/x.yml"));
    }
}
