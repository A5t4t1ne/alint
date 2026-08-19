//! Per-file lint context and file-kind classification.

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
}

/// Classify a file from its path and (if it parsed) its content.
/// Content wins over path for playbooks, because playbooks can live in
/// any directory.
pub fn classify(rel_path: &str, root: Option<&Node>) -> FileKind {
    if let Some(items) = root.and_then(|r| r.as_seq()) {
        if items
            .iter()
            .any(|item| item.has("hosts") || item.has("import_playbook"))
        {
            return FileKind::Playbook;
        }
    }

    let mut components = rel_path.split('/').peekable();
    let mut file_name = "";
    while let Some(part) = components.next() {
        if components.peek().is_none() {
            file_name = part;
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
