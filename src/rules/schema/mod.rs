//! `schema` — ansible-lint's JSON Schema validation of every file kind it
//! has a schema for (playbooks, tasks, role and collection metadata,
//! requirements, inventories, its own config, ...), plus its two
//! per-task checks: `become_method` naming an installed become plugin,
//! and the `with_*` lookups that moved to `community.general`.
//!
//! The schemas are not copied into alint: they are read from the
//! installed ansible-lint (`ansiblelint/schemas/`), found the way
//! ansible-core is; without it the validation is silent. The validator
//! is a port of the parts of Python's `jsonschema` those schemas use
//! ([`validate`]), so a file gets the error ansible-lint reports — the
//! first one, narrowed to its deepest cause the way upstream narrows it
//! — with the same message. Unlike upstream, which reports every schema
//! error on line 1, alint anchors it on the value at fault.

pub(crate) mod json;
pub(crate) mod regex;
mod validate;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use yaml_rust2::scanner::{Scanner, TokenType};

use super::{Ctx, Rule};
use crate::ansible::{FileKind, LintFile, Play, Task};
use crate::yaml::{Node, Pos, Span, Value};
use json::J;
use validate::{Doc, Error, Seg, Validator};

pub struct SchemaRule;

/// The kinds upstream has a schema for, with their finding ids.
/// (`molecule` is in upstream's list too, but no path is ever given that
/// kind.)
const KINDS: &[(&str, &str)] = &[
    ("ansible-lint-config", "schema[ansible-lint-config]"),
    (
        "ansible-navigator-config",
        "schema[ansible-navigator-config]",
    ),
    ("changelog", "schema[changelog]"),
    ("execution-environment", "schema[execution-environment]"),
    ("galaxy", "schema[galaxy]"),
    ("inventory", "schema[inventory]"),
    ("meta", "schema[meta]"),
    ("meta-runtime", "schema[meta-runtime]"),
    ("play-argspec", "schema[play-argspec]"),
    ("playbook", "schema[playbook]"),
    ("requirements", "schema[requirements]"),
    ("role-arg-spec", "schema[role-arg-spec]"),
    ("rulebook", "schema[rulebook]"),
    ("tasks", "schema[tasks]"),
    ("vars", "schema[vars]"),
];

/// The lookups that left ansible-core, and upstream's message for each.
const MOVED_LOOKUPS: &[(&str, &str)] = &[
    (
        "with_flattened",
        "with_flattened was moved to with_community.general.flattened in 2.10",
    ),
    (
        "with_filetree",
        "with_filetree was moved to with_community.general.filetree in 2.10",
    ),
    (
        "with_cartesian",
        "with_cartesian was moved to with_community.general.flattened in 2.10",
    ),
];

