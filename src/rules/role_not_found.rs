//! `role-not-found` — a role named by a play, a task or another role's
//! `dependencies` that Ansible would not find.
//!
//! Upstream finds these by running `ansible-playbook --syntax-check`,
//! which fails with `The role 'x' was not found in: ...` (reported as
//! `syntax-check[specific]`). alint does not run Ansible, so it looks
//! where Ansible looks:
//!
//! - an installed collection, for a fully qualified name
//!   (`namespace.collection.role`, or `...subdir.role` for one in a
//!   subdirectory of its `roles/`), or for a short one under a
//!   `collections:` keyword;
//! - `roles/<name>` and `<name>` beside the file and in every directory
//!   above it, which covers the playbook's `roles/`, a role's sibling
//!   roles and a name written as a relative path;
//! - the configured roles path (`ANSIBLE_ROLES_PATH`, `roles_path` in
//!   `ansible.cfg`, else Ansible's default), the project's `roles/`, and
//!   `.ansible/roles/`, where ansible-lint installs requirements.
//!
//! A role a `requirements.yml` names counts as found — one beside the
//! file or above it, the project's, or the role's own `meta/` one: a
//! declared dependency is one `ansible-galaxy` installs (ansible-lint
//! installs the project's itself), not a mistake in the file naming it.
//! So does a name in `mock_roles`, and a templated name, which only
//! Ansible can resolve. `include_role` is checked too,
//! although Ansible only resolves it when the task runs.
//!
//! # Why this one is opt-in
//!
//! Where a role comes from is partly outside the checkout (a Galaxy
//! install, a roles path set by CI), so a miss here can be the machine
//! rather than the playbook. It is on under `--extra` and in the editor,
//! and can be silenced like any other rule.
//!
//! Matching ansible-lint 6.x, the references its syntax check resolves —
//! a play's `roles:`, an `import_role` in what Ansible loads with the
//! playbook or role, a role's `dependencies` — are `syntax-check`'s
//! instead, on by default as upstream's are (see [`first_missing_role`]),
//! and only `include_role` is left here.

use std::path::{Path, PathBuf};

use crate::ansible::{plays, tasks, FileKind, LintFile, Play, Task};
use crate::config::Profile;
use crate::discovery::normalize;
use crate::rules::{Ctx, Rule};
use crate::upstream::Upstream;
use crate::yaml::{Node, Span};

pub struct RoleNotFoundRule;

/// How many directories above the file are searched for the role.
const SEARCH_DEPTH: usize = 8;

impl Rule for RoleNotFoundRule {
    fn id(&self) -> &'static str {
        "role-not-found"
    }

    fn description(&self) -> &'static str {
        "Roles that are used should be installed"
    }

    /// Opt-in: no profile contains it. See the module docs for why.
    fn profile(&self) -> Option<Profile> {
        None
    }

    fn in_extras(&self) -> bool {
        true
    }

    fn tags(&self) -> &'static [&'static str] {
        &["syntax"]
    }

    fn check_document(&self, file: &LintFile, ctx: &mut Ctx) {
        if file.upstream == Upstream::V6 {
            return;
        }
        if file.kind != FileKind::Meta || !is_role_meta(file.rel_path) {
            return;
        }
        let Some(root) = file.root else { return };
        let collections = string_list(root.get("collections"));
        for entry in root
            .get("dependencies")
            .and_then(Node::as_seq)
            .unwrap_or(&[])
        {
            // An entry naming only its `src` is installed by Galaxy.
            if entry.as_map().is_some() && !entry.has("role") && !entry.has("name") {
                continue;
            }
            if let Some(name) = role_entry_name(entry) {
                check(file, name, &collections, ctx);
            }
        }
    }

    fn check_play(&self, play: &Play, ctx: &mut Ctx) {
        if ctx.file.upstream == Upstream::V6 {
            return;
        }
        let collections = string_list(play.get("collections"));
        for entry in play.get("roles").and_then(Node::as_seq).unwrap_or(&[]) {
            if let Some(name) = role_entry_name(entry) {
                check(ctx.file, name, &collections, ctx);
            }
        }
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        let Some(action) = &task.action else { return };
        let checked: &[&str] = match ctx.file.upstream {
            Upstream::V6 => &["include_role"],
            Upstream::Latest => &["import_role", "include_role"],
        };
        if !checked.contains(&action.short_module()) {
            return;
        }
        let Some(name) = action.arg("name").filter(|n| n.as_str().is_some()) else {
            return;
        };
        let collections = file_collections(ctx.file);
        check(ctx.file, name, &collections, ctx);
    }
}

