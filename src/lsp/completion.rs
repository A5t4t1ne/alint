//! Completion.
//!
//! # Why this is a text scan, not an AST walk
//!
//! Completion fires mid-keystroke, when the buffer overwhelmingly does
//! *not* parse: a half-typed `ansible.bu` with no `:` yet is not valid
//! YAML, and neither is a key with no value. So the context detector
//! ("am I at a task key? inside a module's arguments?") works from
//! indentation and the text of surrounding lines, in the same hand-rolled
//! style as the other text-level checks. The parse tree is used only
//! where it is actually available — completing a *value*, where the
//! document usually is still valid.
//!
//! When the context is not recognized, nothing is offered. A wrong
//! suggestion is worse than none.
//!
//! # Why completions are fully qualified
//!
//! Module names are offered as `ansible.builtin.apt`, never bare `apt`,
//! so accepting one never produces a finding from alint's own
//! `fqcn[action-core]` rule. The linter and the completer agree by
//! construction.
//!
//! # The replace range
//!
//! Every item carries an explicit replace range starting at
//! [`Completions::replace_from`], because clients derive their own
//! range from word boundaries and `.` is not one. Without this, accepting
//! `ansible.builtin.apt` after typing `ansible.bu` yields
//! `ansible.ansible.builtin.apt` — the client replaces only the `bu`.
//! For the same reason the candidate list is filtered here rather than
//! left to the client, whose idea of the typed prefix is also just `bu`.

use std::collections::HashSet;

use crate::ansible::argspecs::{ArgType, ModuleSpec, Param};
use crate::ansible::collections::Collections;
use crate::ansible::keywords::{is_builtin_module, BUILTIN_MODULES, TASK_KEYWORDS};
use crate::ansible::{classify, role_of, tasks, FileKind, LintFile, Workspace};
use crate::config::YamllintConfig;
use crate::noqa;
use crate::rules::REGISTRY;
use crate::yaml::parse_str;

/// LSP `CompletionItemKind` values, named at the use site.
mod kind {
    pub const FIELD: u32 = 5;
    pub const MODULE: u32 = 9;
    pub const VALUE: u32 = 12;
    pub const KEYWORD: u32 = 14;
    pub const ENUM_MEMBER: u32 = 20;
    pub const EVENT: u32 = 23;
}

pub struct Item {
    pub label: String,
    pub kind: u32,
    /// Right-hand grey text: a parameter's type, a module's role.
    pub detail: Option<String>,
    pub documentation: Option<String>,
    /// Groups items in the menu; lower sorts first.
    pub group: u8,
    /// Whether the typed text matched at the start of the label rather
    /// than in the middle. Substring matches are kept — they are how you
    /// find `update_cache` by typing `cache` — but must never outrank an
    /// exact prefix, or typing `st` buries `state:` under
    /// `auto_install_module_deps:`.
    pub prefix_match: bool,
}

pub struct Completions {
    /// Character column where the token under the cursor begins. Every
    /// item replaces from here to the cursor.
    pub replace_from: u32,
    pub items: Vec<Item>,
}

/// Sections whose entries are tasks, so a key inside one completes as a
/// task key rather than as a module argument.
const TASK_SECTIONS: &[&str] = &[
    "tasks",
    "pre_tasks",
    "post_tasks",
    "handlers",
    "block",
    "rescue",
    "always",
];

