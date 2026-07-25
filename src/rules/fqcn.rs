//! `fqcn` — module actions should use fully qualified collection names.
//!
//! Variants: `fqcn[action-core]` (short or `ansible.legacy.` names of
//! builtin modules) and `fqcn[action]` (short names of non-builtin
//! modules, where the canonical collection cannot be known statically).

use crate::ansible::keywords::is_builtin_module;
use crate::ansible::Task;
use crate::config::Profile;
use crate::rules::{Ctx, Rule};

pub struct FqcnRule;

impl Rule for FqcnRule {
    fn id(&self) -> &'static str {
        "fqcn"
    }

    fn description(&self) -> &'static str {
        "Use fully qualified collection names for module actions"
    }

    fn profile(&self) -> Option<Profile> {
        Some(Profile::Basic)
    }

    fn tags(&self) -> &'static [&'static str] {
        &["formatting"]
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        let Some(action) = &task.action else { return };
        let module = action.module;

        if let Some(short) = module.strip_prefix("ansible.legacy.") {
            if is_builtin_module(short) {
                ctx.report(
                    "fqcn[action-core]",
                    action.key_span,
                    format!("Use `ansible.builtin.{short}` instead of `{module}`"),
                );
            }
            return;
        }
        if module.contains('.') {
            return; // Already fully qualified.
        }
        if is_builtin_module(module) {
            ctx.report(
                "fqcn[action-core]",
                action.key_span,
                format!("Use `ansible.builtin.{module}` instead of `{module}`"),
            );
        } else {
            ctx.report(
                "fqcn[action]",
                action.key_span,
                format!("Use FQCN for module actions, such as `namespace.collection.{module}`"),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::rules::testutil::{has_rule, lint_tasks};

    #[test]
    fn short_builtin_module_is_flagged() {
        let results = lint_tasks("- name: T\n  command: echo hi\n");
        assert!(has_rule(&results, "fqcn[action-core]"));
    }

    #[test]
    fn legacy_prefix_is_flagged() {
        let results = lint_tasks("- name: T\n  ansible.legacy.command: echo hi\n");
        assert!(has_rule(&results, "fqcn[action-core]"));
    }

    #[test]
    fn short_unknown_module_gets_generic_advice() {
        let results = lint_tasks("- name: T\n  mount:\n    path: /mnt\n");
        assert!(has_rule(&results, "fqcn[action]"));
    }

    #[test]
    fn fqcn_passes() {
        let results = lint_tasks("- name: T\n  ansible.builtin.ping:\n");
        assert!(!has_rule(&results, "fqcn[action-core]"));
        assert!(!has_rule(&results, "fqcn[action]"));
    }
}
