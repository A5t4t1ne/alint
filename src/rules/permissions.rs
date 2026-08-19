//! `risky-file-permissions` — file-creating modules should set `mode`,
//! otherwise the result depends on the remote umask.
//!
//! `risky-octal` — a `mode` given as a bare (unquoted) YAML number is
//! parsed to decimal, silently losing the octal meaning a leading zero
//! was supposed to convey. Ported directly from ansible-lint's own
//! `OctalPermissionsRule.is_invalid_permission`, which validates the
//! resulting integer's bit pattern rather than its source text: write
//! without read, execute without user-execute, or a permission tier
//! (other/group/user) more generous than the tier above it.

use crate::ansible::Task;
use crate::config::Profile;
use crate::rules::{Ctx, Rule};

pub struct RiskyFilePermissionsRule;

/// Modules that create or replace files and should always set `mode`.
/// `unarchive` is deliberately excluded — an archive's own entries can
/// carry permissions, so there is no single "correct" mode to demand.
/// `replace` is deliberately excluded too — it preserves the target
/// file's existing permissions rather than creating anything, so an
/// absent `mode` is safe by default (matches ansible-lint's rule).
const CREATING_MODULES: &[&str] = &["archive", "assemble", "copy", "file", "template"];

/// Modules that only create a file when `create` is set, paired with the
/// default `create` behavior when the task omits it — mirrors
/// ansible-lint's `_MODULES_WITH_CREATE` table.
const CREATE_FLAG_MODULES: &[(&str, bool)] = &[
    ("blockinfile", false),
    ("htpasswd", true),
    ("ini_file", true),
    ("lineinfile", false),
];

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
            // `file` doesn't create anything for these states: `absent`
            // has no file to set a mode on; `link` and `hard` share the
            // target's inode, so the mode isn't an independent property
            // of the link itself; and the default `state: file` just
            // asserts an existing path rather than creating one. Applied
            // recursively, no single `mode` could be uniformly correct
            // either.
            if short == "file" {
                let state = action
                    .arg("state")
                    .and_then(|n| n.as_str())
                    .unwrap_or("file");
                let recurse = action.arg("recurse").is_some_and(|n| n.truthy());
                !recurse && !matches!(state, "absent" | "link" | "hard" | "file")
            } else {
                true
            }
        } else if let Some((_, default_create)) =
            CREATE_FLAG_MODULES.iter().find(|(m, _)| *m == short)
        {
            action
                .arg("create")
                .map(|n| n.truthy())
                .unwrap_or(*default_create)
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

/// Modules risky-octal checks `mode` on — ansible-lint's own
/// `OctalPermissionsRule._modules` list (deliberately not the same set as
/// [`CREATING_MODULES`] above: notably no `archive`/`htpasswd`, but yes
/// `ini_file`, `lineinfile`, `replace`, `synchronize`, `unarchive`).
const OCTAL_CHECKED_MODULES: &[&str] = &[
    "assemble",
    "copy",
    "file",
    "ini_file",
    "lineinfile",
    "replace",
    "synchronize",
    "template",
    "unarchive",
];

pub struct RiskyOctalRule;

impl Rule for RiskyOctalRule {
    fn id(&self) -> &'static str {
        "risky-octal"
    }

    fn description(&self) -> &'static str {
        "Numeric file permissions without leading zero can behave in unexpected ways"
    }

    fn profile(&self) -> Option<Profile> {
        Some(Profile::Safety)
    }

    fn tags(&self) -> &'static [&'static str] {
        &["formatting", "risk"]
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        let Some(action) = &task.action else { return };
        if !OCTAL_CHECKED_MODULES.contains(&action.short_module()) {
            return;
        }
        // A quoted `mode: "0644"` loads as a string and is always fine;
        // only a bare number (already decimal by the time it reaches us)
        // can be the footgun this rule targets.
        let Some(mode_node) = action.arg("mode") else {
            return;
        };
        let Some(mode) = mode_node.as_int() else {
            return;
        };
        if is_invalid_permission(mode) {
            ctx.report(
                "risky-octal",
                mode_node.span,
                format!(
                    "`mode: {mode}` should have a string value with leading zero `mode: \"0{mode:o}\"` or use symbolic mode."
                ),
            );
        }
    }
}