/// Compute completions for a cursor at `line` (0-based) / `column`
/// (0-based character offset).
///
/// `collections` supplies module argument specs (from the installed
/// ansible-core); without it, module arguments are simply not offered.
pub fn complete(
    rel_path: &str,
    content: &str,
    line: u32,
    column: u32,
    collections: Option<&Collections>,
) -> Option<Completions> {
    // Vars, metadata and requirements files hold no tasks; offering task
    // vocabulary there would be noise.
    if matches!(
        classify(rel_path, None),
        FileKind::Vars
            | FileKind::Meta
            | FileKind::MetaRuntime
            | FileKind::Galaxy
            | FileKind::Requirements
    ) {
        return None;
    }

    let lines: Vec<&str> = content
        .split('\n')
        .map(|l| l.trim_end_matches('\r'))
        .collect();
    let current = *lines.get(line as usize)?;
    let chars: Vec<char> = current.chars().collect();
    let cursor = (column as usize).min(chars.len());
    let prefix: String = chars[..cursor].iter().collect();

    let replace_from = token_start(&chars, cursor);
    let typed: String = chars[replace_from..cursor].iter().collect();

    let items = match context(&lines, line as usize, &prefix, collections)? {
        Context::TaskKey => task_key_items(&lines, line as usize),
        Context::ModuleArg(spec) => module_arg_items(spec, &lines, line as usize),
        Context::ParamValue(param) => choice_items(param),
        Context::Notify => handler_items(rel_path, content),
        Context::NoqaRule => rule_items(),
    };

    // Filtered here, not by the client: the client's notion of the typed
    // word stops at the last `.`, so it would discard every FQCN.
    let typed_lower = typed.to_ascii_lowercase();
    let items: Vec<Item> = items
        .into_iter()
        .filter_map(|mut item| {
            let label = item.label.to_ascii_lowercase();
            if !label.contains(&typed_lower) {
                return None;
            }
            // FQCNs are matched on their last segment too, so typing
            // `apt` ranks `ansible.builtin.apt:` as a prefix hit rather
            // than burying it among everything containing "apt".
            item.prefix_match = label.starts_with(&typed_lower)
                || label
                    .rsplit('.')
                    .next()
                    .is_some_and(|last| last.starts_with(&typed_lower));
            Some(item)
        })
        .collect();
    if items.is_empty() {
        return None;
    }
    Some(Completions {
        replace_from: replace_from as u32,
        items,
    })
}

/// Where the token under the cursor starts. `.` counts as part of the
/// token so a partly typed FQCN is replaced whole.
fn token_start(chars: &[char], cursor: usize) -> usize {
    let is_token = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '.');
    let mut start = cursor;
    while start > 0 && is_token(chars[start - 1]) {
        start -= 1;
    }
    start
}

enum Context {
    /// A key of a task mapping: task keywords and module names.
    TaskKey,
    /// A key inside a module's argument mapping.
    ModuleArg(&'static ModuleSpec),
    /// The value of a parameter that enumerates its choices.
    ParamValue(&'static Param),
    /// The value of `notify:`.
    Notify,
    /// A rule id inside a `# noqa:` comment.
    NoqaRule,
}

fn context(
    lines: &[&str],
    line: usize,
    prefix: &str,
    collections: Option<&Collections>,
) -> Option<Context> {
    // A `# noqa:` list wins over everything: it is unambiguous, and the
    // text after it is not YAML at all.
    if let Some((offset, noqa::Directive::Rules(_))) = noqa::find_directive(prefix) {
        if prefix.len() > offset {
            return Some(Context::NoqaRule);
        }
    }
    if prefix.trim_start().starts_with('#') {
        return None;
    }

    let indent = indent_of(prefix);
    let (content_col, content) = strip_list_marker(prefix);

    // A `:` before the cursor puts us in the value half of the entry.
    if let Some((key, _)) = content.split_once(':') {
        let key = key.trim();
        if key == "notify" {
            return Some(Context::Notify);
        }
        let spec = enclosing_module(lines, line, indent, collections)?;
        let param = spec.param(key)?;
        return (!param.choices.is_empty()).then_some(Context::ParamValue(param));
    }

    // No `:` yet, so this is a key. Which kind depends on what encloses
    // it: a module's own mapping, or the task mapping.
    match enclosing(lines, line, content_col) {
        // A list item's own indentation makes its first key a task key.
        Some(parent) if is_list_item(parent) => Some(Context::TaskKey),
        Some(parent) => {
            let key = mapping_key(parent)?;
            if TASK_SECTIONS.contains(&key) {
                return Some(Context::TaskKey);
            }
            builtin_spec(key, collections).map(Context::ModuleArg)
        }
        // Top of a bare tasks file: `- ` is the only thing that makes it
        // a task rather than arbitrary YAML.
        None => content_col
            .checked_sub(indent)
            .filter(|offset| *offset > 0)
            .map(|_| Context::TaskKey),
    }
}

/// The module whose argument mapping encloses `line`, if any.
fn enclosing_module(
    lines: &[&str],
    line: usize,
    indent: usize,
    collections: Option<&Collections>,
) -> Option<&'static ModuleSpec> {
    let parent = enclosing(lines, line, indent)?;
    builtin_spec(mapping_key(parent)?, collections)
}

/// Resolve a written module name to its `ansible.builtin` spec. Mirrors
/// the `args` rule's deliberately strict resolution: a name still
/// qualified after stripping the `ansible.` prefixes belongs to another
/// collection and is not ours to describe.
fn builtin_spec(name: &str, collections: Option<&Collections>) -> Option<&'static ModuleSpec> {
    collections?.builtin_spec(builtin_short_name(name)?)
}

