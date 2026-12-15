//! `syntax-check` — the part of upstream's `ansible-playbook
//! --syntax-check` that can be decided without running Ansible.
//!
//! Upstream runs ansible-core over every playbook (and role) and reports
//! the first error it raises. Some of those need Ansible itself (an
//! inventory), and alint does not run it; a role that is not installed is
//! [`super::role_not_found`]'s, under `--extra`. Many
//! are plain structure, though, and common in real playbooks:
//!
//! - a playbook that is not a list of plays;
//! - a key no play has (`'hostz' is not a valid attribute for a Play`);
//! - `vars` that are not a mapping, or name a variable Ansible refuses
//!   (`accent_é`, `true`) — in a play, a block or a task, and in a task's
//!   `register` and `loop_control.loop_var`/`index_var`;
//! - a task list written as a mapping, its `-` forgotten;
//! - a task with no action, or whose action nothing installed provides
//!   (`[unknown-module]` — decided the way Ansible's plugin loader
//!   decides it, see [`crate::ansible::collections`], with what Ansible
//!   adds for the playbook: the play's `collections:`, the `library/` and
//!   `action_plugins/` beside the playbook or role and in the roles the
//!   play uses, the `collections/` beside the playbook, and the
//!   collections ansible-core carries inside itself);
//! - two actions in one task: any two keys that are no keyword, whatever
//!   they name, as Ansible first parses a task list without looking
//!   actions up (`changed:` beside `shell:`);
//! - the `include` action, removed from ansible-core;
//! - a role entry naming no role, in a play's `roles:` or a role's
//!   `dependencies` (`- my_role:` is a mapping, not a name);
//! - a playbook import with a key it does not take (`hosts:`), or
//!   spelled twice (since ansible-core 2.19);
//! - an `import_playbook` or `import_tasks` of a file that is not there
//!   (`[missing-file]`), and a tasks file that is not a list of tasks.
//!
//! And, though Ansible only finds out when it runs it, an `include_tasks`
//! of a file that is not there, which ansible-lint reports as a
//! `load-failure[filenotfounderror]` when it follows the include.
//!
//! Like Ansible, only the first error is reported, with Ansible's message
//! as upstream shows it. A playbook is checked whole; a role's
//! `tasks/main.yml` and `handlers/main.yml` are checked as Ansible loads
//! them when it checks the role, and so is any tasks file a playbook or a
//! role pulls in with `import_tasks`, which Ansible loads with it. A file
//! only reached by `include_tasks` is loaded at run time, so upstream
//! never checks it; under `--extra` alint checks every tasks file.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use crate::ansible::collections::Collections;
use crate::ansible::keywords::TASK_KEYWORDS;
use crate::ansible::{FileKind, LintFile};
use crate::config::Profile;
use crate::rules::schema::json::J;
use crate::rules::{Ctx, Rule};
use crate::yaml::{parse_str, Node, Span, Value};

pub struct SyntaxCheckRule;

impl Rule for SyntaxCheckRule {
    fn id(&self) -> &'static str {
        "syntax-check"
    }

    fn description(&self) -> &'static str {
        "Ansible must be able to load the playbook"
    }

    fn profile(&self) -> Option<Profile> {
        Some(Profile::Min)
    }

    fn tags(&self) -> &'static [&'static str] {
        &["core", "unskippable"]
    }

    fn check_file(&self, file: &LintFile, ctx: &mut Ctx) {
        // An `include_tasks` of a file that is not there loads at run time,
        // so the syntax check passes; ansible-lint follows the include and
        // fails to load the file. Upstream reports that on the missing path
        // itself; alint on the include, which is the line to change.
        if !file.parse_failed {
            for (span, target) in missing_includes(file) {
                ctx.report(
                    "load-failure[filenotfounderror]",
                    span,
                    format!("Could not find or access '{target}', which this task includes"),
                );
            }
        }
        if let Some(error) = first_error(file) {
            ctx.report(error.id, error.span, error.message);
            return;
        }
        // ansible-lint's syntax check fails on a role it cannot find, as
        // Ansible does; alint matching 6.x says so too, where later
        // releases leave it to `role-not-found` under `--extra`.
        // Only for the files the syntax check reaches, and after
        // everything else, as Ansible resolves roles once the play has
        // loaded.
        let reached = match file.kind {
            FileKind::Tasks | FileKind::Handlers => {
                is_role_main(file.rel_path) || file.statically_imported
            }
            _ => true,
        };
        if file.upstream < crate::upstream::Upstream::V24 && reached && !file.parse_failed {
            if let Some((span, message)) = super::role_not_found::first_missing_role(file) {
                ctx.report("syntax-check[specific]", span, message);
            }
        }
    }
}

pub(crate) struct SyntaxError {
    pub id: &'static str,
    pub span: Span,
    pub message: String,
}

/// A play's attributes (`Play.fattributes`), plus `user`, which Ansible
/// still turns into `remote_user`.
const PLAY_ATTRIBUTES: &[&str] = &[
    "any_errors_fatal",
    "become",
    "become_exe",
    "become_flags",
    "become_method",
    "become_user",
    "check_mode",
    "collections",
    "connection",
    "debugger",
    "diff",
    "environment",
    "fact_path",
    "force_handlers",
    "gather_facts",
    "gather_subset",
    "gather_timeout",
    "handlers",
    "hosts",
    "ignore_errors",
    "ignore_unreachable",
    "max_fail_percentage",
    "module_defaults",
    "name",
    "no_log",
    "order",
    "port",
    "post_tasks",
    "pre_tasks",
    "remote_user",
    "roles",
    "run_once",
    "serial",
    "strategy",
    "tags",
    "tasks",
    "throttle",
    "timeout",
    "user",
    "validate_argspec",
    "vars",
    "vars_files",
    "vars_prompt",
];

const IMPORT_PLAYBOOK: &[&str] = &[
    "import_playbook",
    "ansible.builtin.import_playbook",
    "ansible.legacy.import_playbook",
];

const REMOVED_INCLUDE: &[&str] = &[
    "include",
    "ansible.builtin.include",
    "ansible.legacy.include",
];

/// The keys a `vars_prompt` entry may have (`Play._load_vars_prompt`).
const VARS_PROMPT_KEYS: &[&str] = &[
    "name",
    "prompt",
    "default",
    "private",
    "confirm",
    "encrypt",
    "salt_size",
    "salt",
    "unsafe",
];

/// `Taggable._load_tags`: tags are a list, or a comma-separated string.
fn tags_error(node: &Node) -> Option<SyntaxError> {
    let tags = node.get("tags")?;
    (!matches!(tags.value, Value::Seq(_) | Value::Str(_)))
        .then(|| specific(tags.span, "tags must be specified as a list".to_string()))
}

/// What an `import_playbook` entry may carry besides the import itself
/// (`PlaybookInclude.fattributes`).
const PLAYBOOK_INCLUDE_ATTRIBUTES: &[&str] = &[
    "any_errors_fatal",
    "become",
    "become_exe",
    "become_flags",
    "become_method",
    "become_user",
    "check_mode",
    "connection",
    "debugger",
    "diff",
    "environment",
    "ignore_errors",
    "ignore_unreachable",
    "module_defaults",
    "name",
    "no_log",
    "port",
    "remote_user",
    "run_once",
    "tags",
    "throttle",
    "timeout",
    "vars",
    "when",
];

/// A block's attributes (`Block.fattributes`).
const BLOCK_ATTRIBUTES: &[&str] = &[
    "always",
    "any_errors_fatal",
    "become",
    "become_exe",
    "become_flags",
    "become_method",
    "become_user",
    "block",
    "check_mode",
    "collections",
    "connection",
    "debugger",
    "delegate_facts",
    "delegate_to",
    "diff",
    "environment",
    "ignore_errors",
    "ignore_unreachable",
    "module_defaults",
    "name",
    "no_log",
    "notify",
    "port",
    "remote_user",
    "rescue",
    "run_once",
    "tags",
    "throttle",
    "timeout",
    "vars",
    "when",
];

/// The keywords an `include_tasks` or `include_role` task may carry
/// (`TaskInclude.VALID_INCLUDE_KEYWORDS`; a `with_*` loop is `loop_with`).
const INCLUDE_KEYWORDS: &[&str] = &[
    "action",
    "args",
    "collections",
    "debugger",
    "ignore_errors",
    "loop",
    "loop_control",
    "name",
    "no_log",
    "register",
    "run_once",
    "tags",
    "timeout",
    "vars",
    "when",
];

