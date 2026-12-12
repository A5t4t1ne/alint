//! `role-name` — a role's name must be `^[a-z][a-z0-9_]*$`, and
//! `role-name[path]`: roles are referenced by name, not by path.
//!
//! The name check is about a role *directory*, which no file rule sees:
//! upstream checks the role directory of every file its directory walk
//! finds (`extend_with_roles`), and the runner does the same through
//! [`check_role_dir`]. The name is `galaxy_info.role_name` from the
//! role's `meta/main.yml` when it sets one, else the directory's, with an
//! `ansible-role-` prefix (a Galaxy repository's) ignored.

use std::path::{Path, PathBuf};

use super::{Ctx, Rule};
use crate::ansible::{FileKind, LintFile, Play, Task};
use crate::yaml::{parse_str, Node, Value};

pub struct RoleNameRule;

/// Upstream's `ROLE_IMPORT_ACTION_NAMES`.
const ROLE_ACTIONS: &[&str] = &[
    "include_role",
    "import_role",
    "ansible.builtin.include_role",
    "ansible.builtin.import_role",
    "ansible.legacy.include_role",
    "ansible.legacy.import_role",
];

/// The subdirectories that make a directory look like a role.
const ROLE_SUBDIRS: &[&str] = &["tasks", "meta", "vars", "defaults", "handlers"];

impl Rule for RoleNameRule {
    fn id(&self) -> &'static str {
        "role-name"
    }

    fn description(&self) -> &'static str {
        "Role names are lowercase alphanumerics and underscores, starting with a letter"
    }

    fn tags(&self) -> &'static [&'static str] {
        &["deprecations", "metadata"]
    }

    fn check_document(&self, file: &LintFile, ctx: &mut Ctx) {
        if file.kind != FileKind::Meta {
            return;
        }
        let dependencies = file
            .root
            .and_then(|root| root.get("dependencies"))
            .and_then(Node::as_seq)
            .unwrap_or(&[]);
        // ansible-lint 6.x read every dependency as `role:` in a mapping,
        // and a bare name or a `name:` one made the rule fail on the
        // file, quietly, losing what it had found in it so far.
        if file.upstream == crate::upstream::Upstream::V6
            && !dependencies.iter().all(|entry| entry.get("role").is_some())
        {
            return;
        }
        for dependency in dependencies {
            check_reference(dependency, ctx);
        }
    }

    fn check_play(&self, play: &Play, ctx: &mut Ctx) {
        for role in play.get("roles").and_then(Node::as_seq).unwrap_or(&[]) {
            check_reference(role, ctx);
        }
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        let Some(action) = &task.action else {
            return;
        };
        if !ROLE_ACTIONS.contains(&action.module) {
            return;
        }
        if let Some(name) = action.params().and_then(|params| params.get("name")) {
            report_path(name, ctx);
        }
    }
}

/// A `roles:` or `dependencies:` entry: the bare name, or the map form's
/// `role:` (or `name:`, which Ansible accepts too).
fn check_reference(entry: &Node, ctx: &mut Ctx) {
    let name = match &entry.value {
        Value::Map(_) => entry.get("role").or_else(|| entry.get("name")),
        Value::Str(_) => Some(entry),
        _ => None,
    };
    if let Some(name) = name {
        report_path(name, ctx);
    }
}

fn report_path(name: &Node, ctx: &mut Ctx) {
    if let Some(text) = name.as_str().filter(|text| text.contains('/')) {
        ctx.report(
            "role-name[path]",
            name.span,
            format!("Avoid using paths when importing roles. ({text})"),
        );
    }
}

