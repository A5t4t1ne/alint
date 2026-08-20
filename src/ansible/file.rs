//! Per-file lint context and file-kind classification.

use std::path::Path;

use crate::config::YamllintConfig;
use crate::yaml::{LoadWarning, Node};

/// What role a YAML file plays in an Ansible project. Determines which
/// rules apply and how the document is interpreted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileKind {
    Playbook,
    /// A tasks file (`roles/*/tasks/*.yml` or a bare list of tasks).
    Tasks,
    Handlers,
    /// Variable definitions: `vars/`, `defaults/`, `group_vars/`, `host_vars/`.
    Vars,
    /// Role metadata (`meta/main.yml`).
    Meta,
    /// A collection's `meta/runtime.yml`. Split out from [`FileKind::Meta`]
    /// because it holds collection-wide declarations (`requires_ansible`,
    /// action groups), not the role metadata `meta/main.yml` carries.
    MetaRuntime,
    /// A collection's `galaxy.yml` manifest.
    Galaxy,
    Requirements,
    /// YAML we cannot attribute to Ansible; only text-level rules run.
    Unknown,
}

/// Everything rules may need about one file. Content and tree are borrowed
/// from the caller so a file's memory is released as soon as it has been
/// linted — the linter never holds more than one file per worker thread.
pub struct LintFile<'a> {
    /// Display path, `/`-separated, relative to the lint root.
    pub rel_path: &'a str,
    pub kind: FileKind,
    pub content: &'a str,
    /// First YAML document, if the file parsed.
    pub root: Option<&'a Node>,
    pub load_warnings: &'a [LoadWarning],
    /// The project's effective `.yamllint` settings, for the text-level
    /// `yaml[*]` rules that are configurable (see [`YamllintConfig`]).
    pub yamllint: &'a YamllintConfig,
    /// Extra ansible-core branches the project declares as supported,
    /// from `supported_ansible_also` in `.ansible-lint`. Threaded here
    /// rather than read from `Config` for the same reason `yamllint` is:
    /// rules see the settings that concern them, not the whole file.
    pub supported_ansible_also: &'a [String],
    /// The role this file belongs to, when its path says so. Drives
    /// `var-naming[no-role-prefix]`; see [`role_of`].
    pub role: Option<&'a str>,
    /// Where this file sits on disk, for the few checks that are
    /// statements about a directory rather than about a buffer.
    pub workspace: Workspace<'a>,
}

/// Filesystem context for the handful of checks that must ask about
/// files *other* than the one being linted. `galaxy[no-changelog]` and
/// `galaxy[no-runtime]` are statements about a collection's layout, not
/// about the text of `galaxy.yml`, and cannot be answered from content
/// alone.
///
/// The directory is deliberately optional. [`crate::runner::lint_source`]
/// is a pure buffer-in, findings-out function — that is what lets the
/// language server and the tests reuse the entire pipeline without a
/// filesystem — so where no directory is known these checks stay silent
/// instead of guessing. Missing a finding in an editor is recoverable;
/// inventing one about a file that does exist is not.
#[derive(Clone, Copy, Default)]
pub struct Workspace<'a> {
    dir: Option<&'a Path>,
}

impl<'a> Workspace<'a> {
    /// Rooted at the directory containing the file being linted.
    pub fn at(dir: &'a Path) -> Self {
        Workspace { dir: Some(dir) }
    }

    /// Whether sibling lookups can be answered at all. Checks that would
    /// report the *absence* of a file must consult this first, or they
    /// will fire on every buffer linted without a filesystem.
    pub fn is_known(&self) -> bool {
        self.dir.is_some()
    }

    /// True when `rel` — relative to the linted file's own directory —
    /// exists and is a regular file.
    pub fn has_file(&self, rel: &str) -> bool {
        self.dir.is_some_and(|dir| dir.join(rel).is_file())
    }
}