/// Ansible's `BUILTIN_TASKS`: actions it takes without looking them up.
const BUILTIN_TASKS: &[&str] = &[
    "ansible.builtin.import_role",
    "ansible.builtin.import_tasks",
    "ansible.builtin.include_role",
    "ansible.builtin.include_tasks",
    "ansible.builtin.meta",
    "ansible.legacy.import_role",
    "ansible.legacy.import_tasks",
    "ansible.legacy.include_role",
    "ansible.legacy.include_tasks",
    "ansible.legacy.meta",
    "import_role",
    "import_tasks",
    "include_role",
    "include_tasks",
    "meta",
];

/// The first error Ansible would raise loading this file, if it is one
/// upstream syntax-checks.
pub(crate) fn first_error(file: &LintFile) -> Option<SyntaxError> {
    if file.parse_failed {
        return None;
    }
    let start = Span::point(crate::yaml::Pos { line: 1, col: 0 });
    if file.kind == FileKind::Playbook && file.documents > 1 {
        return Some(specific(
            start,
            "YAML parsing failed: Expected a single document in the stream but found another document.".to_string(),
        ));
    }
    let Some(root) = file.root else {
        return (file.kind == FileKind::Playbook).then(|| empty_playbook(start));
    };
    match file.kind {
        FileKind::Playbook => Checker::new(file, "", Vec::new()).playbook(root),
        FileKind::Meta if is_role_meta(file.rel_path) => {
            let entries = root.as_map()?;
            if let Some(found) = entries.iter().find_map(|(key, _)| {
                let name = key.as_str()?;
                (!ROLE_METADATA_ATTRIBUTES.contains(&name)).then(|| {
                    specific(
                        key.span,
                        format!("'{name}' is not a valid attribute for a RoleMetadata"),
                    )
                })
            }) {
                return Some(found);
            }
            role_dependencies(root.get("dependencies")?)
        }
        // A role's main tasks and handlers, which upstream loads when it
        // checks the role, and any tasks file Ansible loads statically
        // from a playbook or a role (`import_tasks`). Under `--extra`,
        // every tasks file: Ansible refuses the same things in a file it
        // includes at run time, only later.
        FileKind::Tasks | FileKind::Handlers
            if is_role_main(file.rel_path) || file.statically_imported || file.extra_checks =>
        {
            let checker = match role_up(file.rel_path) {
                Some(up) => {
                    // The role's own `collections:` count for its tasks.
                    let collections = file
                        .workspace
                        .read(&format!("{up}meta/main.yml"))
                        .and_then(|text| parse_str(&text).ok())
                        .and_then(|parsed| parsed.docs.into_iter().next())
                        .map(|meta| string_list(meta.get("collections")))
                        .unwrap_or_default();
                    Checker::new(file, up, collections)
                }
                // Outside a role, which play's `collections:` and which
                // playbook's `library/` apply depends on who imports the
                // file: no `unknown-module` rather than a guess.
                None => Checker {
                    resolver: None,
                    ..Checker::new(file, "", Vec::new())
                },
            };
            match &root.value {
                // The entries as Ansible loads them, in implicit blocks: an
                // entry that is not a mapping is a malformed block.
                Value::Seq(_) => checker.tasks("block", root, root, false),
                // An empty file has no tasks, and only a warning.
                Value::Null => None,
                Value::Str(text) if text.is_empty() => None,
                _ if is_role_main(file.rel_path) => {
                    let section = if file.kind == FileKind::Handlers {
                        "handlers"
                    } else {
                        "tasks"
                    };
                    Some(specific(
                        root.span,
                        format!(
                            "The {section}/main.yml file for role '{}' must contain a list of tasks.",
                            file.role.unwrap_or_default()
                        ),
                    ))
                }
                _ => Some(specific(
                    root.span,
                    "included task files must contain a list of tasks".to_string(),
                )),
            }
        }
        _ => None,
    }
}

/// Every `include_tasks` (and before 25.x, `import_tasks`) whose file is
/// not there, as ansible-lint finds them: it follows the includes of playbooks and tasks files (not of a
/// handlers file), takes a free-form name only when it is one word, and
/// searches from the including file's directory and its `tasks/`, then
/// each parent up to the project. A name that leads out of the project
/// (`../x.yml` once the search is done) is not followed, nor one that is
/// templated. Returned with where it is named.
fn missing_includes(file: &LintFile) -> Vec<(Span, String)> {
    let Some(dir) = file.workspace.dir() else {
        return Vec::new();
    };
    if !matches!(file.kind, FileKind::Playbook | FileKind::Tasks) {
        return Vec::new();
    }
    crate::ansible::tasks(file)
        .into_iter()
        .filter_map(|task| {
            let action = task.action.as_ref()?;
            // Before 25.x upstream followed a playbook's imports even when
            // its syntax check had failed, so a missing import was a load
            // failure too, besides the syntax error.
            let followed = match action.short_module() {
                "include_tasks" => true,
                "import_tasks" => file.upstream < crate::upstream::Upstream::V25,
                _ => false,
            };
            if !followed {
                return None;
            }
            let value = task.get(action.module)?;
            let target = match &value.value {
                Value::Str(text) => one_word_target(text)?,
                _ => value.get("file")?.as_str()?.to_string(),
            };
            let followed = !target.is_empty()
                && !target.contains("{{")
                && !target.contains('$')
                && !Path::new(&target).is_absolute()
                && !crate::discovery::normalize(Path::new(&target)).starts_with("..");
            (followed && !include_exists(dir, &target)).then_some((value.span, target))
        })
        .collect()
}

/// The file a free-form `include_tasks: x.yml` names, as ansible-lint's
/// `tokenize` reads it: the whole string when it holds no `=` (a name
/// may have spaces), else its one word that is not `key=value`, else its
/// `file=` — unquoted, as Ansible reads the value. `None` when it names
/// nothing ansible-lint would follow.
fn one_word_target(text: &str) -> Option<String> {
    if !text.contains('=') {
        return Some(text.to_string());
    }
    let parts = crate::ansible::splitter::split_args(text)?;
    let plain: Vec<&String> = parts.iter().filter(|part| !part.contains('=')).collect();
    match plain.as_slice() {
        [one] => Some(crate::ansible::splitter::unquote(one).to_string()),
        _ => parts.iter().find_map(|part| {
            part.strip_prefix("file=")
                .map(|file| crate::ansible::splitter::unquote(file).to_string())
        }),
    }
}

/// Whether an included or imported file is there, looked for the way
/// ansible-lint looks: relative to `dir`, or to its `tasks/`, then to each
/// parent in turn. Anything that exists counts (a directory, `/dev/null`).
fn include_exists(dir: &Path, target: &str) -> bool {
    let mut base = Some(dir);
    while let Some(dir) = base {
        if dir.join(target).exists() || dir.join("tasks").join(target).exists() {
            return true;
        }
        base = dir.parent();
    }
    false
}

/// The file a static import names, as Ansible reads it: the free-form
/// string without its `key=value`s (a name may hold spaces), or `file`.
fn import_target(value: &Node) -> Option<String> {
    match &value.value {
        Value::Str(text) => crate::ansible::splitter::parse_kv(text, false)?.raw_params,
        _ => value.get("file")?.as_str().map(str::to_string),
    }
}

/// A static import of a file that is not there: Ansible cannot load the
/// playbook. `None` for a name only known at run time (templated), and
/// for a playbook a collection provides (`namespace.collection.name`,
/// with or without `.yml`).
fn missing_import(file: &LintFile, value: &Node) -> Option<SyntaxError> {
    let dir = file.workspace.dir()?;
    let target = import_target(value)?;
    let stem = target
        .strip_suffix(".yml")
        .or_else(|| target.strip_suffix(".yaml"))
        .unwrap_or(&target);
    let collection_playbook = !stem.contains('/') && stem.matches('.').count() >= 2;
    if target.is_empty()
        || target.contains("{{")
        || target.contains('$')
        || collection_playbook
        || include_exists(dir, &target)
    {
        return None;
    }
    Some(SyntaxError {
        id: "syntax-check[missing-file]",
        span: value.span,
        message: format!("Unable to retrieve file contents. Could not find or access '{target}'"),
    })
}

/// A role's `dependencies`, as `RoleMetadata` loads them.
fn role_dependencies(deps: &Node) -> Option<SyntaxError> {
    match &deps.value {
        Value::Seq(entries) => entries.iter().find_map(|entry| {
            // An entry naming only its `src` gets its name from it.
            let named_by_src = entry.as_map().is_some()
                && !entry.has("role")
                && !entry.has("name")
                && entry.has("src");
            (!named_by_src).then(|| invalid_role_definition(entry))?
        }),
        Value::Null => None,
        _ => Some(specific(
            deps.span,
            "Expected role dependencies to be a list.".to_string(),
        )),
    }
}

