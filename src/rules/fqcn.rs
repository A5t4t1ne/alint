//! `fqcn` — module actions should use fully qualified collection names.
//!
//! Variants: `fqcn[action-core]` (short or `ansible.legacy.` names of
//! builtin modules) and `fqcn[action]` (short names of non-builtin
//! modules, where the canonical collection cannot be known statically).
//!
//! # Why `[action]` is opt-in
//!
//! `[action-core]` needs no lookup: a name in the builtin table is a
//! builtin, and alint and ansible-lint agree on those to the finding.
//!
//! `[action]` is the opposite. ansible-lint reports it only once its
//! plugin loader has *resolved* the name to a real collection module —
//! so it stays quiet on anything it cannot find. alint has no loader,
//! so the same check becomes "every unqualified name that is not a
//! builtin", which is a different rule wearing the same id. On a
//! project whose tasks call collection modules unqualified (a
//! `collections:` keyword in the play, the common shape in integration
//! tests) that is hundreds of findings upstream does not make — 468
//! against 3 on AWX.
//!
//! The advice is still good: qualify your module names. It just cannot
//! be the default when the tool cannot tell a collection module from a
//! typo. `--extra` turns it on.

use crate::ansible::keywords::is_builtin_module;
use crate::ansible::Task;
use crate::config::Profile;
use crate::fix::Fix;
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

        // In `action:`/`local_action:` form the module name lives inside
        // the value, while `key_span` points at the `action` key itself —
        // rewriting there would replace the keyword and destroy the task.
        // Those findings are reported without a fix.
        let rewritable = task.get("action").is_none() && task.get("local_action").is_none();
        let fix = |short: &str| {
            rewritable.then(|| {
                Fix::replace_token(
                    format!("Use `ansible.builtin.{short}`"),
                    action.key_span.start,
                    module,
                    format!("ansible.builtin.{short}"),
                )
            })
        };

        if let Some(short) = module.strip_prefix("ansible.legacy.") {
            if is_builtin_module(short) {
                ctx.report_fix(
                    "fqcn[action-core]",
                    action.key_span,
                    format!("Use `ansible.builtin.{short}` instead of `{module}`"),
                    fix(short),
                );
            }
            return;
        }
        if module.contains('.') {
            return; // Already fully qualified.
        }
        if is_builtin_module(module) {
            ctx.report_fix(
                "fqcn[action-core]",
                action.key_span,
                format!("Use `ansible.builtin.{module}` instead of `{module}`"),
                fix(module),
            );
        } else if ctx.file.extra_checks {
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

    /// A name alint cannot resolve is only reported under `--extra`.
    /// ansible-lint reports this variant only for names its plugin
    /// loader *did* resolve, so on by default it would fire on every
    /// collection module a play calls unqualified.
    #[test]
    fn an_unresolvable_short_module_is_only_flagged_under_extras() {
        let src = "- name: T\n  mount:\n    path: /mnt\n";
        assert!(!has_rule(&lint_tasks(src), "fqcn[action]"));
        assert!(has_rule(
            &crate::rules::testutil::lint_tasks_with_extras(src),
            "fqcn[action]"
        ));
        // The builtin half needs no lookup and stays on.
        assert!(has_rule(
            &lint_tasks("- name: T\n  command: echo hi\n  changed_when: false\n"),
            "fqcn[action-core]"
        ));
    }

    #[test]
    fn fqcn_passes() {
        let results = lint_tasks("- name: T\n  ansible.builtin.ping:\n");
        assert!(!has_rule(&results, "fqcn[action-core]"));
        assert!(!has_rule(&results, "fqcn[action]"));
    }
}