impl Rule for SchemaRule {
    fn id(&self) -> &'static str {
        "schema"
    }

    fn description(&self) -> &'static str {
        "Files must validate against ansible-lint's JSON schemas"
    }

    fn tags(&self) -> &'static [&'static str] {
        &["core"]
    }

    fn check_file(&self, file: &LintFile, ctx: &mut Ctx) {
        // Upstream loads the file with PyYAML's `safe_load`, which takes
        // one document and refuses tags it does not know (`!vault`): it
        // validates nothing then.
        if file.parse_failed || file.documents > 1 || has_custom_tags(file.content) {
            return;
        }
        // A playbook Ansible cannot load fails upstream's syntax check,
        // and a file that fails it is not validated (nor its tasks). Until
        // 25.x upstream recorded a role's failure against the role rather
        // than against the file in it (a `meta/main.yml`, a tasks file),
        // so those were still validated. A tasks file a playbook imports is
        // validated whatever its own syntax error: upstream reports both.
        let own_failure = file.kind == crate::ansible::FileKind::Playbook
            || (file.upstream >= crate::upstream::Upstream::V25 && file.role.is_some());
        if own_failure && super::syntax_check::first_error(file).is_some() {
            ctx.flag_file();
            return;
        }
        let Some(dir) = file.collections.and_then(|c| c.schema_dir()) else {
            return;
        };
        // A file whose path says nothing is read as the kind the file
        // that references it says: a tasks file a playbook imports is
        // validated as tasks, as upstream records the kind on it.
        let by_reference = || {
            let plain = matches!(
                crate::ansible::kinds::kind_of_path(file.rel_path),
                crate::ansible::kinds::Kind::Yaml
            );
            (plain && file.kind == crate::ansible::FileKind::Tasks)
                .then_some(("tasks", "schema[tasks]"))
        };
        let Some((kind, id)) =
            schema_kind(file.rel_path, file.root, file.upstream).or_else(by_reference)
        else {
            return;
        };
        let instance = match file.root {
            Some(root) => match J::from_node(root) {
                Some(instance) => instance,
                None => return,
            },
            None => J::Null,
        };
        let Some(bundle) = bundle(dir, kind) else {
            return;
        };
        let validator = Validator::new(&bundle);
        let Some(error) = validator.first_error(&instance) else {
            return;
        };
        let error = if error.context.is_empty() {
            &error
        } else {
            best_deep_match(&error)
        };
        let message = format_message(error, &bundle[0].root);
        // Not allowed keys: the first of them is where to look — the first
        // whose line does not `# noqa` the finding, as one error covers
        // them all, and upstream (which reports it on line 1) would not
        // let a `noqa` beside one key silence the others.
        let noqa = crate::noqa::parse_as(file.content, file.upstream);
        let unexpected = |key: &Node, text: &str| {
            validator.is_additional(error.schema, text)
                && !crate::noqa::is_suppressed(&noqa, Span::point(key.span.start), id, "schema")
        };
        let extra: Option<KeyFilter> =
            (error.keyword == "additionalProperties").then_some(&unexpected);
        let pos = file.root.map_or(Pos { line: 1, col: 0 }, |root| {
            locate(root, &error.path, extra)
        });
        ctx.report(id, Span::point(pos), message);
        // Upstream's field checks only run on a file that validates.
        ctx.flag_file();
    }

    fn check_play(&self, play: &Play, ctx: &mut Ctx) {
        if !ctx.file_flagged() {
            check_become_method(play.node, ctx);
        }
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        if ctx.file_flagged() {
            return;
        }
        check_become_method(task.node, ctx);
        for (key, message) in MOVED_LOOKUPS {
            if let Some((key_node, _)) = task.entry(key) {
                ctx.report("schema[moves]", key_node.span, *message);
            }
        }
    }
}

/// `become_method` must name an installed become plugin, unless it is
/// templated.
///
/// Upstream compares against the plugins' fully qualified names only, so
/// it reports the everyday `become_method: sudo`, which Ansible accepts —
/// and which alint therefore accepts too, along with any short name
/// Ansible would resolve to an installed plugin.
fn check_become_method(node: &Node, ctx: &mut Ctx) {
    let Some(collections) = ctx.file.collections else {
        return;
    };
    let Some(value) = node.get("become_method") else {
        return;
    };
    let known = match value.as_str() {
        Some(name) => has_jinja(name) || collections.become_method_known(name),
        None => false,
    };
    if known {
        return;
    }
    let id = match ctx.file.kind {
        FileKind::Playbook => "schema[playbook]",
        FileKind::Handlers => "schema[handlers]",
        _ => "schema[tasks]",
    };
    let message = format!(
        "'become_method' must be one of the currently available values: {}",
        collections.become_plugins().join(", ")
    );
    ctx.report(id, value.span, message);
}

/// `{[{%#].*[%#}]}`, ansible-lint's test for a templated string.
pub(crate) fn has_jinja(text: &str) -> bool {
    let opens = ["{{", "{%", "{#"];
    let Some(start) = opens.iter().filter_map(|o| text.find(o)).min() else {
        return false;
    };
    ["}}", "%}", "#}"]
        .iter()
        .any(|close| text[start + 2..].contains(close))
}