/// `RoleDefinition._load_role_name`: a role entry is a name, or a mapping
/// whose `role` (else `name`) is a non-empty string.
fn invalid_role_definition(entry: &Node) -> Option<SyntaxError> {
    entry.as_map()?;
    let name = entry.get("role").or_else(|| entry.get("name"));
    let named = name.and_then(Node::as_str).is_some_and(|n| !n.is_empty());
    (!named).then(|| {
        specific(
            entry.span,
            "role definitions must contain a role name".to_string(),
        )
    })
}

/// How far up a file in a role's `tasks/` or `handlers/` is from the role
/// directory (`roles/<role>/tasks/x.yml` -> `../`), where its `library/`
/// and `meta/` are; `None` outside a role, or deeper than one level.
fn role_up(rel_path: &str) -> Option<&'static str> {
    let parts: Vec<&str> = rel_path.split('/').collect();
    let n = parts.len();
    (n >= 4 && parts[n - 4] == "roles" && matches!(parts[n - 2], "tasks" | "handlers"))
        .then_some("../")
}

fn empty_playbook(span: Span) -> SyntaxError {
    SyntaxError {
        id: "syntax-check[empty-playbook]",
        span,
        message: "Empty playbook, nothing to do".to_string(),
    }
}

/// `roles/<name>/meta/main.yml`.
fn is_role_meta(rel_path: &str) -> bool {
    let parts: Vec<&str> = rel_path.split('/').collect();
    let n = parts.len();
    n >= 4
        && parts[n - 4] == "roles"
        && parts[n - 2] == "meta"
        && matches!(parts[n - 1], "main.yml" | "main.yaml")
}

/// A role's metadata attributes (`RoleMetadata.fattributes`).
const ROLE_METADATA_ATTRIBUTES: &[&str] = &[
    "allow_duplicates",
    "any_errors_fatal",
    "argument_specs",
    "become",
    "become_exe",
    "become_flags",
    "become_method",
    "become_user",
    "check_mode",
    "collections",
    "connection",
    "debugger",
    "dependencies",
    "diff",
    "environment",
    "galaxy_info",
    "ignore_errors",
    "ignore_unreachable",
    "module_defaults",
    "name",
    "no_log",
    "port",
    "remote_user",
    "run_once",
    "throttle",
    "timeout",
    "vars",
];

/// `roles/<name>/tasks/main.yml` or `.../handlers/main.yml`.
fn is_role_main(rel_path: &str) -> bool {
    let parts: Vec<&str> = rel_path.split('/').collect();
    let n = parts.len();
    n >= 4
        && parts[n - 4] == "roles"
        && matches!(parts[n - 2], "tasks" | "handlers")
        && matches!(parts[n - 1], "main.yml" | "main.yaml")
}

fn string_list(node: Option<&Node>) -> Vec<String> {
    node.and_then(Node::as_seq)
        .unwrap_or(&[])
        .iter()
        .filter_map(|n| n.as_str().map(str::to_string))
        .collect()
}

struct Checker<'a> {
    file: &'a LintFile<'a>,
    /// Where `library/` is, relative to the file: beside a playbook, one
    /// level up from a role's `tasks/`.
    up: &'static str,
    /// The `collections:` keyword in force: the play's, then a block's
    /// or a task's own, which replaces it for what is inside.
    collections: RefCell<Vec<String>>,
    /// What to resolve module names with, when that can be trusted.
    resolver: Option<&'a Collections>,
    /// Directories holding an `ansible_collections/` that Ansible adds
    /// for this playbook: the `collections/` beside it, and the
    /// collections ansible-core keeps inside itself (`ansible._protomatter`).
    local_roots: Vec<PathBuf>,
    /// Whether the tasks being checked are handlers, which Ansible loads
    /// with a few rules of their own.
    handlers: std::cell::Cell<bool>,
    /// The roles the plays so far use. Ansible adds each one's
    /// `library/` and `action_plugins/` when it loads the role, before
    /// the play's tasks, and keeps them for the rest of the playbook.
    role_dirs: Vec<PathBuf>,
}

impl<'a> Checker<'a> {
    fn new(file: &'a LintFile<'a>, up: &'static str, collections: Vec<String>) -> Self {
        // Without ansible-core there is nothing to resolve against, and
        // with a custom module path there is somewhere alint does not
        // look: either way, no `unknown-module`.
        let resolver = file
            .collections
            .filter(|c| c.has_core() && !c.has_custom_library());
        let mut local_roots = Vec::new();
        if let (Some(dir), true) = (file.workspace.dir(), up.is_empty()) {
            local_roots.push(dir.join("collections"));
        }
        if let Some(core) = resolver.and_then(|r| r.core_dir()) {
            local_roots.push(core.join("_internal"));
        }
        Checker {
            file,
            up,
            collections: RefCell::new(collections),
            resolver,
            local_roots,
            role_dirs: Vec::new(),
            handlers: std::cell::Cell::new(file.kind == FileKind::Handlers),
        }
    }

    /// The play keywords Ansible refuses a value of the wrong shape for
    /// while it loads the play: `roles`, `tags`, `vars_prompt`,
    /// `gather_subset`, `validate_argspec` and `vars_files`.
    fn play_keywords(&self, play: &Node) -> Option<SyntaxError> {
        let since_2_19 = self.file.upstream >= crate::upstream::Upstream::V25;
        if let Some(roles) = play.get("roles") {
            if !matches!(roles.value, Value::Seq(_) | Value::Null) {
                return Some(specific(
                    roles.span,
                    format!(
                        "A malformed role declaration was encountered: ds ({}) should be a list but was a <class '{}'>",
                        roles.as_str().map_or_else(|| repr(roles), str::to_string),
                        class_of(roles)
                    ),
                ));
            }
        }
        if let Some(found) = tags_error(play) {
            return Some(found);
        }
        for prompt in play
            .get("vars_prompt")
            .and_then(Node::as_seq)
            .unwrap_or(&[])
        {
            let Some(entries) = prompt.as_map() else {
                continue;
            };
            if !prompt.has("name") {
                return Some(specific(
                    prompt.span,
                    "Invalid vars_prompt data structure, missing 'name' key".to_string(),
                ));
            }
            if let Some(key) = entries.iter().find_map(|(k, _)| {
                k.as_str()
                    .filter(|name| !VARS_PROMPT_KEYS.contains(name))
                    .map(|name| (k, name))
            }) {
                return Some(specific(
                    key.0.span,
                    format!(
                        "Invalid vars_prompt data structure, found unsupported key '{}'",
                        key.1
                    ),
                ));
            }
        }
        if let Some(item) = play
            .get("gather_subset")
            .and_then(Node::as_seq)
            .and_then(|items| items.iter().find(|item| item.as_str().is_none()))
        {
            let message = if since_2_19 {
                format!(
                    "Error processing keyword 'gather_subset': Keyword 'gather_subset' items must be of type 'str', not '{}'.",
                    class_of(item)
                )
            } else {
                format!(
                    "the field 'gather_subset' should be a list of (<class 'str'>,), but the item '{}' is a <class '{}'>",
                    repr(item),
                    class_of(item)
                )
            };
            return Some(specific(item.span, message));
        }
        if let Some(value) = play.get("validate_argspec") {
            if !matches!(value.value, Value::Bool(_) | Value::Str(_) | Value::Null) {
                return Some(specific(
                    value.span,
                    format!(
                        "Error processing keyword 'validate_argspec': validate_argspec must be a boolean or string, not <class '{}'>",
                        class_of(value)
                    ),
                ));
            }
        }
        let vars_files = play.get("vars_files")?;
        let entries: Vec<&Node> = match &vars_files.value {
            Value::Null => return None,
            Value::Seq(items) => items.iter().collect(),
            _ => vec![vars_files],
        };
        // Each entry is a file, or a list of files to take the first of.
        let bad = entries.into_iter().find_map(|entry| match &entry.value {
            Value::Seq(choices) => choices.iter().find(|choice| choice.as_str().is_none()),
            Value::Str(_) => None,
            _ => Some(entry),
        })?;
        let message = if since_2_19 {
            format!("Invalid `vars_files` value of type '{}'.", class_of(bad))
        } else {
            format!("Invalid vars_files entry found: {}", repr(bad))
        };
        Some(specific(bad.span, message))
    }