/// The role directory `file` (a path as the directory walk found it)
/// belongs to, upstream's `find_role_dir`: the outermost directory
/// inside a `roles/` that has a role's subdirectories.
pub fn role_dir_of(file: &Path, is_dir: &mut impl FnMut(&Path) -> bool) -> Option<PathBuf> {
    let mut found = None;
    let mut current = file.parent();
    while let Some(dir) = current {
        let Some(name) = dir.file_name() else {
            break;
        };
        let under_roles = dir.components().any(|c| c.as_os_str() == "roles");
        if under_roles && name != "roles" && ROLE_SUBDIRS.iter().any(|sub| is_dir(&dir.join(sub))) {
            found = Some(dir.to_path_buf());
        }
        current = dir.parent();
    }
    found
}

/// The finding for a role directory whose name does not fit, if it does
/// not.
pub fn check_role_dir(dir: &Path) -> Option<String> {
    let name = name_from_meta(dir)
        .or_else(|| dir.file_name().map(|n| n.to_string_lossy().into_owned()))?;
    let name = name.strip_prefix("ansible-role-").unwrap_or(&name);
    if name.is_empty() || is_valid_name(name) {
        return None;
    }
    Some(format!(
        "Role name {name} does not match ``^[a-z][a-z0-9_]*$`` pattern."
    ))
}

/// `galaxy_info.role_name` from the role's `meta/main.yml`, as Python's
/// `str()` would print it.
fn name_from_meta(dir: &Path) -> Option<String> {
    let content = std::fs::read_to_string(dir.join("meta/main.yml")).ok()?;
    let parsed = parse_str(&content).ok()?;
    let name = parsed.docs.first()?.get("galaxy_info")?.get("role_name")?;
    Some(match &name.value {
        Value::Str(s) => s.clone(),
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Int(i) => i.to_string(),
        Value::Float(f) => f.to_string(),
        Value::Seq(_) | Value::Map(_) => return None,
    })
}

fn is_valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::testutil::{lint, lint_tasks};

    fn paths(results: &[(String, u32)]) -> Vec<u32> {
        results
            .iter()
            .filter(|(id, _)| id == "role-name[path]")
            .map(|(_, line)| *line)
            .collect()
    }

    #[test]
    fn roles_referenced_by_path_are_reported() {
        let playbook = "---\n- name: P\n  hosts: all\n  roles:\n    - sub/one\n    - role: sub/two\n    - fine\n  tasks:\n    - name: T\n      ansible.builtin.import_role:\n        name: sub/three\n    - name: U\n      include_role: name=sub/four\n";
        assert_eq!(paths(&lint("site.yml", playbook)), [5, 6, 11, 13]);
        let meta = "---\ndependencies:\n  - role: sub/one\n  - sub/two\n  - fine\n";
        assert_eq!(paths(&lint("roles/r/meta/main.yml", meta)), [3, 4]);
        assert!(paths(&lint_tasks(
            "- name: T\n  ansible.builtin.include_role:\n    name: fine\n"
        ))
        .is_empty());
    }

    #[test]
    fn role_names_follow_upstreams_pattern() {
        assert!(is_valid_name("web_2"));
        for bad in ["Web", "2web", "web-server", "geerlingguy.java", ""] {
            assert!(!is_valid_name(bad), "{bad}");
        }
    }

    #[test]
    fn the_role_directory_is_the_outermost_one_under_roles() {
        let dirs = [
            "p/roles/web",
            "p/roles/web/tasks",
            "p/roles/web/tasks/nested",
            "p/roles/ns/inner",
            "p/roles/ns/inner/meta",
        ];
        let mut is_dir = |path: &Path| dirs.iter().any(|d| Path::new(d) == path);
        assert_eq!(
            role_dir_of(Path::new("p/roles/web/tasks/nested/x.yml"), &mut is_dir),
            Some(PathBuf::from("p/roles/web"))
        );
        // A namespace directory without role subdirectories is not one.
        assert_eq!(
            role_dir_of(Path::new("p/roles/ns/inner/meta/main.yml"), &mut is_dir),
            Some(PathBuf::from("p/roles/ns/inner"))
        );
        assert_eq!(role_dir_of(Path::new("p/site.yml"), &mut is_dir), None);
    }
}
