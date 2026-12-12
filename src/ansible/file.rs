//! Per-file lint context and file-kind classification.

use std::path::Path;

use crate::config::YamllintConfig;
use crate::yaml::{LoadWarning, Node};

/// What role a YAML file plays in an Ansible project. Determines which
/// rules apply and how the document is interpreted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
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
    /// Rule settings from `.ansible-lint` (`task_name_prefix`, ...).
    pub options: &'a crate::config::RuleOptions,
    /// The role this file belongs to, when its path says so. Drives
    /// `var-naming[no-role-prefix]`; see [`role_of`].
    pub role: Option<&'a str>,
    /// Where this file sits on disk, for the few checks that are
    /// statements about a directory rather than about a buffer.
    pub workspace: Workspace<'a>,
    /// Whether to report the checks ansible-lint has no equivalent of
    /// (`--extra`). See [`crate::config::Config::extra_checks`].
    pub extra_checks: bool,
    /// How many YAML documents the file holds.
    pub documents: usize,
    /// Whether the YAML parser rejected this file.
    ///
    /// Most text-level checks stand on their own — a trailing space is a
    /// trailing space whatever the file turns out to be. The ones that
    /// need to know where a scalar starts and ends do not, and on a file
    /// that is not YAML they would be reading someone else's syntax.
    pub parse_failed: bool,
    /// Whether Ansible loads this tasks file statically, through an
    /// `import_tasks` from a playbook or a role (see
    /// [`crate::discovery::Candidate::static_import`]). Upstream's syntax
    /// check reaches such a file, and no other tasks file outside a
    /// role's `main.yml`.
    pub statically_imported: bool,
    /// Installed collections, for checking third-party module arguments;
    /// `None` where none should be consulted. See
    /// [`crate::config::Config::collections`].
    pub collections: Option<&'a crate::ansible::collections::Collections>,
    /// The ansible-lint release whose findings to match. See
    /// [`crate::upstream`].
    pub upstream: crate::upstream::Upstream,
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

    /// The directory containing the file being linted, when known.
    pub fn dir(&self) -> Option<&'a Path> {
        self.dir
    }

    /// True when `rel` — relative to the linted file's own directory —
    /// exists and is a regular file.
    pub fn has_file(&self, rel: &str) -> bool {
        self.dir.is_some_and(|dir| dir.join(rel).is_file())
    }

    /// The text of the file at `rel`, relative to the linted file's own
    /// directory, if there is one to read.
    pub fn read(&self, rel: &str) -> Option<String> {
        std::fs::read_to_string(self.dir?.join(rel)).ok()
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

/// Classify a file from its path and (if it parsed) its content, using
/// every clue available — including the shape heuristic ansible-lint has
/// no equivalent of. See [`classify_like_ansible_lint`] for the
/// narrower reading and why both exist.
pub fn classify(rel_path: &str, root: Option<&Node>) -> FileKind {
    classify_inner(rel_path, root, true)
}

/// [`classify`] restricted to what ansible-lint itself infers.
///
/// Upstream decides a file's kind from its path, and upgrades a generic
/// YAML file to a playbook only when the document's *first* entry has
/// `hosts:` or `import_playbook:`. It never guesses "tasks" from shape.
/// That is why it reports nothing in `roles/*/examples/` or a role's
/// `hooks/` directory: those files match no glob, so no task rule ever
/// looks at them.
///
/// alint's extra guess is genuinely useful — a tasks file included from
/// somewhere other than `tasks/` is still a tasks file, and still worth
/// linting. It just cannot be on by default without reporting findings
/// upstream will never produce, so it lives behind `--extra`.
pub fn classify_like_ansible_lint(rel_path: &str, root: Option<&Node>) -> FileKind {
    classify_inner(rel_path, root, false)
}

fn classify_inner(rel_path: &str, root: Option<&Node>, guess_task_lists: bool) -> FileKind {
    use super::kinds::{kind_of_path, Kind};
    match kind_of_path(rel_path) {
        Kind::Playbook => FileKind::Playbook,
        Kind::Tasks => FileKind::Tasks,
        Kind::Handlers => FileKind::Handlers,
        Kind::Vars => FileKind::Vars,
        Kind::Meta => FileKind::Meta,
        Kind::MetaRuntime => FileKind::MetaRuntime,
        Kind::Galaxy => FileKind::Galaxy,
        Kind::Requirements => FileKind::Requirements,
        Kind::Template | Kind::Other(_) => FileKind::Unknown,
        Kind::Yaml => {
            // A playbook is recognized by its first entry, which is where
            // ansible-lint looks too. Scanning every entry instead would
            // claim files whose opening document is something else
            // entirely. (One whose first entry also has `rules:` is an
            // event-driven rulebook, not a playbook.)
            let items = root.and_then(|r| r.as_seq());
            if let Some(first) = items.and_then(<[Node]>::first) {
                let plays = first.has("hosts")
                    || first.has("import_playbook")
                    || first.has("ansible.builtin.import_playbook");
                if plays && !first.has("rules") {
                    return FileKind::Playbook;
                }
            }
            // Heuristic of last resort, and alint's alone: a top-level
            // list where every entry is a mapping looks like a tasks
            // file. Upstream stops before this and leaves the file as
            // generic YAML.
            if guess_task_lists {
                if let Some(items) = items {
                    if !items.is_empty() && items.iter().all(|item| item.as_map().is_some()) {
                        return FileKind::Tasks;
                    }
                }
            }
            FileKind::Unknown
        }
    }
}

/// Whether ansible-lint takes the file for a template rather than YAML —
/// a `*.j2`/`*.j2.*` name or a `templates/` directory — and so never
/// parses it: a `.yml`-named template can carry `{% if %}` outside any
/// string, which is not YAML at all.
pub fn is_template(rel_path: &str) -> bool {
    super::kinds::kind_of_path(rel_path) == super::kinds::Kind::Template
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

    /// The shape guess is alint's own, so it has to be asked for.
    /// Without it a file matching no known path shape is generic YAML,
    /// which is what ansible-lint calls it — and why upstream reports
    /// nothing in `roles/*/examples/` or a role's `hooks/` directory.
    #[test]
    fn the_task_list_shape_guess_is_alints_alone() {
        let src = "- name: Do a thing\n  ansible.builtin.ping:\n";
        let parsed = parse_str(src).unwrap();
        let root = parsed.docs.first();

        for path in [
            "roles/web/examples/demo.yml",
            "roles/web/hooks/after/thing.yml",
            "scratch/steps.yml",
        ] {
            assert_eq!(classify(path, root), FileKind::Tasks);
            assert_eq!(classify_like_ansible_lint(path, root), FileKind::Unknown);
        }

        // A path that does say what it is stays what it is, either way.
        assert_eq!(
            classify_like_ansible_lint("roles/web/tasks/main.yml", root),
            FileKind::Tasks
        );
    }

    #[test]
    fn playbooks_are_recognized_by_path_the_way_upstream_does() {
        let tasks_shaped = parse_str("- name: T\n  ansible.builtin.ping:\n").unwrap();
        let root = tasks_shaped.docs.first();
        // `**/playbooks/*.yml` and `**/*playbook*.yml`, both of which
        // ansible-lint keys on regardless of content.
        assert_eq!(
            classify_like_ansible_lint("playbooks/site.yml", root),
            FileKind::Playbook
        );
        assert_eq!(
            classify_like_ansible_lint("deploy-playbook.yml", root),
            FileKind::Playbook
        );
        // ...but a `tasks/` directory inside one is still tasks.
        assert_eq!(
            classify_like_ansible_lint("playbooks/tasks/setup.yml", root),
            FileKind::Tasks
        );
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