fn check(file: &LintFile, name: &Node, collections: &[String], ctx: &mut Ctx) {
    let Some(text) = name.as_str() else { return };
    if let Some(message) = missing(file, text, collections, Requirements::Nearby) {
        ctx.report("role-not-found", name.span, message);
    }
}

/// Which `requirements.yml` files count as installing what they name.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Requirements {
    /// Any beside the file or above it, the project's, or the role's
    /// own: what is declared somewhere gets installed somehow.
    Nearby,
    /// Only the project's, which ansible-lint installs before it lints.
    Project,
}

/// The first role Ansible would not find among those its syntax check
/// resolves in this file, and why — what ansible-lint 6.x reports as
/// `syntax-check[specific]`: a play's `roles:` and `import_role` tasks in
/// a playbook, `import_role` tasks in a tasks file Ansible loads with a
/// role or playbook, a role's `dependencies`. `include_role` is resolved
/// only when the task runs, so the syntax check never sees it.
pub(crate) fn first_missing_role(file: &LintFile) -> Option<(Span, String)> {
    let missing_in = |name: &Node, collections: &[String]| {
        let text = name.as_str()?;
        missing(file, text, collections, Requirements::Project).map(|message| (name.span, message))
    };
    let imported = |collections: &[String]| {
        tasks(file).into_iter().find_map(|task| {
            let action = task.action.as_ref()?;
            if action.short_module() != "import_role" {
                return None;
            }
            missing_in(action.arg("name")?, collections)
        })
    };
    match file.kind {
        FileKind::Playbook => {
            for play in plays(file) {
                let collections = string_list(play.get("collections"));
                let roles = play.get("roles").and_then(Node::as_seq).unwrap_or(&[]);
                if let Some(found) = roles
                    .iter()
                    .filter_map(role_entry_name)
                    .find_map(|name| missing_in(name, &collections))
                {
                    return Some(found);
                }
            }
            imported(&file_collections(file))
        }
        FileKind::Meta if is_role_meta(file.rel_path) => {
            let root = file.root?;
            let collections = string_list(root.get("collections"));
            root.get("dependencies")
                .and_then(Node::as_seq)
                .unwrap_or(&[])
                .iter()
                .filter(|entry| entry.as_str().is_some() || entry.has("role") || entry.has("name"))
                .filter_map(role_entry_name)
                .find_map(|name| missing_in(name, &collections))
        }
        FileKind::Tasks | FileKind::Handlers => imported(&file_collections(file)),
        _ => None,
    }
}

/// Why Ansible would not find the role, or `None` if it would — or if
/// that cannot be told from here.
fn missing(
    file: &LintFile,
    name: &str,
    collections: &[String],
    requirements: Requirements,
) -> Option<String> {
    if name.is_empty()
        || name.contains("{{")
        || name.contains("{%")
        || file.options.mock_roles.iter().any(|mock| mock == name)
    {
        return None;
    }
    let dir = file.workspace.dir()?;
    // Absolute, so that `..` in a name can be collapsed the way Ansible
    // does it, before the directory is looked for.
    let dir = std::env::current_dir().ok()?.join(dir);
    let installed = file.collections?;
    let required = |name: &str| match requirements {
        Requirements::Nearby => installed.is_required(&dir, SEARCH_DEPTH, name),
        Requirements::Project => installed.is_required_by_project(name),
    };
    let parts: Vec<&str> = name.split('.').collect();
    // `namespace.collection.role`, or `...subdir.role` for a role in a
    // subdirectory of the collection's `roles/`.
    if parts.len() >= 3 && parts.iter().all(|part| is_identifier(part)) {
        // Without ansible-core alint cannot tell where collections are.
        if !installed.has_core() || matches!(parts[0], "ansible") {
            return None;
        }
        let collection = format!("{}.{}", parts[0], parts[1]);
        if required(&collection) {
            return None;
        }
        let role = parts[2..].join("/");
        return match installed.collection_role(parts[0], parts[1], &role) {
            Some(true) => None,
            Some(false) => Some(format!(
                "The role '{name}' was not found: the collection {collection} has no role '{}'",
                parts[2..].join(".")
            )),
            None => Some(format!(
                "The role '{name}' was not found: the collection {collection} is not installed"
            )),
        };
    }
    for collection in collections {
        let Some((namespace, coll)) = collection.split_once('.') else {
            continue;
        };
        match installed.collection_role(namespace, coll, name) {
            Some(true) => return None,
            // A collection alint cannot see could hold it.
            None if !required(collection) => return None,
            _ => {}
        }
    }
    if required(name) {
        return None;
    }
    let exists = |path: PathBuf| normalize(&path).is_dir();
    let path = Path::new(name);
    if path.is_absolute() {
        return (!exists(path.to_path_buf())).then(|| format!("The role '{name}' was not found"));
    }
    let found_nearby = dir
        .ancestors()
        .take(SEARCH_DEPTH)
        .any(|current| exists(current.join("roles").join(name)) || exists(current.join(name)));
    let roles_paths = installed.roles_paths();
    if found_nearby || roles_paths.iter().any(|root| exists(root.join(name))) {
        return None;
    }
    let paths: Vec<String> = roles_paths.iter().map(|p| home_relative(p)).collect();
    if paths.is_empty() {
        return Some(format!(
            "The role '{name}' was not found in roles/ beside or above this file"
        ));
    }
    Some(format!(
        "The role '{name}' was not found in roles/ beside or above this file, nor in: {}",
        paths.join(":")
    ))
}