/// The schema upstream validates a file against, by the kind it gives
/// the file: from the path, or for generic YAML from its first entry.
fn schema_kind(
    rel_path: &str,
    root: Option<&Node>,
    upstream: crate::upstream::Upstream,
) -> Option<(&'static str, &'static str)> {
    use crate::ansible::kinds::{kind_of_path, Kind};
    let mut path_kind = kind_of_path(rel_path);
    // Kinds an older release did not have yet, whose files it read as
    // plain YAML: `.ansible-lint.yml` beside `.ansible-lint` and a
    // `changelog.yml` beside `changelog.yaml` (24.x), a playbook's
    // `*.meta.yml` argument spec (25.x).
    use crate::upstream::Upstream;
    let file_name = rel_path.rsplit('/').next().unwrap_or(rel_path);
    let newer = match path_kind {
        Kind::Other("ansible-lint-config") => {
            upstream < Upstream::V24 && file_name.starts_with(".ansible-lint.")
        }
        Kind::Other("changelog") => upstream < Upstream::V24 && file_name.ends_with(".yml"),
        Kind::Other("play-argspec") => upstream < Upstream::V25,
        _ => false,
    };
    if newer {
        path_kind = Kind::Yaml;
    }
    let kind = match path_kind {
        Kind::Playbook => "playbook",
        Kind::Tasks => "tasks",
        Kind::Vars => "vars",
        Kind::Meta => "meta",
        Kind::MetaRuntime => "meta-runtime",
        Kind::Galaxy => "galaxy",
        Kind::Requirements => "requirements",
        Kind::Other(name) => name,
        Kind::Yaml => {
            let first = root.and_then(Node::as_seq).and_then(<[Node]>::first)?;
            let plays = [
                "hosts",
                "import_playbook",
                "ansible.builtin.import_playbook",
            ]
            .iter()
            .any(|key| first.has(key));
            if !plays {
                return None;
            }
            if first.has("rules") {
                "rulebook"
            } else {
                "playbook"
            }
        }
        Kind::Handlers | Kind::Template => return None,
    };
    KINDS.iter().find(|(name, _)| *name == kind).copied()
}

/// Whether the text uses a tag PyYAML's safe loader does not construct.
fn has_custom_tags(content: &str) -> bool {
    // A tag is a `!` that starts a token: not `!=`, not inside a word
    // or a quoted string's text. Most files have none of those, and are
    // spared a second scan.
    let bytes = content.as_bytes();
    let starts_token = |i: usize| {
        (i == 0
            || matches!(
                bytes[i - 1],
                b' ' | b'\t' | b'\n' | b'[' | b'{' | b',' | b':' | b'-'
            ))
            && !matches!(
                bytes.get(i + 1),
                None | Some(b'=' | b' ' | b'\t' | b'\n' | b'\r')
            )
    };
    if !content.match_indices('!').any(|(i, _)| starts_token(i)) {
        return false;
    }
    const STANDARD: &[&str] = &[
        "null",
        "bool",
        "int",
        "float",
        "binary",
        "timestamp",
        "omap",
        "pairs",
        "set",
        "str",
        "seq",
        "map",
        "merge",
        "value",
    ];
    Scanner::new(content.chars()).any(|token| match token.1 {
        TokenType::Tag(handle, suffix) => {
            !(handle == "!!" && STANDARD.contains(&suffix.as_str())
                || handle == "tag:yaml.org,2002:" && STANDARD.contains(&suffix.as_str()))
        }
        _ => false,
    })
}

/// A schema file and every file its `$ref`s reach, the requested one
/// first; read once per process.
fn bundle(dir: &Path, kind: &str) -> Option<Arc<Vec<Arc<Doc>>>> {
    type Cell = Arc<OnceLock<Option<Arc<Vec<Arc<Doc>>>>>>;
    static CACHE: OnceLock<Mutex<HashMap<(PathBuf, String), Cell>>> = OnceLock::new();
    let cell = {
        let mut cache = CACHE
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        Arc::clone(
            cache
                .entry((dir.to_path_buf(), kind.to_string()))
                .or_default(),
        )
    };
    cell.get_or_init(|| {
        let mut docs = vec![Arc::new(load_doc(dir, &format!("{kind}.json"))?)];
        let mut i = 0;
        while i < docs.len() {
            for name in docs[i].referenced_files() {
                if !docs.iter().any(|d| d.name == name) {
                    if let Some(doc) = load_doc(dir, &name) {
                        docs.push(Arc::new(doc));
                    }
                }
            }
            i += 1;
        }
        Some(Arc::new(docs))
    })
    .clone()
}

fn load_doc(dir: &Path, name: &str) -> Option<Doc> {
    // A reference is a bare file name; anything else is not one of these.
    if name.contains(['/', '\\']) {
        return None;
    }
    let text = std::fs::read_to_string(dir.join(name)).ok()?;
    Some(Doc::new(name.to_string(), json::parse(&text).ok()?))
}