    /// What `PlaybookInclude` checks of an `import_playbook` entry before
    /// it reads the file: since ansible-core 2.19 (ansible-lint 25.x),
    /// that it is spelled once; then that it has no key a play import
    /// does not take.
    fn playbook_include(&self, entries: &[(Node, Node)]) -> Option<SyntaxError> {
        let spellings: Vec<&Node> = entries
            .iter()
            .map(|(k, _)| k)
            .filter(|k| {
                k.as_str()
                    .is_some_and(|name| IMPORT_PLAYBOOK.contains(&name))
            })
            .collect();
        if let ([first, second, ..], true) = (
            spellings.as_slice(),
            self.file.upstream >= crate::upstream::Upstream::V25,
        ) {
            return Some(specific(
                second.span,
                format!(
                    "Found conflicting import_playbook actions: {}, {}",
                    first.as_str().unwrap_or_default(),
                    second.as_str().unwrap_or_default()
                ),
            ));
        }
        entries.iter().find_map(|(key, _)| {
            let name = key.as_str()?;
            (!PLAYBOOK_INCLUDE_ATTRIBUTES.contains(&name) && !IMPORT_PLAYBOOK.contains(&name)).then(
                || {
                    specific(
                        key.span,
                        format!("'{name}' is not a valid attribute for a PlaybookInclude"),
                    )
                },
            )
        })
    }

    /// Put a block's or a task's own `collections:` in force, returning
    /// the list it replaces so that the caller can restore it.
    fn own_collections(&self, node: &Node) -> Option<Vec<String>> {
        let own = node.get("collections")?;
        Some(self.collections.replace(string_list(Some(own))))
    }

    /// Remember the roles a play names, the way Ansible looks them up
    /// beside the playbook: `roles/<name>`, or the name as a path.
    fn add_roles(&mut self, play: &Node) {
        let Some(dir) = self.file.workspace.dir() else {
            return;
        };
        for entry in play.get("roles").and_then(Node::as_seq).unwrap_or(&[]) {
            let name = entry
                .as_str()
                .or_else(|| entry.get("role").and_then(Node::as_str))
                .or_else(|| entry.get("name").and_then(Node::as_str));
            let Some(name) = name.filter(|n| !n.contains("{{")) else {
                continue;
            };
            if let Some(found) = [dir.join("roles").join(name), dir.join(name)]
                .into_iter()
                .find(|candidate| candidate.is_dir())
            {
                self.role_dirs.push(found);
            }
        }
    }

    /// Whether a collection Ansible adds for this playbook (see
    /// `local_roots`) has the plugin `name` (`namespace.collection.rest`)
    /// as a module or an action, or routes it somewhere.
    fn local_collection_has(&self, name: &str) -> bool {
        let mut parts = name.splitn(3, '.');
        let (Some(namespace), Some(collection), Some(rest)) =
            (parts.next(), parts.next(), parts.next())
        else {
            return false;
        };
        self.local_roots.iter().any(|root| {
            let dir = root
                .join("ansible_collections")
                .join(namespace)
                .join(collection);
            if !dir.is_dir() {
                return false;
            }
            let path = rest.replace('.', "/");
            ["", ".py", ".ps1", ".sh"]
                .iter()
                .any(|ext| dir.join(format!("plugins/modules/{path}{ext}")).is_file())
                || dir.join(format!("plugins/action/{path}.py")).is_file()
                || std::fs::read_to_string(dir.join("meta/runtime.yml")).is_ok_and(|runtime| {
                    runtime
                        .lines()
                        .any(|line| line.trim_end().trim_start() == format!("{rest}:"))
                })
        })
    }

    /// Whether a `library/` or `action_plugins/` Ansible adds for this
    /// playbook has the module or action `name`.
    fn local_plugin_has(&self, name: &str) -> bool {
        let up = self.up;
        let has = |rel: String| self.file.workspace.has_file(&rel);
        let in_dir = |dir: &Path| {
            ["", ".py", ".ps1", ".sh"]
                .iter()
                .any(|ext| dir.join(format!("library/{name}{ext}")).is_file())
                || dir.join(format!("action_plugins/{name}.py")).is_file()
        };
        ["", ".py", ".ps1", ".sh"]
            .iter()
            .any(|ext| has(format!("{up}library/{name}{ext}")))
            || has(format!("{up}action_plugins/{name}.py"))
            || self.role_dirs.iter().any(|dir| in_dir(dir))
    }

    fn playbook(&mut self, root: &Node) -> Option<SyntaxError> {
        match &root.value {
            Value::Null => {
                return Some(empty_playbook(Span::point(crate::yaml::Pos {
                    line: 1,
                    col: 0,
                })))
            }
            Value::Seq(plays) if plays.is_empty() => return Some(empty_playbook(root.span)),
            _ => {}
        }
        let Some(plays) = root.as_seq() else {
            return Some(specific(
                root.span,
                format!(
                    "A playbook must be a list of plays, got a <class '{}'> instead",
                    class_of(root)
                ),
            ));
        };
        for play in plays {
            let Some(entries) = play.as_map() else {
                return Some(specific(
                    play.span,
                    "playbook entries must be either valid plays or 'import_playbook' statements"
                        .to_string(),
                ));
            };
            if let Some(value) = IMPORT_PLAYBOOK.iter().find_map(|key| play.get(key)) {
                if let Some(found) = self.playbook_include(entries) {
                    return Some(found);
                }
                if matches!(value.value, Value::Seq(_) | Value::Map(_)) {
                    return Some(specific(
                        value.span,
                        format!(
                            "The field 'import_playbook' is supposed to be a string type, however the incoming data structure is a <class '{}'>",
                            class_of(value)
                        ),
                    ));
                }
                if let Some(found) = missing_import(self.file, value) {
                    return Some(found);
                }
                continue;
            }
            // `user` is the old spelling of `remote_user`, and Ansible
            // refuses both together before it looks at anything else.
            if let (Some((user, _)), true) = (play.entry("user"), play.has("remote_user")) {
                return Some(specific(
                    user.span,
                    "both 'user' and 'remote_user' are set for this play. The use of 'user' is deprecated, and should be removed".to_string(),
                ));
            }
            for (key, _) in entries {
                let Some(name) = key.as_str() else { continue };
                // `validate_argspec` came with ansible-core 2.20.
                let known = PLAY_ATTRIBUTES.contains(&name)
                    && (name != "validate_argspec"
                        || self.file.upstream >= crate::upstream::Upstream::V25);
                if !known {
                    return Some(specific(
                        key.span,
                        format!("'{name}' is not a valid attribute for a Play"),
                    ));
                }
            }
            if let Some(found) = play
                .entry("vars")
                .and_then(|(k, v)| check_vars("Play", k, v))
            {
                return Some(found);
            }
            if let Some(found) = self.play_keywords(play) {
                return Some(found);
            }
            if let Some(found) = play
                .get("roles")
                .and_then(Node::as_seq)
                .and_then(|roles| roles.iter().find_map(invalid_role_definition))
            {
                return Some(found);
            }
            self.collections = RefCell::new(string_list(play.get("collections")));
            self.add_roles(play);
            for section in ["pre_tasks", "tasks", "post_tasks", "handlers"] {
                if let Some(found) = play.entry(section).and_then(|(k, v)| {
                    self.handlers.set(section == "handlers");
                    self.tasks(section, k, v, false)
                }) {
                    return Some(found);
                }
            }
        }
        None
    }