/// Ported bit-for-bit from ansible-lint's `is_invalid_permission`: checks
/// the *value* mode ended up as (which for a bare YAML scalar is already
/// plain decimal — the leading zero that would have meant "octal" is long
/// gone), not the digits the author typed.
fn is_invalid_permission(mode: i64) -> bool {
    let other = mode.rem_euclid(8);
    let group = (mode >> 3).rem_euclid(8);
    let user = (mode >> 6).rem_euclid(8);
    let user_exec = (mode >> 6).rem_euclid(2) == 1;

    let other_write_without_read = other != 0 && other < 4 && !(other == 1 && user_exec);
    let group_write_without_read = group != 0 && group < 4 && !(group == 1 && user_exec);
    let user_write_without_read = user != 0 && user < 4 && user != 1;
    let other_more_generous_than_group = other > group;
    let other_more_generous_than_user = other > user;
    let group_more_generous_than_user = group > user;

    other_write_without_read
        || group_write_without_read
        || user_write_without_read
        || other_more_generous_than_group
        || other_more_generous_than_user
        || group_more_generous_than_user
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
        let ok =
            lint_tasks("- name: T\n  ansible.builtin.file:\n    path: /b\n    state: absent\n");
        assert!(!has_rule(&ok, "risky-file-permissions"));
        let bad =
            lint_tasks("- name: T\n  ansible.builtin.file:\n    path: /b\n    state: touch\n");
        assert!(has_rule(&bad, "risky-file-permissions"));
    }

    #[test]
    fn file_hard_link_and_default_state_are_exempt() {
        // A hard link shares its target's inode, so it has no mode of
        // its own to set.
        let hard = lint_tasks(
            "- name: T\n  ansible.builtin.file:\n    src: /a\n    dest: /b\n    state: hard\n",
        );
        assert!(!has_rule(&hard, "risky-file-permissions"));
        // The default state (`file`) only asserts an existing path; it
        // creates nothing, so there's no umask-dependent mode at stake.
        let default_state = lint_tasks("- name: T\n  ansible.builtin.file:\n    path: /b\n");
        assert!(!has_rule(&default_state, "risky-file-permissions"));
    }

    #[test]
    fn file_recurse_is_exempt() {
        let ok = lint_tasks(
            "- name: T\n  ansible.builtin.file:\n    path: /b\n    state: directory\n    recurse: true\n",
        );
        assert!(!has_rule(&ok, "risky-file-permissions"));
    }

    #[test]
    fn replace_never_requires_mode() {
        // `replace` always edits a pre-existing file in place and
        // preserves its permissions; there is no new file whose mode
        // depends on umask.
        let ok = lint_tasks(
            "- name: T\n  ansible.builtin.replace:\n    path: /b\n    regexp: a\n    replace: b\n",
        );
        assert!(!has_rule(&ok, "risky-file-permissions"));
    }

    #[test]
    fn htpasswd_and_ini_file_create_by_default() {
        // Unlike lineinfile/blockinfile, these two modules default
        // `create` to true, so omitting `create:` entirely still means
        // a new file may be created with an umask-dependent mode. Also
        // exercises the module's `community.general.` FQCN form, which
        // `short_module()` resolves because no builtin claims the name
        // `htpasswd` (see its doc comment for why that is the safe test).
        let bad = lint_tasks(
            "- name: T\n  community.general.htpasswd:\n    path: /b\n    name: u\n    password: p\n",
        );
        assert!(has_rule(&bad, "risky-file-permissions"));
        let ok = lint_tasks(
            "- name: T\n  htpasswd:\n    path: /b\n    name: u\n    password: p\n    create: false\n",
        );
        assert!(!has_rule(&ok, "risky-file-permissions"));
    }

    #[test]
    fn lineinfile_only_flagged_with_create() {
        let ok =
            lint_tasks("- name: T\n  ansible.builtin.lineinfile:\n    path: /etc/x\n    line: y\n");
        assert!(!has_rule(&ok, "risky-file-permissions"));
        let bad = lint_tasks(
            "- name: T\n  ansible.builtin.lineinfile:\n    path: /etc/x\n    line: y\n    create: true\n",
        );
        assert!(has_rule(&bad, "risky-file-permissions"));
    }

    #[test]
    fn bare_decimal_mode_is_risky_octal() {
        // `0644` typed without quotes is decimal 644 by the time YAML is
        // done with it; write-without-read etc. flags it as invalid.
        let bad = lint_tasks("- name: T\n  ansible.builtin.file:\n    path: /b\n    mode: 644\n");
        assert!(has_rule(&bad, "risky-octal"));
    }

    #[test]
    fn quoted_mode_string_is_never_risky_octal() {
        let ok = lint_tasks("- name: T\n  ansible.builtin.file:\n    path: /b\n    mode: '0644'\n");
        assert!(!has_rule(&ok, "risky-octal"));
        let ok2 = lint_tasks("- name: T\n  ansible.builtin.file:\n    path: /b\n    mode: u+rwx\n");
        assert!(!has_rule(&ok2, "risky-octal"));
    }

    #[test]
    fn leading_zero_octal_mode_is_not_risky() {
        // Both spellings load to the same underlying integer (420); once
        // YAML has parsed the leading zero as octal, the value itself is
        // a sane permission bit pattern.
        let ok = lint_tasks("- name: T\n  ansible.builtin.file:\n    path: /b\n    mode: 0644\n");
        assert!(!has_rule(&ok, "risky-octal"));
        let ok2 = lint_tasks("- name: T\n  ansible.builtin.file:\n    path: /b\n    mode: 0o644\n");
        assert!(!has_rule(&ok2, "risky-octal"));
    }

    #[test]
    fn module_not_in_octal_checked_list_is_exempt() {
        // `htpasswd`/`archive` are in risky-file-permissions' list but not
        // risky-octal's — the two rules deliberately check different
        // module sets (matching ansible-lint upstream).
        let ok = lint_tasks(
            "- name: T\n  htpasswd:\n    path: /b\n    name: u\n    password: p\n    mode: 644\n",
        );
        assert!(!has_rule(&ok, "risky-octal"));
    }
}