/// ansible-lint's `find_best_deep_match`: among all the errors under an
/// `anyOf`/`oneOf`, the first that is not itself one, is deepest in the
/// document, and shallowest relative to its parent.
fn best_deep_match<'e, 's>(error: &'e Error<'s>) -> &'e Error<'s> {
    fn walk<'e, 's>(error: &'e Error<'s>, out: &mut Vec<&'e Error<'s>>) {
        for child in &error.context {
            out.push(child);
            walk(child, out);
        }
    }
    let mut all = Vec::new();
    walk(error, &mut all);
    let relevance = |e: &Error| {
        (
            !matches!(e.keyword, "anyOf" | "oneOf"),
            e.path.len(),
            -(e.rel_len as i64),
        )
    };
    let mut best = all[0];
    for candidate in &all[1..] {
        if relevance(candidate) > relevance(best) {
            best = candidate;
        }
    }
    best
}

/// ansible-lint's `_format_validation_message`.
fn format_message(error: &Error, root: &J) -> String {
    let empty_not = error
        .schema
        .get("not")
        .is_some_and(|not| matches!(not, J::Obj(e) if e.is_empty()));
    let (mut message, url) = if empty_not {
        let title = error
            .schema
            .get("title")
            .and_then(J::as_str)
            .unwrap_or_default();
        (title.to_string(), documentation_url(&[error.schema]))
    } else {
        (
            format!("{} {}", json_path(&error.path), error.message),
            documentation_url(&[error.schema, root]),
        )
    };
    if let Some(url) = url {
        if !message.ends_with('.') {
            message.push('.');
        }
        message.push_str(" See ");
        message.push_str(&url);
    }
    message
}

/// `error.json_path`.
fn json_path(path: &[Seg]) -> String {
    let mut out = String::from("$");
    for seg in path {
        match seg {
            Seg::Key(key) => {
                out.push('.');
                out.push_str(key);
            }
            Seg::Index(i) => out.push_str(&format!("[{i}]")),
        }
    }
    out
}

/// The first link in a schema's `description` or `markdownDescription`:
/// `\[.{0,256}?\]\((https?://[^\s]+)\)|(https?://[^\s]+)`.
fn documentation_url(schemas: &[&J]) -> Option<String> {
    for schema in schemas {
        for key in ["description", "markdownDescription"] {
            if let Some(url) = schema.get(key).and_then(J::as_str).and_then(first_url) {
                return Some(url);
            }
        }
    }
    None
}

fn first_url(text: &str) -> Option<String> {
    let chars: Vec<char> = text.chars().collect();
    let url_at = |start: usize| -> Option<usize> {
        // `https?://` then at least one non-space: the end of the run.
        let rest: String = chars[start..chars.len().min(start + 8)].iter().collect();
        let scheme = if rest.starts_with("https://") {
            8
        } else if rest.starts_with("http://") {
            7
        } else {
            return None;
        };
        let mut end = start + scheme;
        while end < chars.len() && !chars[end].is_whitespace() {
            end += 1;
        }
        (end > start + scheme).then_some(end)
    };
    for pos in 0..chars.len() {
        if chars[pos] == '[' {
            // A markdown link: the shortest `[...]` (no newline, at most
            // 256 characters) followed by `(url)`, the url greedy.
            for len in 0..=256 {
                let close = pos + 1 + len;
                if close >= chars.len() || (len > 0 && chars[close - 1] == '\n') {
                    break;
                }
                if chars[close] != ']' || chars.get(close + 1) != Some(&'(') {
                    continue;
                }
                let start = close + 2;
                let Some(run_end) = url_at(start) else {
                    continue;
                };
                let scheme_end = if chars[start + 4] == 's' {
                    start + 8
                } else {
                    start + 7
                };
                if let Some(paren) = (scheme_end + 1..run_end + 1)
                    .rev()
                    .find(|&i| chars.get(i) == Some(&')'))
                {
                    return Some(chars[start..paren].iter().collect());
                }
            }
        }
        if let Some(end) = url_at(pos) {
            return Some(chars[pos..end].iter().collect());
        }
    }
    None
}

/// Where the value at `path` is in the file: the deepest node the path
/// reaches — or, for a mapping or list under a key, the key, since the
/// value itself starts on the line below. For a mapping with keys it
/// should not have, `extra` tells them apart, and the first is the place.
/// Which of a mapping's keys an error is about: the key, and its text.
type KeyFilter<'a> = &'a dyn Fn(&Node, &str) -> bool;

