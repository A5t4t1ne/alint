//! `var-naming` — variable names should be lowercase snake_case
//! (`[pattern]`), and not collide with a Python keyword (`[no-keyword]`)
//! or one of Ansible's own magic variables (`[no-reserved]`). Ansible
//! variables end up as Python/Jinja identifiers underneath, so all three
//! problems cause real (if confusing) breakage, not just style
//! complaints.
//!
//! Checked locations: vars files (`vars/`, `defaults/`, `group_vars/`,
//! `host_vars/`), play `vars:`, task `vars:`, `set_fact:` arguments and
//! `register:` names.

use crate::ansible::keywords::{is_python_keyword, is_reserved_var_name};
use crate::ansible::{FileKind, LintFile, Play, Task};
use crate::rules::{Ctx, Rule};
use crate::yaml::Node;

pub struct VarNamingRule;

const PATTERN_DESC: &str = "^[a-z_][a-z0-9_]*$";

impl Rule for VarNamingRule {
    fn id(&self) -> &'static str {
        "var-naming"
    }

    fn description(&self) -> &'static str {
        "All variables should be named using only lowercase and underscores"
    }

    fn tags(&self) -> &'static [&'static str] {
        &["idiom"]
    }

    fn check_document(&self, file: &LintFile, ctx: &mut Ctx) {
        if file.kind != FileKind::Vars {
            return;
        }
        if let Some(root) = file.root {
            check_map_keys(root, ctx);
        }
    }

    fn check_play(&self, play: &Play, ctx: &mut Ctx) {
        if let Some(vars) = play.get("vars") {
            check_map_keys(vars, ctx);
        }
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        if let Some(vars) = task.get("vars") {
            check_map_keys(vars, ctx);
        }
        if let Some(action) = &task.action {
            if action.short_module() == "set_fact" {
                if let Some(args) = action.args {
                    check_map_keys_except(args, &["cacheable"], ctx);
                }
            }
        }
        if let Some(register) = task.get("register") {
            if let Some(name) = register.as_str() {
                report_if_invalid(name, register, ctx);
            }
        }
    }
}

fn check_map_keys(node: &Node, ctx: &mut Ctx) {
    check_map_keys_except(node, &[], ctx);
}

fn check_map_keys_except(node: &Node, except: &[&str], ctx: &mut Ctx) {
    let Some(entries) = node.as_map() else { return };
    for (key, _) in entries {
        let Some(name) = key.as_str() else { continue };
        if except.contains(&name) {
            continue;
        }
        report_if_invalid(name, key, ctx);
    }
}

fn report_if_invalid(name: &str, node: &Node, ctx: &mut Ctx) {
    // Templated names cannot be judged statically.
    if name.contains("{{") {
        return;
    }
    if !is_valid_var_name(name) {
        ctx.report(
            "var-naming[pattern]",
            node.span,
            format!("Variable names should match {PATTERN_DESC} (found `{name}`)"),
        );
        // A malformed name is unlikely to also collide with a keyword;
        // don't pile on a second finding for the same name.
        return;
    }
    if is_python_keyword(name) {
        ctx.report(
            "var-naming[no-keyword]",
            node.span,
            format!("Variable names must not be Python keywords (found `{name}`)"),
        );
    }
    if is_reserved_var_name(name) {
        ctx.report(
            "var-naming[no-reserved]",
            node.span,
            format!("Variable names must not shadow Ansible's own variables (found `{name}`)"),
        );
    }
}

fn is_valid_var_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_lowercase() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

#[cfg(test)]
mod tests {
    use crate::rules::testutil::{has_rule, lint, lint_tasks};

    #[test]
    fn bad_names_in_vars_file() {
        let bad = lint(
            "group_vars/all.yml",
            "CamelCase: 1\nwith-dash: 2\nok_name: 3\n",
        );
        let count = bad
            .iter()
            .filter(|(id, _)| id == "var-naming[pattern]")
            .count();
        assert_eq!(count, 2);
    }

    #[test]
    fn set_fact_and_register_are_checked() {
        let bad = lint_tasks(
            "- name: T\n  ansible.builtin.set_fact:\n    BadName: 1\n    cacheable: true\n",
        );
        assert!(has_rule(&bad, "var-naming[pattern]"));
        let bad2 = lint_tasks(
            "- name: T\n  ansible.builtin.command: echo hi\n  changed_when: false\n  register: BadResult\n",
        );
        assert!(has_rule(&bad2, "var-naming[pattern]"));
        let ok = lint_tasks("- name: T\n  ansible.builtin.set_fact:\n    good_name: 1\n");
        assert!(!has_rule(&ok, "var-naming[pattern]"));
    }

    #[test]
    fn keyword_and_reserved_names_are_flagged() {
        let keyword = lint_tasks("- name: T\n  ansible.builtin.set_fact:\n    class: 1\n");
        assert!(has_rule(&keyword, "var-naming[no-keyword]"));
        assert!(!has_rule(&keyword, "var-naming[pattern]"));

        let reserved = lint_tasks("- name: T\n  ansible.builtin.set_fact:\n    groups: []\n");
        assert!(has_rule(&reserved, "var-naming[no-reserved]"));

        let ansible_prefixed =
            lint_tasks("- name: T\n  ansible.builtin.set_fact:\n    ansible_custom: 1\n");
        assert!(has_rule(&ansible_prefixed, "var-naming[no-reserved]"));

        let ok = lint_tasks("- name: T\n  ansible.builtin.set_fact:\n    good_name: 1\n");
        assert!(!has_rule(&ok, "var-naming[no-keyword]"));
        assert!(!has_rule(&ok, "var-naming[no-reserved]"));
    }
}