/// The short name of an `ansible.builtin` module as written, bare or with
/// either `ansible.` prefix — `None` for anything else.
fn builtin_short_name(name: &str) -> Option<&str> {
    let short = name
        .strip_prefix("ansible.builtin.")
        .or_else(|| name.strip_prefix("ansible.legacy."))
        .unwrap_or(name);
    (!short.contains('.') && is_builtin_module(short)).then_some(short)
}

fn indent_of(line: &str) -> usize {
    line.chars().take_while(|c| *c == ' ').count()
}

fn is_list_item(line: &str) -> bool {
    let trimmed = line.trim_start();
    trimmed == "-" || trimmed.starts_with("- ")
}

/// Strip indentation and any `- ` marker, returning the column the real
/// content starts at and the content itself.
fn strip_list_marker(line: &str) -> (usize, &str) {
    let indent = indent_of(line);
    let rest = &line[indent..];
    match rest.strip_prefix("- ") {
        Some(after) => {
            let extra = after.len() - after.trim_start().len();
            (indent + 2 + extra, after.trim_start())
        }
        None => (indent, rest),
    }
}

/// The key of a `key:` line whose value is empty (i.e. a line that opens
/// a nested mapping).
fn mapping_key(line: &str) -> Option<&str> {
    let (_, content) = strip_list_marker(line);
    let (key, value) = content.split_once(':')?;
    value.trim().is_empty().then(|| key.trim())
}

/// The nearest preceding line that encloses `column`.
///
/// "Encloses" is not simply "further left": a list item's `- ` marker
/// puts its own content at exactly the column its sibling keys occupy, so
/// the item that owns the cursor sits at the *same* column rather than to
/// the left of it. Missing that case makes every key of a task look
/// unparented.
fn enclosing<'a>(lines: &[&'a str], line: usize, column: usize) -> Option<&'a str> {
    lines[..line].iter().rev().find_map(|candidate| {
        let trimmed = candidate.trim();
        // Document markers are structure, not context.
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed == "---" || trimmed == "..." {
            return None;
        }
        let (content_col, _) = strip_list_marker(candidate);
        let owns_us = content_col == column && is_list_item(candidate);
        (content_col < column || owns_us).then_some(*candidate)
    })
}

/// Keys already written as siblings of the cursor, so they are not
/// offered a second time.
fn siblings(lines: &[&str], line: usize, column: usize) -> HashSet<String> {
    let mut out = HashSet::new();
    let mut collect = |candidate: &str| {
        let (content_col, content) = strip_list_marker(candidate);
        if content_col != column {
            return;
        }
        if let Some((key, _)) = content.split_once(':') {
            out.insert(key.trim().to_string());
        }
    };

    for upwards in [true, false] {
        let range: Vec<usize> = if upwards {
            (0..line).rev().collect()
        } else {
            (line + 1..lines.len()).collect()
        };
        for index in range {
            let candidate = lines[index];
            let trimmed = candidate.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed == "---" {
                continue;
            }
            let (content_col, _) = strip_list_marker(candidate);
            if content_col < column {
                break; // left the mapping
            }
            if content_col == column && is_list_item(candidate) {
                // Searching up, this is the item the cursor belongs to,
                // and its inline first key (`- name: x`) is a sibling.
                // Searching down, it is the *next* item and is not.
                if upwards {
                    collect(candidate);
                }
                break;
            }
            collect(candidate);
        }
    }
    out
}