fn locate(root: &Node, path: &[Seg], extra: Option<KeyFilter>) -> Pos {
    let mut node = root;
    let mut key_of_node = None;
    for seg in path {
        let next = match (seg, &node.value) {
            (Seg::Key(key), Value::Map(entries)) => entries
                .iter()
                .rev()
                .find(|(k, _)| key_text(k).as_deref() == Some(key.as_str()))
                .map(|(k, v)| (Some(k), v)),
            (Seg::Index(i), Value::Seq(items)) => items.get(*i).map(|v| (None, v)),
            _ => None,
        };
        match next {
            Some((key, next)) => {
                node = next;
                key_of_node = key;
            }
            None => break,
        }
    }
    if let (Some(extra), Value::Map(entries)) = (extra, &node.value) {
        let first = entries
            .iter()
            .find(|(k, _)| key_text(k).is_some_and(|text| extra(k, &text)));
        if let Some((key, _)) = first {
            return key.span.start;
        }
    }
    match (key_of_node, &node.value) {
        (Some(key), Value::Map(_) | Value::Seq(_)) => key.span.start,
        _ => node.span.start,
    }
}

fn key_text(node: &Node) -> Option<String> {
    match J::from_node(node)? {
        J::Str(s) => Some(s),
        J::Int(i) => Some(i.to_string()),
        J::Bool(b) => Some(b.to_string()),
        J::Null => Some("null".to_string()),
        J::Float(f) => Some(json::float_repr(f)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ansible::collections::Collections;
    use crate::config::Config;
    use crate::rules::testutil::default_config;

    /// The fixture ansible-core and collections, with the fixture schemas
    /// (small hand-written stand-ins for ansible-lint's).
    fn with_schemas() -> Config {
        let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let collections = Collections::in_roots(
            vec![fixtures.join("collections")],
            Some(fixtures.join("ansible_core/ansible")),
        )
        .with_schemas(fixtures.join("schemas"));
        Config {
            collections: Some(Arc::new(collections)),
            ..Config::default()
        }
    }

    /// `(id, line, message)` of the `schema` findings.
    fn schema(path: &str, src: &str, config: &Config) -> Vec<(String, u32, String)> {
        crate::runner::lint_source(path, src, config, super::super::REGISTRY)
            .into_iter()
            .filter(|v| v.rule.starts_with("schema"))
            .map(|v| (v.rule.to_string(), v.span.start.line, v.message))
            .collect()
    }

    fn one(id: &str, line: u32, message: &str) -> Vec<(String, u32, String)> {
        vec![(id.to_string(), line, message.to_string())]
    }

    #[test]
    fn a_playbook_gets_upstreams_error_on_the_value_at_fault() {
        let config = with_schemas();
        assert_eq!(
            schema(
                "site.yml",
                "- hosts: all\n  vars_prompt:\n    - name: x\n      salt: y\n",
                &config
            ),
            // On the key that is not allowed.
            one(
                "schema[playbook]",
                4,
                "$[0].vars_prompt[0] Additional properties are not allowed ('salt' was unexpected)"
            )
        );
        assert_eq!(
            schema("site.yml", "- hosts: all\n  become_user: true\n", &config),
            one(
                "schema[playbook]",
                2,
                "$[0].become_user True is not of type 'string'"
            )
        );
        assert!(schema("site.yml", "- hosts: all\n  tasks: []\n", &config).is_empty());
    }

    #[test]
    fn an_any_of_failure_is_narrowed_to_its_deepest_cause() {
        // Neither a block (no `block:`) nor a task (`include` is gone):
        // the deeper of the two reasons is the one reported, and an empty
        // `not` reports its title.
        assert_eq!(
            schema("tasks/main.yml", "- name: Old\n  include: x.yml\n", &with_schemas()),
            one(
                "schema[tasks]",
                2,
                "Replace 'include' with 'ansible.builtin.include_tasks'. See https://example.com/include"
            )
        );
    }

    #[test]
    fn references_reach_into_other_schema_files() {
        let config = with_schemas();
        assert_eq!(
            schema("roles/r/meta/main.yml", "argument_specs:\n  main:\n    short_description: x\n", &config),
            one(
                "schema[meta]",
                2,
                "$.argument_specs.main 'options' is a required property. See https://example.com/meta"
            )
        );
        assert_eq!(
            schema("roles/r/meta/main.yml", "galaxy_info:\n  role_name: Bad-Name\n", &config),
            one(
                "schema[meta]",
                2,
                "$.galaxy_info.role_name 'Bad-Name' does not match '^[a-z][a-z0-9_]+$'. See https://example.com/meta"
            )
        );
        // An empty file is `None`.
        assert_eq!(
            schema("roles/r/meta/main.yml", "", &config),
            one(
                "schema[meta]",
                1,
                "$ None is not of type 'object'. See https://example.com/meta"
            )
        );
    }

    #[test]
    fn files_upstream_cannot_load_or_has_no_schema_for_are_left_alone() {
        let config = with_schemas();
        let bad = "- hosts: all\n  bogus: 1\n";
        assert!(schema("site.yml", &format!("{bad}---\n{bad}"), &config).is_empty());
        assert!(schema(
            "site.yml",
            &format!("{bad}  secret: !vault |\n    $ANSIBLE_VAULT;1.1\n"),
            &config
        )
        .is_empty());
        assert!(schema("roles/r/handlers/main.yml", "- include: x.yml\n", &config).is_empty());
        // Without an installed ansible-lint there is nothing to validate
        // against.
        assert!(schema("site.yml", bad, &default_config()).is_empty());
    }

    #[test]
    fn become_method_must_name_an_installed_plugin() {
        let config = default_config();
        let list = "'become_method' must be one of the currently available values: \
                    acme.tools.elevate, ansible.builtin.su, ansible.builtin.sudo";
        let src = "- hosts: all\n  become_method: bogus\n  tasks:\n    - name: T\n      become_method: nope\n      ansible.builtin.ping:\n";
        assert_eq!(
            schema("site.yml", src, &config),
            vec![
                ("schema[playbook]".to_string(), 2, list.to_string()),
                ("schema[playbook]".to_string(), 5, list.to_string()),
            ]
        );
        assert_eq!(
            schema(
                "roles/r/tasks/main.yml",
                "- name: T\n  become_method: nope\n  ansible.builtin.ping:\n",
                &config
            ),
            one("schema[tasks]", 2, list)
        );
        // Short names Ansible resolves are fine, unlike upstream, which
        // knows only the fully qualified ones; so is a template.
        for method in [
            "sudo",
            "ansible.builtin.su",
            "elevate",
            "acme.tools.elevate",
            "\"{{ how }}\"",
        ] {
            let src = format!("- name: T\n  become_method: {method}\n  ansible.builtin.ping:\n");
            assert!(
                schema("roles/r/tasks/main.yml", &src, &config).is_empty(),
                "{method}"
            );
        }
    }

    #[test]
    fn per_task_checks_skip_a_file_that_fails_validation() {
        let src =
            "- hosts: all\n  vars_prompt:\n    - name: x\n      salt: y\n  become_method: nope\n";
        let found = schema("site.yml", src, &with_schemas());
        assert_eq!(found.len(), 1);
        assert!(found[0].2.contains("'salt' was unexpected"));
    }

    #[test]
    fn moved_lookups_are_reported() {
        let src = "- name: T\n  ansible.builtin.debug:\n    msg: \"{{ item }}\"\n  with_flattened: [[1]]\n";
        assert_eq!(
            schema("roles/r/tasks/main.yml", src, &default_config()),
            one(
                "schema[moves]",
                4,
                "with_flattened was moved to with_community.general.flattened in 2.10"
            )
        );
    }

    #[test]
    fn documentation_urls_are_found_like_upstream() {
        assert_eq!(
            first_url("See [the docs](https://example.com/a_(b)) for more").as_deref(),
            Some("https://example.com/a_(b)")
        );
        assert_eq!(
            first_url("Read https://example.com/x. Then").as_deref(),
            Some("https://example.com/x.")
        );
        assert_eq!(first_url("no link here"), None);
    }

    #[test]
    fn jinja_is_recognized() {
        assert!(has_jinja("{{ method }}"));
        assert!(has_jinja("x{% if a %}y{% endif %}"));
        assert!(!has_jinja("sudo"));
        assert!(!has_jinja("{{ unterminated"));
    }

    #[test]
    fn custom_tags_are_detected() {
        assert!(has_custom_tags("a: !vault |\n  $ANSIBLE_VAULT;1.1\n"));
        assert!(!has_custom_tags("a: !!str 1\nb: 'wow!'\n"));
    }
}