    /// A task list (`tasks:`, or a block's `block:`), and every task in it.
    fn tasks(
        &self,
        section: &str,
        key: &Node,
        value: &Node,
        in_block: bool,
    ) -> Option<SyntaxError> {
        let items = match &value.value {
            Value::Seq(items) => items,
            Value::Null => return None,
            _ if in_block => {
                // Upstream tags this one `malformed`; rescue and always
                // stay `specific`, as its pattern only knows `block`.
                let id = if section == "block" {
                    "syntax-check[malformed]"
                } else {
                    "syntax-check[specific]"
                };
                return Some(SyntaxError {
                    id,
                    span: key.span,
                    message: format!(
                        "A malformed block was encountered while loading {section}: The ds ({}) should be a list but was a <class '{}'>",
                        repr(value),
                        class_of(value)
                    ),
                });
            }
            _ => {
                return Some(specific(
                    key.span,
                    format!(
                        "A malformed block was encountered while loading {section}: {} should be a list or None but is <class '{}'>",
                        repr(value),
                        class_of(value)
                    ),
                ))
            }
        };
        // Tasks outside a block are given an implicit one, whose loading
        // is where an entry that is not a mapping fails. An empty entry
        // (`-` alone) is skipped there, and ends the implicit block; inside
        // a block's own list every entry has to be a task.
        let skipped = |item: &Node| !in_block && matches!(item.value, Value::Null);
        let boundary = |item: &Node| item.has("block") || skipped(item);
        if let Some(bad) = items
            .iter()
            .position(|item| item.as_map().is_none() && !skipped(item))
        {
            let start = items[..bad].iter().rposition(boundary).map_or(0, |i| i + 1);
            let end = items[bad..]
                .iter()
                .position(boundary)
                .map_or(items.len(), |i| bad + i);
            let group: Vec<String> = items[start..end].iter().map(repr).collect();
            if let Some(found) = items[..bad].iter().find_map(|task| self.task(task)) {
                return Some(found);
            }
            // An empty entry has no position of its own (the parser places
            // it at the next token), so the list it is in stands for it.
            let span = if matches!(items[bad].value, Value::Null) {
                key.span
            } else {
                items[bad].span
            };
            return Some(SyntaxError {
                id: "syntax-check[malformed]",
                span,
                message: format!(
                    "A malformed block was encountered while loading block: The ds ([{}]) should be a dict but was a <class 'list'>",
                    group.join(", ")
                ),
            });
        }
        items.iter().find_map(|task| {
            // A block in a block's own list, among handlers.
            if in_block && self.handlers.get() && task.has("block") {
                return Some(specific(
                    task.span,
                    "Using a block as a handler is not supported.".to_string(),
                ));
            }
            self.task(task)
        })
    }

    fn task(&self, task: &Node) -> Option<SyntaxError> {
        let entries = task.as_map()?;
        if task.has("block") {
            for (key, _) in entries {
                let Some(name) = key.as_str() else { continue };
                if !BLOCK_ATTRIBUTES.contains(&name) {
                    return Some(specific(
                        key.span,
                        format!("'{name}' is not a valid attribute for a Block"),
                    ));
                }
            }
            if let Some(found) = task
                .entry("vars")
                .and_then(|(k, v)| check_vars("Block", k, v))
            {
                return Some(found);
            }
            if let Some(found) = tags_error(task) {
                return Some(found);
            }
            let inherited = self.own_collections(task);
            let found = ["block", "rescue", "always"].iter().find_map(|section| {
                task.entry(section)
                    .and_then(|(k, v)| self.tasks(section, k, v, true))
            });
            if let Some(inherited) = inherited {
                self.collections.replace(inherited);
            }
            return found;
        }
        // The action first, as Ansible parses it before the keywords.
        let inherited = self.own_collections(task);
        let found = self.action(task);
        if let Some(inherited) = inherited {
            self.collections.replace(inherited);
        }
        if found.is_some() {
            return found;
        }
        if let Some(found) = task
            .entry("vars")
            .and_then(|(k, v)| check_vars("Task", k, v))
        {
            return Some(found);
        }
        if let Some(found) = tags_error(task) {
            return Some(found);
        }
        if let Some(register) = task.get("register") {
            let names: Vec<&Node> = match &register.value {
                Value::Map(entries) => entries.iter().map(|(k, _)| k).collect(),
                _ => vec![register],
            };
            if let Some(found) = names.into_iter().find_map(invalid_name) {
                return Some(found);
            }
        }
        let loop_control = task.get("loop_control");
        ["loop_var", "index_var"].iter().find_map(|field| {
            loop_control
                .and_then(|lc| lc.get(field))
                .and_then(invalid_name)
        })
    }

    /// Ansible's `ModuleArgsParser`: the task's action must be something
    /// installed and not removed; then an include's own checks.
    fn action(&self, task: &Node) -> Option<SyntaxError> {
        let candidates: Vec<(&Node, &Node, &str)> = task
            .as_map()?
            .iter()
            .filter_map(|(k, v)| k.as_str().map(|name| (k, v, name)))
            .filter(|(_, _, name)| !TASK_KEYWORDS.contains(name) && !name.starts_with("with_"))
            .collect();
        // Ansible loads a task list parsing each task without looking its
        // action up (`skip_action_validation`): every key that is not a
        // keyword is taken for the action then, so two of them conflict
        // whether or not anything installed answers to either — a stray
        // `changed:` beside `shell:`, a long-removed keyword such as
        // `first_available_file` beside `template:`.
        let old_style = ["action", "local_action"]
            .iter()
            .find_map(|key| task.get(key))
            .and_then(action_name);
        if let Some(action) = &old_style {
            if let Some(&(key, _, name)) = candidates.first() {
                return Some(specific(
                    key.span,
                    format!("conflicting action statements: {action}, {name}"),
                ));
            }
        }
        if let [(_, _, first), (second, _, name), ..] = candidates.as_slice() {
            return Some(specific(
                second.span,
                format!("conflicting action statements: {first}, {name}"),
            ));
        }
        if task.has("action") || task.has("local_action") {
            return None;
        }
        let Some(&(first_key, _, first)) = candidates.first() else {
            return Some(specific(
                task.span,
                "no module/action detected in task.".to_string(),
            ));
        };
        // A removed plugin is an error the moment Ansible looks it up.
        for &(key, _, name) in &candidates {
            let removed = match self.resolver {
                Some(resolver) => resolver.removed_message(name),
                // Without ansible-core to ask, the one removal everyone
                // still meets.
                None => REMOVED_INCLUDE.contains(&name).then(|| {
                    "The 'ansible.builtin.include' action plugin has been removed. Use include_tasks or import_tasks instead. This feature was removed from ansible-core in a release after 2023-05-16.".to_string()
                }),
            };
            if let Some(message) = removed {
                return Some(specific(key.span, message));
            }
        }
        if let Some(resolver) = self.resolver {
            if !candidates
                .iter()
                .any(|(_, _, name)| self.resolves(resolver, name))
            {
                return Some(SyntaxError {
                    id: "syntax-check[unknown-module]",
                    span: first_key.span,
                    message: format!(
                        "couldn't resolve module/action '{first}'. This often indicates a misspelling, missing collection, or incorrect module path."
                    ),
                });
            }
        }
        if let Some(found) = candidates.iter().find_map(|&(key, value, name)| {
            include_error(task, key, value, name, self.handlers.get())
                .or_else(|| role_include_error(task, key, value, name, self.file.upstream))
        }) {
            return Some(found);
        }
        candidates.iter().find_map(|&(_, value, name)| {
            let short = name
                .strip_prefix("ansible.builtin.")
                .or_else(|| name.strip_prefix("ansible.legacy."))
                .unwrap_or(name);
            if short != "import_tasks" {
                return None;
            }
            missing_import(self.file, value)
        })
    }

    fn resolves(&self, resolver: &Collections, name: &str) -> bool {
        let short = name
            .strip_prefix("ansible.builtin.")
            .or_else(|| name.strip_prefix("ansible.legacy."))
            .unwrap_or(name);
        if BUILTIN_TASKS.contains(&name)
            || resolver.is_builtin_task(short)
            || name.contains("{{")
            || self.file.options.mock_modules.iter().any(|m| m == name)
            || resolver.resolve_action(name).is_some()
        {
            return true;
        }
        // ansible-core's routing table may send the name to a collection
        // that only this playbook's `collections/` has.
        if !short.contains('.')
            && resolver
                .builtin_redirect(short)
                .is_some_and(|target| self.local_collection_has(&target))
        {
            return true;
        }
        // `ansible.legacy.` is the module path itself: what a short name
        // finds in `library/`, without the play's `collections:`.
        if let Some(legacy) = name.strip_prefix("ansible.legacy.") {
            return self.local_plugin_has(legacy) || resolver.library_has(legacy);
        }
        if name.contains('.') {
            return self.local_collection_has(name);
        }
        // A play's `collections:`, then the `library/` and
        // `action_plugins/` Ansible adds for the playbook.
        self.collections.borrow().iter().any(|collection| {
            let qualified = format!("{collection}.{name}");
            resolver.resolve_action(&qualified).is_some() || self.local_collection_has(&qualified)
        }) || self.local_plugin_has(name)
            || resolver.library_has(name)
    }
}

/// The action an `action:` or `local_action:` names, as Ansible's
/// parser reports it: the first word of the string form, or the
/// mapping's `module`.
fn action_name(value: &Node) -> Option<String> {
    match &value.value {
        Value::Str(text) => text.split_whitespace().next().map(str::to_string),
        Value::Map(_) => value
            .get("module")
            .and_then(Node::as_str)
            .map(str::to_string),
        _ => None,
    }
}