/// The role a file belongs to, taken from its path: `roles/<name>/...`.
///
/// Only the explicit `roles/` layout counts. A bare `defaults/main.yml`
/// at the top of a repository is not a role, and guessing that it were
/// would demand a prefix on variables that have no role to be prefixed
/// with — a false positive on exactly the files people keep shared
/// variables in.
pub fn role_of(rel_path: &str) -> Option<&str> {
    let mut parts = rel_path.split('/');
    while let Some(part) = parts.next() {
        if part != "roles" {
            continue;
        }
        let name = parts.next()?;
        // `roles/foo.yml` names a file, not a role directory; a role
        // always has content nested below it.
        if !name.is_empty() && parts.next().is_some() {
            return Some(name);
        }
    }
    None
}

/// Classify a file from its path and (if it parsed) its content.
/// Content wins over path for playbooks, because playbooks can live in
/// any directory.
pub fn classify(rel_path: &str, root: Option<&Node>) -> FileKind {
    // Collection manifests are identified by name before anything else:
    // `meta/runtime.yml` would otherwise be swallowed by the `meta`
    // directory rule below, and both are mappings that no content
    // heuristic would recognize.
    let mut trailing = rel_path.rsplit('/');
    let file_name = trailing.next().unwrap_or(rel_path);
    if matches!(file_name, "galaxy.yml" | "galaxy.yaml") {
        return FileKind::Galaxy;
    }
    if matches!(file_name, "runtime.yml" | "runtime.yaml") && trailing.next() == Some("meta") {
        return FileKind::MetaRuntime;
    }

    if let Some(items) = root.and_then(|r| r.as_seq()) {
        if items
            .iter()
            .any(|item| item.has("hosts") || item.has("import_playbook"))
        {
            return FileKind::Playbook;
        }
    }

    let mut components = rel_path.split('/').peekable();
    while let Some(part) = components.next() {
        if components.peek().is_none() {
            break;
        }
        match part {
            "tasks" => return FileKind::Tasks,
            "handlers" => return FileKind::Handlers,
            "vars" | "defaults" | "group_vars" | "host_vars" => return FileKind::Vars,
            "meta" => return FileKind::Meta,
            _ => {}
        }
    }
    if matches!(file_name, "requirements.yml" | "requirements.yaml") {
        return FileKind::Requirements;
    }

    // Heuristic of last resort: a top-level list where every entry is a
    // mapping looks like a tasks file (ansible-lint guesses similarly).
    if let Some(items) = root.and_then(|r| r.as_seq()) {
        if !items.is_empty() && items.iter().all(|item| item.as_map().is_some()) {
            return FileKind::Tasks;
        }
    }
    FileKind::Unknown
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::yaml::parse_str;

    fn kind_of(path: &str, src: &str) -> FileKind {
        let parsed = parse_str(src).unwrap();
        classify(path, parsed.docs.first())
    }

    #[test]
    fn playbook_detected_by_content_anywhere() {
        assert_eq!(
            kind_of("deploy/site.yml", "- hosts: all\n  tasks: []\n"),
            FileKind::Playbook
        );
        assert_eq!(
            kind_of("site.yml", "- import_playbook: other.yml\n"),
            FileKind::Playbook
        );
    }

    #[test]
    fn role_layout_detected_by_path() {
        assert_eq!(kind_of("roles/web/tasks/main.yml", "[]"), FileKind::Tasks);
        assert_eq!(
            kind_of("roles/web/handlers/main.yml", "[]"),
            FileKind::Handlers
        );
        assert_eq!(
            kind_of("roles/web/defaults/main.yml", "x: 1"),
            FileKind::Vars
        );
        assert_eq!(kind_of("group_vars/all.yml", "x: 1"), FileKind::Vars);
        assert_eq!(kind_of("roles/web/meta/main.yml", "{}"), FileKind::Meta);
        assert_eq!(kind_of("requirements.yml", "[]"), FileKind::Requirements);
    }

    #[test]
    fn bare_task_list_detected_by_shape() {
        assert_eq!(
            kind_of("stuff.yml", "- name: hi\n  debug:\n    msg: hi\n"),
            FileKind::Tasks
        );
        assert_eq!(kind_of("data.yml", "- 1\n- 2\n"), FileKind::Unknown);
        assert_eq!(kind_of("config.yml", "a: 1\n"), FileKind::Unknown);
    }
}