/// The role directory a file in `roles/<role>/...` belongs to, from the
/// file's own directory.
fn role_dir(dir: &Path, rel_path: &str) -> Option<PathBuf> {
    let parts: Vec<&str> = rel_path.split('/').collect();
    let index = parts.iter().rposition(|part| *part == "roles")?;
    // `roles/<role>/<sub>/.../file`: one level up per directory below
    // the role.
    let below = parts.len().checked_sub(index + 3)?;
    dir.ancestors().nth(below).map(Path::to_path_buf)
}

/// The `collections:` in force for a task in this file: any play's in a
/// playbook, the role's own (`meta/main.yml`) in a role. Any one of a
/// playbook's will do; looking through more of them only finds more.
fn file_collections(file: &LintFile) -> Vec<String> {
    if file.kind == FileKind::Playbook {
        return file
            .root
            .and_then(Node::as_seq)
            .unwrap_or(&[])
            .iter()
            .flat_map(|play| string_list(play.get("collections")))
            .collect();
    }
    let Some(role) = file
        .workspace
        .dir()
        .and_then(|dir| role_dir(dir, file.rel_path))
    else {
        return Vec::new();
    };
    std::fs::read_to_string(role.join("meta/main.yml"))
        .ok()
        .and_then(|text| crate::yaml::parse_str(&text).ok())
        .and_then(|parsed| parsed.docs.into_iter().next())
        .map(|meta| string_list(meta.get("collections")))
        .unwrap_or_default()
}

/// A `roles:` or `dependencies` entry's role: the bare name, or the
/// mapping's `role` (else `name`).
fn role_entry_name(entry: &Node) -> Option<&Node> {
    if entry.as_str().is_some() {
        return Some(entry);
    }
    entry
        .get("role")
        .or_else(|| entry.get("name"))
        .filter(|name| name.as_str().is_some())
}

fn string_list(node: Option<&Node>) -> Vec<String> {
    node.and_then(Node::as_seq)
        .unwrap_or(&[])
        .iter()
        .filter_map(|n| n.as_str().map(str::to_string))
        .collect()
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

fn is_identifier(text: &str) -> bool {
    let mut chars = text.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// A path the way a user would write it: relative to the working
/// directory when under it, `~/.ansible/roles` rather than the home
/// directory spelled out.
fn home_relative(path: &Path) -> String {
    if let Some(rel) = std::env::current_dir()
        .ok()
        .and_then(|cwd| path.strip_prefix(cwd).ok().map(Path::to_path_buf))
    {
        return crate::discovery::display_path(&rel);
    }
    let shown = path.display().to_string();
    match std::env::var("HOME") {
        Ok(home) if !home.is_empty() && shown.starts_with(&home) => {
            format!("~{}", &shown[home.len()..])
        }
        _ => shown,
    }
}