/// What `TaskInclude` checks of an `include_tasks`, `import_tasks` or
/// `include_role` task: its keywords, and its options.
fn include_error(
    task: &Node,
    key: &Node,
    value: &Node,
    action: &str,
    handlers: bool,
) -> Option<SyntaxError> {
    let short = action
        .strip_prefix("ansible.builtin.")
        .or_else(|| action.strip_prefix("ansible.legacy."))
        .unwrap_or(action);
    // A role cannot be a handler; an include of tasks can, and may then
    // `listen` (`HandlerTaskInclude`).
    if handlers && matches!(short, "include_role" | "import_role") {
        return Some(specific(
            key.span,
            format!("Using '{action}' as a handler is not supported."),
        ));
    }
    if !matches!(short, "include_tasks" | "import_tasks" | "include_role") {
        return None;
    }
    if short != "import_tasks" {
        let class = if short == "include_role" {
            "IncludeRole"
        } else {
            "TaskInclude"
        };
        for (k, _) in task.as_map()? {
            let Some(name) = k.as_str() else { continue };
            // A task keyword it does not take; loops are fine.
            if TASK_KEYWORDS.contains(&name)
                && !INCLUDE_KEYWORDS.contains(&name)
                && !(handlers && name == "listen")
                && !name.starts_with("with_")
            {
                return Some(specific(
                    k.span,
                    format!("'{name}' is not a valid attribute for a {class}"),
                ));
            }
        }
    }
    if short == "include_role" {
        return None;
    }
    // The options: the action's own mapping or `key=value`s (a bare file
    // name is `_raw_params`), and the task's `args:`.
    let mut options: Vec<(String, Option<&Node>)> = Vec::new();
    match &value.value {
        Value::Map(entries) => {
            options.extend(
                entries
                    .iter()
                    .filter_map(|(k, v)| Some((k.as_str()?.to_string(), Some(v)))),
            );
        }
        Value::Str(text) => {
            if let Some(parsed) = crate::ansible::splitter::parse_kv(text, false) {
                options.extend(parsed.pairs.into_iter().map(|(k, _)| (k, None)));
            }
        }
        _ => {}
    }
    if let Some(args) = task.get("args").and_then(Node::as_map) {
        options.extend(
            args.iter()
                .filter_map(|(k, v)| Some((k.as_str()?.to_string(), Some(v)))),
        );
    }
    let bad: Vec<&str> = options
        .iter()
        .map(|(name, _)| name.as_str())
        .filter(|name| !matches!(*name, "file" | "_raw_params" | "apply"))
        .collect();
    if !bad.is_empty() {
        return Some(specific(
            key.span,
            format!("Invalid options for {action}: {}", bad.join(",")),
        ));
    }
    // The file to include: a bare argument, or a non-empty `file`.
    let kv = match &value.value {
        Value::Str(text) => crate::ansible::splitter::parse_kv(text, false),
        _ => None,
    };
    let has_file = kv.as_ref().is_some_and(|parsed| {
        parsed
            .raw_params
            .as_deref()
            .is_some_and(|raw| !raw.is_empty())
    }) || kv.as_ref().is_some_and(|parsed| {
        parsed
            .pairs
            .iter()
            .any(|(k, v)| k == "file" && !v.is_empty())
    }) || options
        .iter()
        .any(|(name, v)| name == "file" && v.and_then(Node::as_str).is_some_and(|f| !f.is_empty()));
    if !has_file {
        return Some(SyntaxError {
            id: "syntax-check[no-file]",
            span: key.span,
            message: format!("No file specified for {action}"),
        });
    }
    match options
        .iter()
        .find(|(name, _)| name == "apply")
        .map(|(_, v)| *v)
    {
        Some(_) if short == "import_tasks" => Some(specific(
            key.span,
            format!("Invalid options for {action}: apply"),
        )),
        Some(Some(node)) if node.as_map().is_none() => Some(specific(
            key.span,
            format!(
                "Expected a dict for apply but got <class '{}'> instead",
                class_of(node)
            ),
        )),
        _ => None,
    }
}

/// What `IncludeRole.load` checks of an `include_role` or `import_role`:
/// a role to name, no option it does not know, `*_from` given as text,
/// and `apply` and `rescuable` only where they apply (an include; a
/// `rescuable` only since ansible-core 2.22).
fn role_include_error(
    task: &Node,
    key: &Node,
    value: &Node,
    action: &str,
    upstream: crate::upstream::Upstream,
) -> Option<SyntaxError> {
    let short = action
        .strip_prefix("ansible.builtin.")
        .or_else(|| action.strip_prefix("ansible.legacy."))
        .unwrap_or(action);
    let include = match short {
        "include_role" => true,
        "import_role" => false,
        _ => return None,
    };
    // The options: the action's mapping or `key=value`s, and `args:`.
    let mut options: Vec<(String, Option<&Node>)> = Vec::new();
    match &value.value {
        Value::Map(entries) => options.extend(
            entries
                .iter()
                .filter_map(|(k, v)| Some((k.as_str()?.to_string(), Some(v)))),
        ),
        Value::Str(text) => {
            if let Some(parsed) = crate::ansible::splitter::parse_kv(text, false) {
                options.extend(parsed.pairs.into_iter().map(|(k, _)| (k, None)));
            }
        }
        _ => {}
    }
    if let Some(args) = task.get("args").and_then(Node::as_map) {
        options.extend(
            args.iter()
                .filter_map(|(k, v)| Some((k.as_str()?.to_string(), Some(v)))),
        );
    }
    let option = |name: &str| options.iter().find(|(n, _)| n == name);
    if option("name").is_none() && option("role").is_none() {
        return Some(specific(
            key.span,
            format!("'name' is a required field for {action}."),
        ));
    }
    let rescuable_known = upstream >= crate::upstream::Upstream::Latest;
    let bad: Vec<&str> = options
        .iter()
        .map(|(name, _)| name.as_str())
        .filter(|name| {
            !matches!(
                *name,
                "name"
                    | "role"
                    | "tasks_from"
                    | "vars_from"
                    | "defaults_from"
                    | "handlers_from"
                    | "apply"
                    | "public"
                    | "allow_duplicates"
                    | "rolespec_validate"
            ) && !(*name == "rescuable" && rescuable_known)
        })
        .collect();
    if !bad.is_empty() {
        return Some(specific(
            key.span,
            format!("Invalid options for {action}: {}", bad.join(",")),
        ));
    }
    for (name, node) in &options {
        if let (true, Some(node)) = (name.ends_with("_from"), node) {
            if node.as_str().is_none() {
                return Some(specific(
                    node.span,
                    format!(
                        "Expected a string for {name} but got <class '{}'> instead",
                        class_of(node)
                    ),
                ));
            }
        }
    }
    let truthy = |node: Option<&Node>| node.is_some_and(Node::py_truthy);
    if let Some((_, apply)) = option("apply") {
        if !include && apply.map_or(true, Node::py_truthy) {
            return Some(specific(
                key.span,
                format!("Invalid options for {action}: apply"),
            ));
        }
        if let Some(apply) = apply.filter(|a| a.py_truthy() && a.as_map().is_none()) {
            return Some(specific(
                apply.span,
                format!(
                    "Expected a dict for apply but got <class '{}'> instead",
                    class_of(apply)
                ),
            ));
        }
    }
    if let Some((_, rescuable)) = option("rescuable") {
        if !include && (rescuable.is_none() || truthy(*rescuable)) {
            return Some(specific(
                key.span,
                format!("Invalid options for {action}: rescuable"),
            ));
        }
    }
    None
}

fn specific(span: Span, message: String) -> SyntaxError {
    SyntaxError {
        id: "syntax-check[specific]",
        span,
        message,
    }
}

/// Python's `type()` of a value, as Ansible's messages print it.
fn class_of(value: &Node) -> &'static str {
    match &value.value {
        Value::Map(_) => "dict",
        Value::Seq(_) => "list",
        Value::Str(_) => "str",
        Value::Int(_) => "int",
        Value::Float(_) => "float",
        Value::Bool(_) => "bool",
        Value::Null => "NoneType",
    }
}

fn repr(value: &Node) -> String {
    J::from_node(value).map_or_else(String::new, |v| v.repr())
}

/// `vars` must be a mapping of valid names.
fn check_vars(class: &str, key: &Node, value: &Node) -> Option<SyntaxError> {
    match &value.value {
        Value::Map(entries) => entries.iter().map(|(k, _)| k).find_map(invalid_name),
        Value::Null => None,
        _ => Some(specific(
            key.span,
            format!("Vars in a {class} must be specified as a dictionary."),
        )),
    }
}