// ---- item builders -----------------------------------------------------

fn task_key_items(lines: &[&str], line: usize) -> Vec<Item> {
    let (column, _) = strip_list_marker(lines.get(line).copied().unwrap_or(""));
    let present = siblings(lines, line, column);
    let mut items: Vec<Item> = Vec::new();

    // Keywords first: `name:` belongs at the top of nearly every task.
    for keyword in TASK_KEYWORDS {
        if present.contains(*keyword) {
            continue;
        }
        items.push(Item {
            label: format!("{keyword}:"),
            kind: kind::KEYWORD,
            detail: Some("task keyword".to_string()),
            documentation: None,
            group: 0,
            prefix_match: false,
        });
    }
    // Modules, always fully qualified so accepting one cannot trip
    // `fqcn[action-core]`.
    let has_module = present
        .iter()
        .any(|key| builtin_short_name(key).is_some() || key.contains('.'));
    for module in BUILTIN_MODULES {
        items.push(Item {
            label: format!("ansible.builtin.{module}:"),
            kind: kind::MODULE,
            detail: Some("ansible.builtin module".to_string()),
            documentation: None,
            // A task takes exactly one module, so once one is written the
            // rest drop below the keywords.
            group: if has_module { 2 } else { 1 },
            prefix_match: false,
        });
    }
    items
}

fn module_arg_items(spec: &'static ModuleSpec, lines: &[&str], line: usize) -> Vec<Item> {
    let (column, _) = strip_list_marker(lines.get(line).copied().unwrap_or(""));
    let present = siblings(lines, line, column);
    spec.params
        .iter()
        .filter(|param| !present.contains(param.name))
        .map(|param| {
            let mut documentation = String::new();
            if !param.choices.is_empty() {
                documentation.push_str(&format!("Choices: {}\n", param.choices.join(", ")));
            }
            if !param.aliases.is_empty() {
                documentation.push_str(&format!("Aliases: {}\n", param.aliases.join(", ")));
            }
            Item {
                label: format!("{}:", param.name),
                kind: kind::FIELD,
                detail: Some(format!(
                    "{}{}",
                    type_name(param.ty),
                    if param.required { ", required" } else { "" }
                )),
                documentation: (!documentation.is_empty()).then_some(documentation),
                // Required parameters first: they are what the task needs
                // before it will run at all.
                group: if param.required { 0 } else { 1 },
                prefix_match: false,
            }
        })
        .collect()
}

fn choice_items(param: &'static Param) -> Vec<Item> {
    param
        .choices
        .iter()
        .map(|choice| Item {
            label: (*choice).to_string(),
            kind: kind::ENUM_MEMBER,
            detail: Some(format!("{} choice", param.name)),
            documentation: None,
            group: 0,
            prefix_match: false,
        })
        .collect()
}

/// Handler names defined in this buffer, for `notify:`.
///
/// Value positions are the one place the document reliably still parses
/// while being typed — `notify: Rest` is a perfectly good string — so
/// this can use the real extraction instead of guessing from text.
fn handler_items(rel_path: &str, content: &str) -> Vec<Item> {
    let Ok(parsed) = parse_str(content) else {
        return Vec::new();
    };
    let yamllint = YamllintConfig::default();
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    for root in &parsed.docs {
        let file = LintFile {
            rel_path,
            kind: classify(rel_path, Some(root)),
            content,
            root: Some(root),
            load_warnings: &parsed.warnings,
            yamllint: &yamllint,
            supported_ansible_also: &[],
            options: &crate::config::RuleOptions::DEFAULT,
            extra_checks: false,
            documents: 1,
            parse_failed: false,
            statically_imported: false,
            role: role_of(rel_path),
            workspace: Workspace::default(),
            collections: None,
            upstream: crate::upstream::Upstream::Latest,
        };
        for task in tasks(&file) {
            if !task.is_handler {
                continue;
            }
            let Some(name) = task.get("name").and_then(|n| n.as_str()) else {
                continue;
            };
            if !seen.insert(name.to_string()) {
                continue;
            }
            items.push(Item {
                label: name.to_string(),
                kind: kind::EVENT,
                detail: Some("handler".to_string()),
                documentation: None,
                group: 0,
                prefix_match: false,
            });
        }
    }
    items
}

