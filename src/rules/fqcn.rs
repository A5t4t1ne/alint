//! `fqcn` — module actions should use fully qualified collection names.
//!
//! Variants, as upstream defines them:
//!
//! * `fqcn[action-core]` — an ansible-core action under a short name
//!   (`copy`); `ansible.legacy.copy` is accepted, as upstream accepts it.
//! * `fqcn[action]` — a short name that Ansible resolves to some
//!   collection's module (`seboolean` is `ansible.posix.seboolean`).
//! * `fqcn[canonical]` — a full name that is only a redirect to another
//!   (`community.crypto.openssl_certificate` is now `x509_certificate`).
//! * `fqcn[keyword]` — a play's `collections:` keyword.
//!
//! The first three hinge on what a name *resolves* to, which alint asks
//! of what is installed the way ansible-lint asks Ansible's plugin
//! loader (see [`crate::ansible::collections::Collections::
//! resolve_action`]): ansible-core's routing table, then the collection's.
//! A name nothing answers to is not reported, as upstream does not report
//! it — it may be a typo, or a module from a `library/` directory — except
//! under `--extra`, which asks for any unqualified name to be qualified.
//! Without ansible-core installed, only the builtin variant is reported,
//! from alint's own table of ansible-core's actions.

use crate::ansible::keywords::is_builtin_module;
use crate::ansible::{Play, Task};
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

    fn check_play(&self, play: &Play, ctx: &mut Ctx) {
        if let Some((key, _)) = play.node.entry("collections") {
            ctx.report(
                "fqcn[keyword]",
                key.span,
                "Avoid the `collections` keyword by using FQCN for all plugins, modules, roles and playbooks",
            );
        }
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        let Some(action) = &task.action else { return };
        let module = action.module;
        if module.contains("{{") {
            return;
        }

        // In `action:`/`local_action:` form the module name lives inside
        // the value, while `key_span` points at the `action` key itself —
        // rewriting there would replace the keyword and destroy the task.
        // Those findings are reported without a fix.
        let rewritable = task.get("action").is_none() && task.get("local_action").is_none();
        let fix = |target: &str| {
            rewritable.then(|| {
                Fix::replace_token(
                    format!("Use `{target}`"),
                    action.key_span.start,
                    module,
                    target.to_string(),
                )
            })
        };

        let resolved = ctx
            .file
            .collections
            .filter(|collections| collections.has_core())
            .map(|collections| collections.resolve_action(module));
        let target = match resolved {
            Some(Some(target)) => target,
            Some(None) => {
                if ctx.file.extra_checks && !module.contains('.') && !is_builtin_module(module) {
                    ctx.report(
                        "fqcn[action]",
                        action.key_span,
                        format!(
                            "Use FQCN for module actions, such as `namespace.collection.{module}`"
                        ),
                    );
                }
                return;
            }
            // No ansible-core to ask: the builtin half needs no lookup.
            None => {
                if !module.contains('.') && is_builtin_module(module) {
                    let target = format!("ansible.builtin.{module}");
                    ctx.report_fix(
                        "fqcn[action-core]",
                        action.key_span,
                        format!("Use `{target}` instead of `{module}`"),
                        fix(&target),
                    );
                } else if ctx.file.extra_checks && !module.contains('.') {
                    ctx.report(
                        "fqcn[action]",
                        action.key_span,
                        format!(
                            "Use FQCN for module actions, such as `namespace.collection.{module}`"
                        ),
                    );
                }
                return;
            }
        };

        if *target == *module {
            return;
        }
        if let Some(short) = target.strip_prefix("ansible.builtin.") {
            if module.strip_prefix("ansible.legacy.") == Some(short) {
                return;
            }
            ctx.report_fix(
                "fqcn[action-core]",
                action.key_span,
                format!("Use `{target}` instead of `{module}`"),
                fix(&target),
            );
        } else if module.matches('.').count() < 2 {
            ctx.report_fix(
                "fqcn[action]",
                action.key_span,
                format!("Use FQCN for module actions, such as `{target}`"),
                fix(&target),
            );
        } else if !module.starts_with("community.general.")
            || module.starts_with("community.network.")
        {
            // Upstream exempts community.general's flattened old names.
            ctx.report_fix(
                "fqcn[canonical]",
                action.key_span,
                format!("Use the canonical module name `{target}` instead of `{module}`"),
                fix(&target),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::rules::testutil::{has_rule, lint, lint_tasks, lint_tasks_with_extras};

    #[test]
    fn short_builtin_module_is_flagged() {
        let results = lint_tasks("- name: T\n  command: echo hi\n");
        assert!(has_rule(&results, "fqcn[action-core]"));
    }

    /// `ansible.legacy.` is one of the two spellings upstream suggests.
    #[test]
    fn legacy_prefix_is_accepted() {
        let results = lint_tasks("- name: T\n  ansible.legacy.command: echo hi\n");
        assert!(!has_rule(&results, "fqcn[action-core]"));
    }

    /// A short name ansible-core routes to a collection is that
    /// collection's module.
    #[test]
    fn a_routed_short_name_is_reported_with_its_collection() {
        let results = lint_tasks("- name: T\n  widget:\n    name: x\n");
        assert!(has_rule(&results, "fqcn[action]"));
        assert!(!has_rule(&results, "fqcn[action-core]"));
    }

    #[test]
    fn a_redirected_full_name_is_not_canonical() {
        let results = lint_tasks("- name: T\n  acme.tools.old_widget:\n    name: x\n");
        assert!(has_rule(&results, "fqcn[canonical]"));
        let results = lint_tasks("- name: T\n  ansible.builtin.widget:\n    name: x\n");
        assert!(has_rule(&results, "fqcn[canonical]"));
        let results = lint_tasks("- name: T\n  acme.tools.widget:\n    name: x\n");
        assert!(!results.iter().any(|(id, _)| id.starts_with("fqcn")));
    }

    /// A name alint cannot resolve is only reported under `--extra`.
    /// ansible-lint reports this variant only for names its plugin
    /// loader *did* resolve, so on by default it would fire on every
    /// module of a collection that is not installed.
    #[test]
    fn an_unresolvable_short_module_is_only_flagged_under_extras() {
        let src = "- name: T\n  mount:\n    path: /mnt\n";
        assert!(!has_rule(&lint_tasks(src), "fqcn[action]"));
        assert!(has_rule(&lint_tasks_with_extras(src), "fqcn[action]"));
        // The builtin half needs no lookup and stays on.
        assert!(has_rule(
            &lint_tasks("- name: T\n  command: echo hi\n  changed_when: false\n"),
            "fqcn[action-core]"
        ));
    }

    #[test]
    fn without_ansible_core_builtins_are_still_known() {
        let config = crate::config::Config::default();
        let results = crate::rules::testutil::lint_with_config(
            "roles/r/tasks/main.yml",
            "- name: T\n  command: echo hi\n- name: U\n  ansible.legacy.copy:\n    src: a\n    dest: b\n",
            &config,
        );
        let fqcn: Vec<_> = results
            .iter()
            .filter(|(id, _)| id.starts_with("fqcn"))
            .collect();
        assert_eq!(fqcn, [&("fqcn[action-core]".to_string(), 2)]);
    }

    #[test]
    fn the_collections_keyword_is_reported() {
        let src = "- name: P\n  hosts: all\n  collections:\n    - acme.tools\n  tasks: []\n";
        assert!(has_rule(&lint("site.yml", src), "fqcn[keyword]"));
    }

    #[test]
    fn fqcn_passes() {
        let results = lint_tasks("- name: T\n  ansible.builtin.ping:\n");
        assert!(!results.iter().any(|(id, _)| id.starts_with("fqcn")));
    }
}
