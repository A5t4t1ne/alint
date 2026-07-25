//! `risky-file-permissions` — file-creating modules should set `mode`,
//! otherwise the result depends on the remote umask.

use crate::ansible::Task;
use crate::config::Profile;
use crate::rules::{Ctx, Rule};

pub struct RiskyFilePermissionsRule;

/// Modules that create or replace files and should always set `mode`.
const CREATING_MODULES: &[&str] = &[
    "archive",
    "assemble",
    "copy",
    "file",
    "replace",
    "template",
    "unarchive",
];

/// Modules that only create a file when `create: true` is passed.
const CREATE_FLAG_MODULES: &[&str] = &["blockinfile", "htpasswd", "ini_file", "lineinfile"];

impl Rule for RiskyFilePermissionsRule {
    fn id(&self) -> &'static str {
        "risky-file-permissions"
    }

    fn description(&self) -> &'static str {
        "File permissions unset or incorrect"
    }

    fn profile(&self) -> Option<Profile> {
        Some(Profile::Safety)
    }

    fn tags(&self) -> &'static [&'static str] {
        &["unpredictability", "risk"]
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        let Some(action) = &task.action else { return };
        let short = action.short_module();

        let applies = if CREATING_MODULES.contains(&short) {
            // `file` only creates something for these states.
            if short == "file" {
                let state = action.arg("state").and_then(|n| n.as_str()).unwrap_or("file");
                !matches!(state, "absent" | "link" | "hard")
            } else {
                true
            }
        } else if CREATE_FLAG_MODULES.contains(&short) {
            action.arg("create").is_some_and(|n| n.truthy())
        } else {
            false
        };

        if applies && !action.has_param("mode") {
            ctx.report(
                "risky-file-permissions",
                action.key_span,
                format!("File permissions unset or incorrect; set `mode` on `{short}`"),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::rules::testutil::{has_rule, lint_tasks};

    #[test]
    fn copy_without_mode_is_flagged() {
        let bad = lint_tasks("- name: T\n  ansible.builtin.copy:\n    src: a\n    dest: /b\n");
        assert!(has_rule(&bad, "risky-file-permissions"));
        let ok = lint_tasks(
            "- name: T\n  ansible.builtin.copy:\n    src: a\n    dest: /b\n    mode: '0644'\n",
        );
        assert!(!has_rule(&ok, "risky-file-permissions"));
    }

    #[test]
    fn file_state_absent_or_link_is_exempt() {
        let ok = lint_tasks(
            "- name: T\n  ansible.builtin.file:\n    path: /b\n    state: absent\n",
        );
        assert!(!has_rule(&ok, "risky-file-permissions"));
        let bad = lint_tasks(
            "- name: T\n  ansible.builtin.file:\n    path: /b\n    state: touch\n",
        );
        assert!(has_rule(&bad, "risky-file-permissions"));
    }

    #[test]
    fn lineinfile_only_flagged_with_create() {
        let ok = lint_tasks(
            "- name: T\n  ansible.builtin.lineinfile:\n    path: /etc/x\n    line: y\n",
        );
        assert!(!has_rule(&ok, "risky-file-permissions"));
        let bad = lint_tasks(
            "- name: T\n  ansible.builtin.lineinfile:\n    path: /etc/x\n    line: y\n    create: true\n",
        );
        assert!(has_rule(&bad, "risky-file-permissions"));
    }
}