/// Ansible's `validate_variable_name`: an ASCII Python identifier that
/// is not one of Jinja's keywords.
fn invalid_name(name: &Node) -> Option<SyntaxError> {
    let text = match &name.value {
        Value::Str(s) => s.as_str(),
        _ => {
            return Some(specific(
                name.span,
                format!(
                    "Invalid variable name {} of type '{}'.",
                    py_str_repr(name),
                    class_of(name)
                ),
            ))
        }
    };
    let jinja_keyword = matches!(
        text,
        "true" | "false" | "none" | "True" | "False" | "None" | "not"
    );
    if is_identifier(text) && !jinja_keyword {
        return None;
    }
    Some(specific(
        name.span,
        format!("Invalid variable name {}.", py_str_repr(name)),
    ))
}

/// `repr(str(value))`, as `validate_variable_name` names a key.
fn py_str_repr(name: &Node) -> String {
    let text = match &name.value {
        Value::Str(s) => s.clone(),
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        _ => repr(name),
    };
    crate::rules::schema::json::str_repr(&text)
}

/// `str.isidentifier() and str.isascii()`. (Python keywords are valid
/// identifiers to `isidentifier`, so `class` passes.)
fn is_identifier(text: &str) -> bool {
    let mut chars = text.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use crate::rules::testutil::{default_config, lint_with_config};

    fn found_in(path: &str, src: &str) -> Vec<(String, u32)> {
        lint_with_config(path, src, &default_config())
            .into_iter()
            .filter(|(id, _)| id.starts_with("syntax-check"))
            .collect()
    }

    fn found(src: &str) -> Vec<(String, u32)> {
        found_in("site.yml", src)
    }

    fn one(id: &str, line: u32) -> Vec<(String, u32)> {
        vec![(id.to_string(), line)]
    }

    #[test]
    fn a_task_list_written_as_a_mapping_is_reported() {
        let src = "---\n- name: P\n  hosts: all\n  tasks:\n    name: Not a list\n    ansible.builtin.debug:\n      msg: hi\n";
        assert_eq!(found(src), one("syntax-check[specific]", 4));
        let nested = "---\n- name: P\n  hosts: all\n  tasks:\n    - name: B\n      block:\n        name: Inner\n";
        assert_eq!(found(nested), one("syntax-check[malformed]", 6));
        assert!(found("---\n- name: P\n  hosts: all\n  tasks:\n  handlers: []\n").is_empty());
        // Only the first one: Ansible stops there.
        let two = "---\n- name: P\n  hosts: all\n  tasks: {}\n  handlers: x\n";
        assert_eq!(found(two), one("syntax-check[specific]", 4));
        assert_eq!(
            found_in("playbooks/vars.yml", "---\nnot_a: playbook\n"),
            one("syntax-check[specific]", 2)
        );
    }

    #[test]
    fn plays_tasks_and_variables_ansible_refuses() {
        assert_eq!(
            found("---\n- name: P\n  hosts: all\n  hostz: x\n"),
            one("syntax-check[specific]", 4)
        );
        assert!(found("---\n- name: P\n  hosts: all\n  user: root\n").is_empty());
        assert!(found("---\n- ansible.builtin.import_playbook: other.yml\n  when: x\n").is_empty());
        assert_eq!(
            found("---\n- name: P\n  hosts: all\n  vars:\n    accent_é: 1\n"),
            one("syntax-check[specific]", 5)
        );
        assert_eq!(
            found("---\n- name: P\n  hosts: all\n  vars:\n    - a: 1\n"),
            one("syntax-check[specific]", 4)
        );
        let task =
            |body: &str| format!("---\n- name: P\n  hosts: all\n  tasks:\n    - name: T\n{body}");
        assert_eq!(
            found(&task("      include: x.yml\n")),
            one("syntax-check[specific]", 6)
        );
        assert_eq!(
            found(&task(
                "      ansible.builtin.command: \"true\"\n      register: true\n"
            )),
            one("syntax-check[specific]", 7)
        );
        assert!(found(&task(
            "      ansible.builtin.command: \"true\"\n      register: class\n"
        ))
        .is_empty());
        assert_eq!(
            found(&task("      when: x\n")),
            one("syntax-check[specific]", 5)
        );
        // A tasks file is checked only as a role's main tasks file (or
        // one imported statically, which discovery decides)...
        assert!(found_in("tasks/other.yml", "- include: x.yml\n").is_empty());
        assert_eq!(
            found_in("roles/r/tasks/main.yml", "- include: x.yml\n"),
            one("syntax-check[specific]", 1)
        );
        // ...or any of them under `--extra`.
        let mut extra = default_config();
        extra.extra_checks = true;
        let delegated =
            "- name: T\n  ansible.builtin.include_role:\n    name: r\n  delegate_to: x\n";
        assert_eq!(
            lint_with_config("tasks/other.yml", delegated, &extra)
                .into_iter()
                .filter(|(id, _)| id.starts_with("syntax-check"))
                .collect::<Vec<_>>(),
            one("syntax-check[specific]", 4)
        );
    }

    #[test]
    fn role_definitions_must_name_a_role() {
        let meta = |deps: &str| found_in("roles/r/meta/main.yml", &format!("---\n{deps}"));
        for deps in [
            "dependencies:\n  - web:\n",
            "dependencies:\n  - role: 5\n",
            "dependencies:\n  - name: ''\n",
            "dependencies:\n  - version: '1.0'\n",
        ] {
            assert_eq!(meta(deps), one("syntax-check[specific]", 3), "{deps}");
        }
        assert_eq!(
            meta("dependencies: web\n"),
            one("syntax-check[specific]", 2)
        );
        for deps in [
            "dependencies:\n  - web\n  - name: web\n  - role: web\n    vars:\n      a: 1\n",
            // Its name comes from its source.
            "dependencies:\n  - src: git+https://example.com/web.git\n",
            "dependencies: []\n",
            "dependencies:\n",
        ] {
            assert!(meta(deps).is_empty(), "{deps}");
        }
        let play = |roles: &str| found(&format!("---\n- name: P\n  hosts: all\n  roles:\n{roles}"));
        assert_eq!(play("    - foo: bar\n"), one("syntax-check[specific]", 5));
        assert!(play("    - web\n    - role: web\n      when: x\n").is_empty());
    }

    /// Handlers load with rules of their own (verified against
    /// ansible-core 2.16 and 2.22): an include of tasks may `listen`, a
    /// role cannot be a handler, nor a block inside a block.
    #[test]
    fn handlers_have_rules_of_their_own() {
        let handlers = |body: &str| format!("---\n- name: P\n  hosts: all\n  handlers:\n{body}");
        let listen = "    - name: I\n      ansible.builtin.include_tasks:\n        file: x.yml\n      listen: restart\n";
        assert!(found(&handlers(listen)).is_empty());
        assert!(found_in("roles/web/handlers/main.yml", &listen.replace("    ", "")).is_empty());
        // Among tasks, `listen` is still no include keyword.
        let as_task = format!("---\n- name: P\n  hosts: all\n  tasks:\n{listen}");
        assert_eq!(found(&as_task), one("syntax-check[specific]", 8));
        assert_eq!(
            found(&handlers(
                "    - name: R\n      ansible.builtin.include_role:\n        name: web\n"
            )),
            one("syntax-check[specific]", 6)
        );
        let nested = "    - name: B\n      block:\n        - name: Inner\n          block:\n            - ansible.builtin.debug:\n";
        assert_eq!(found(&handlers(nested)), one("syntax-check[specific]", 7));
        // A block directly among handlers is fine.
        assert!(found(&handlers(
            "    - name: B\n      block:\n        - ansible.builtin.debug:\n"
        ))
        .is_empty());
    }

    /// `-` alone in a task list is skipped by Ansible, and ends the
    /// implicit block the tasks around it are loaded in; in a block's own
    /// list it is a malformed block. Verified against ansible-core 2.16
    /// and 2.22.
    #[test]
    fn an_empty_task_is_skipped_outside_a_block() {
        let play = |tasks: &str| format!("---\n- name: P\n  hosts: all\n  tasks:\n{tasks}");
        assert!(found(&play(
            "    -\n    - name: A\n      ansible.builtin.debug:\n    -\n"
        ))
        .is_empty());
        assert!(found_in(
            "roles/web/tasks/main.yml",
            "---\n-\n- name: A\n  ansible.builtin.debug:\n"
        )
        .is_empty());
        assert_eq!(
            found(&play(
                "    - name: B\n      block:\n        -\n        - ansible.builtin.debug:\n"
            )),
            one("syntax-check[malformed]", 6)
        );
        // The message lists the implicit block the bad entry is in, which
        // an empty entry ends.
        let message = crate::rules::testutil::lint_messages(
            "site.yml",
            &play("    - name: A\n      ansible.builtin.debug:\n    -\n    - 1\n"),
            &crate::rules::testutil::default_config(),
        )
        .into_iter()
        .find(|(id, _)| id.starts_with("syntax-check"))
        .map(|(_, message)| message);
        assert_eq!(
            message.as_deref(),
            Some("A malformed block was encountered while loading block: The ds ([1]) should be a dict but was a <class 'list'>")
        );
    }

    #[test]
    fn a_task_file_must_be_a_list_of_tasks() {
        let message = |path: &str, src: &str| {
            crate::rules::testutil::lint_messages(
                path,
                src,
                &crate::rules::testutil::default_config(),
            )
            .into_iter()
            .find(|(id, _)| id.starts_with("syntax-check"))
            .map(|(_, message)| message)
        };
        assert_eq!(
            message("roles/web/tasks/main.yml", "---\nname: Not a list\n").as_deref(),
            Some("The tasks/main.yml file for role 'web' must contain a list of tasks.")
        );
        assert_eq!(
            message("roles/web/handlers/main.yml", "---\nname: Not a list\n").as_deref(),
            Some("The handlers/main.yml file for role 'web' must contain a list of tasks.")
        );
        // An empty file has no tasks; Ansible only warns.
        assert_eq!(message("roles/web/tasks/main.yml", "---\n"), None);
        // An entry that is not a mapping is a malformed implicit block.
        assert_eq!(
            found_in("roles/web/tasks/main.yml", "---\n- just a string\n"),
            one("syntax-check[malformed]", 2)
        );
    }

    #[test]
    fn a_playbook_import_takes_only_its_own_keys() {
        assert_eq!(
            found("---\n- hosts: all\n  import_playbook: other.yml\n"),
            one("syntax-check[specific]", 2)
        );
        assert!(
            found("---\n- name: I\n  import_playbook: other.yml\n  when: x\n  tags: [a]\n")
                .is_empty()
        );
        // Spelled twice: refused since ansible-core 2.19 (ansible-lint
        // 25.x); before, the second spelling simply won.
        let twice = "---\n- ansible.builtin.import_playbook: a.yml\n  import_playbook: b.yml\n";
        assert_eq!(found(twice), one("syntax-check[specific]", 3));
        let config = crate::config::Config {
            upstream: crate::upstream::Upstream::V24,
            ..crate::rules::testutil::default_config()
        };
        assert!(
            crate::rules::testutil::lint_with_config("site.yml", twice, &config)
                .iter()
                .all(|(id, _)| !id.starts_with("syntax-check"))
        );
    }

    #[test]
    fn two_actions_conflict_whether_or_not_they_resolve() {
        let task =
            |body: &str| format!("---\n- name: P\n  hosts: all\n  tasks:\n    - name: T\n{body}");
        let message = |src: &str| {
            crate::rules::testutil::lint_messages(
                "site.yml",
                src,
                &crate::rules::testutil::default_config(),
            )
            .into_iter()
            .find(|(id, _)| id.starts_with("syntax-check"))
            .map(|(_, message)| message)
        };
        // A keyword Ansible dropped long ago is no keyword now.
        let removed = task("      template: dest=/x\n      first_available_file:\n        - a\n");
        assert_eq!(found(&removed), one("syntax-check[specific]", 7));
        assert_eq!(
            message(&removed).as_deref(),
            Some("conflicting action statements: template, first_available_file")
        );
        assert_eq!(
            found(&task("      shell: pip\n      changed: false\n")),
            one("syntax-check[specific]", 7)
        );
        // The `action:` form names its action in the value.
        let old_style = task("      action: ansible.builtin.debug msg=hi\n      whne: x\n");
        assert_eq!(found(&old_style), one("syntax-check[specific]", 7));
        assert_eq!(
            message(&old_style).as_deref(),
            Some("conflicting action statements: ansible.builtin.debug, whne")
        );
        assert!(found(&task(
            "      action: ansible.builtin.debug msg=hi\n      when: x\n"
        ))
        .is_empty());
    }

    #[test]
    fn an_action_nothing_installed_provides_is_reported() {
        let task =
            |body: &str| format!("---\n- name: P\n  hosts: all\n  tasks:\n    - name: T\n{body}");
        assert_eq!(
            found(&task("      no_such_module:\n        x: 1\n")),
            one("syntax-check[unknown-module]", 6)
        );
        // A misspelled keyword beside a real module is a second action to
        // Ansible, which parses a task list without looking actions up —
        // verified against ansible-core 2.16 and 2.22.
        assert_eq!(
            found(&task(
                "      ansible.builtin.debug:\n        msg: hi\n      whne: x\n"
            )),
            one("syntax-check[specific]", 8)
        );
        // Routed, from an installed collection, or built in.
        for fine in [
            "widget: {}",
            "acme.tools.widget: {}",
            "include_tasks: x.yml",
            "ansible.builtin.meta: noop",
        ] {
            assert!(
                found(&task(&format!("      {fine}\n"))).is_empty(),
                "{fine}"
            );
        }
        // A play's `collections:` resolves short names.
        let src = "---\n- name: P\n  hosts: all\n  collections: [acme.tools]\n  tasks:\n    - name: T\n      widget2: {}\n";
        assert_eq!(found(src), one("syntax-check[unknown-module]", 7));
    }

    #[test]
    fn blocks_includes_and_removed_plugins() {
        let task =
            |body: &str| format!("---\n- name: P\n  hosts: all\n  tasks:\n    - name: T\n{body}");
        assert_eq!(
            found(&task("      block: []\n      loop: [1]\n")),
            one("syntax-check[specific]", 7)
        );
        assert_eq!(
            found(&task("      ansible.builtin.include_tasks: x.yml y=z\n")),
            one("syntax-check[specific]", 6)
        );
        assert_eq!(
            found(&task(
                "      ansible.builtin.import_tasks:\n        file: x.yml\n        apply: {}\n"
            )),
            one("syntax-check[specific]", 6)
        );
        assert_eq!(
            found(&task(
                "      ansible.builtin.include_tasks: x.yml\n      become: true\n"
            )),
            one("syntax-check[specific]", 7)
        );
        assert_eq!(
            found(&task("      ansible.builtin.include_tasks: \"file=\"\n")),
            one("syntax-check[no-file]", 6)
        );
        assert!(found(&task("      ansible.builtin.include_tasks:\n        file: x.yml\n        apply:\n          become: true\n      when: x\n")).is_empty());
        // From the routing table's tombstone, with its own words.
        let removed: Vec<_> = crate::runner::lint_source(
            "site.yml",
            &task("      ansible.legacy.include: x.yml\n"),
            &default_config(),
            crate::rules::REGISTRY,
        )
        .into_iter()
        .filter(|v| v.rule == "syntax-check[specific]")
        .map(|v| v.message)
        .collect();
        assert_eq!(
            removed,
            ["The 'ansible.builtin.include' action plugin has been removed. Use include_tasks or import_tasks instead. This feature was removed from ansible-core in a release after 2023-05-16."]
        );
    }

    #[test]
    fn playbooks_ansible_cannot_load_at_all() {
        assert_eq!(
            found_in("playbooks/x.yml", "---\n"),
            one("syntax-check[empty-playbook]", 1)
        );
        assert_eq!(
            found_in("playbooks/x.yml", "---\n[]\n"),
            one("syntax-check[empty-playbook]", 2)
        );
        assert_eq!(
            found("---\n- hosts: all\n---\n- hosts: all\n"),
            one("syntax-check[specific]", 1)
        );
        assert_eq!(
            found_in("playbooks/x.yml", "---\n- just a string\n"),
            one("syntax-check[specific]", 2)
        );
        assert_eq!(
            found("---\n- ansible.builtin.import_playbook: [a.yml]\n"),
            one("syntax-check[specific]", 2)
        );
        let tasks = "---\n- name: P\n  hosts: all\n  tasks:\n    - name: Fine\n      ansible.builtin.debug:\n    - oops\n";
        assert_eq!(found(tasks), one("syntax-check[malformed]", 7));
        let two = "---\n- name: P\n  hosts: all\n  tasks:\n    - name: T\n      ansible.builtin.debug:\n      ansible.builtin.ping:\n";
        assert_eq!(found(two), one("syntax-check[specific]", 7));
        assert_eq!(
            found_in("roles/r/meta/main.yml", "---\ngalaxy_tags: [x]\n"),
            one("syntax-check[specific]", 2)
        );
        assert!(found_in(
            "roles/r/meta/main.yml",
            "---\ngalaxy_info: {}\ndependencies: []\n"
        )
        .is_empty());
    }
}