fn rule_items() -> Vec<Item> {
    REGISTRY
        .iter()
        .map(|rule| Item {
            label: rule.id().to_string(),
            kind: kind::VALUE,
            detail: Some(rule.description().to_string()),
            documentation: None,
            group: 0,
            prefix_match: false,
        })
        .collect()
}

fn type_name(ty: ArgType) -> &'static str {
    match ty {
        ArgType::Str => "string",
        ArgType::Bool => "boolean",
        ArgType::Int => "integer",
        ArgType::Float => "float",
        ArgType::List => "list",
        ArgType::Dict => "dict",
        ArgType::Path => "path",
        ArgType::Raw => "raw",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TASKS: &str = "roles/web/tasks/main.yml";

    /// Complete at the end of the marked line. `|` marks the cursor and
    /// is removed before the text reaches the completer.
    fn at(path: &str, source: &str) -> Option<Completions> {
        let cursor = source.find('|').expect("test source needs a | cursor");
        let content = source.replace('|', "");
        let before = &source[..cursor];
        let line = before.matches('\n').count() as u32;
        let column = before.rsplit('\n').next().unwrap().chars().count() as u32;
        complete(
            path,
            &content,
            line,
            column,
            Some(&crate::rules::testutil::fixture_collections()),
        )
    }

    fn labels(source: &str) -> Vec<String> {
        at(TASKS, source)
            .map(|c| c.items.into_iter().map(|i| i.label).collect())
            .unwrap_or_default()
    }

    #[test]
    fn a_partial_fqcn_completes_to_the_full_name() {
        // The case that motivated this: the client's own word boundary
        // stops at the dot, so both the filtering and the replace range
        // have to come from us.
        let source = "---\n- name: Install\n  ansible.bu|\n";
        let completions = at(TASKS, source).expect("expected completions");
        assert!(completions
            .items
            .iter()
            .any(|i| i.label == "ansible.builtin.apt:"));
        // The replacement must cover `ansible.bu`, not just `bu`.
        assert_eq!(completions.replace_from, 2);
    }

    #[test]
    fn module_names_are_always_fully_qualified() {
        let labels = labels("---\n- name: T\n  ansible.builtin.pi|\n");
        assert!(labels.contains(&"ansible.builtin.ping:".to_string()));
        assert!(
            labels.iter().all(|l| !l.starts_with("ping")),
            "a bare module name would trip fqcn[action-core]: {labels:?}"
        );
    }

    #[test]
    fn task_keywords_are_offered_at_task_level() {
        let labels = labels("---\n- name: T\n  whe|\n");
        assert!(labels.contains(&"when:".to_string()));
    }

    #[test]
    fn a_fresh_list_item_completes_as_a_task() {
        let labels = labels("---\ntasks:\n  - ansible.builtin.co|\n");
        assert!(labels.contains(&"ansible.builtin.copy:".to_string()));
    }

    #[test]
    fn keys_already_written_are_not_offered_again() {
        let labels = labels("---\n- name: T\n  when: x\n  w|\n");
        assert!(!labels.contains(&"when:".to_string()));
    }

    #[test]
    fn module_arguments_complete_inside_the_module_mapping() {
        let labels = labels("---\n- name: Install\n  ansible.builtin.apt:\n    st|\n");
        assert!(labels.contains(&"state:".to_string()));
        // Task keywords must not leak into an argument mapping.
        assert!(!labels.contains(&"when:".to_string()));
    }

    #[test]
    fn arguments_are_offered_for_the_short_and_legacy_spellings_too() {
        for module in ["apt", "ansible.legacy.apt", "ansible.builtin.apt"] {
            let source = format!("---\n- name: T\n  {module}:\n    upd|\n");
            let labels = labels(&source);
            assert!(
                labels.contains(&"update_cache:".to_string()),
                "{module} did not offer its arguments"
            );
        }
    }

    #[test]
    fn required_arguments_sort_first() {
        let completions = at(TASKS, "---\n- name: T\n  ansible.builtin.file:\n    |\n").unwrap();
        let path = completions
            .items
            .iter()
            .find(|i| i.label == "path:")
            .expect("file has a required path");
        assert_eq!(path.group, 0);
        assert!(path.detail.as_deref().unwrap().contains("required"));
    }

    #[test]
    fn an_exact_prefix_outranks_a_substring_match() {
        // Typing `st` must not bury `state:` under
        // `auto_install_module_deps:`, which merely contains "st".
        let completions = at(TASKS, "---\n- name: T\n  ansible.builtin.apt:\n    st|\n").unwrap();
        let state = completions
            .items
            .iter()
            .find(|i| i.label == "state:")
            .unwrap();
        let other = completions
            .items
            .iter()
            .find(|i| i.label == "auto_install_module_deps:")
            .expect("substring matches are still offered");
        assert!(state.prefix_match);
        assert!(!other.prefix_match);
    }

    #[test]
    fn a_module_matches_on_its_last_segment() {
        // Typing the bare name is the natural way to reach for a module,
        // so it must rank as a prefix hit despite the FQCN label.
        let completions = at(TASKS, "---\n- name: T\n  apt|\n").unwrap();
        let apt = completions
            .items
            .iter()
            .find(|i| i.label == "ansible.builtin.apt:")
            .expect("typing `apt` should reach ansible.builtin.apt");
        assert!(apt.prefix_match);
    }

    #[test]
    fn a_parameters_choices_complete_as_its_value() {
        let labels = labels("---\n- name: T\n  ansible.builtin.apt:\n    state: pre|\n");
        assert!(labels.contains(&"present".to_string()));
        assert!(
            !labels.contains(&"absent".to_string()),
            "filtered by prefix"
        );
    }

    #[test]
    fn notify_completes_handlers_defined_in_the_buffer() {
        let source = "\
---
- name: Play
  hosts: all
  tasks:
    - name: Change something
      ansible.builtin.copy:
        dest: /x
      notify: Rest|
  handlers:
    - name: Restart nginx
      ansible.builtin.service:
        name: nginx
";
        let labels = at("site.yml", source)
            .map(|c| c.items.into_iter().map(|i| i.label).collect::<Vec<_>>())
            .unwrap_or_default();
        assert!(labels.contains(&"Restart nginx".to_string()), "{labels:?}");
    }

    #[test]
    fn noqa_comments_complete_rule_ids() {
        let labels = labels("---\n- name: T\n  ansible.builtin.ping:  # noqa: fq|\n");
        assert!(labels.contains(&"fqcn".to_string()));
    }

    #[test]
    fn third_party_modules_offer_no_arguments() {
        // We have no spec for them, and guessing would be worse than
        // staying quiet.
        assert!(labels("---\n- name: T\n  community.general.pacman:\n    nam|\n").is_empty());
    }

    #[test]
    fn vars_files_get_nothing() {
        assert!(at("group_vars/all.yml", "http_port: 80\nwhe|\n").is_none());
    }

    #[test]
    fn comments_get_nothing() {
        assert!(at(TASKS, "---\n# just a not|\n").is_none());
    }

    #[test]
    fn an_unrecognized_context_offers_nothing_rather_than_guessing() {
        // Deep inside a nested argument value, with no module in scope.
        assert!(at(TASKS, "---\nsome_mapping:\n  nested:\n    deep|\n").is_none());
    }

    #[test]
    fn completion_works_when_the_buffer_does_not_parse() {
        // The whole reason this is a text scan rather than an AST walk:
        // a key with no value is not valid YAML, but it is exactly the
        // moment completion is wanted.
        let source = "---\n- name: Install\n  ansible.builtin.apt:\n    name: nginx\n    st|\n";
        assert!(
            parse_str(&source.replace('|', "")).is_err(),
            "this test is only meaningful if the half-typed buffer really is invalid"
        );
        assert!(labels(source).contains(&"state:".to_string()));
    }
}
