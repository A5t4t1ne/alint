//! `var-naming` — variable names should be lowercase snake_case
//! (`[pattern]`), not collide with a Python keyword (`[no-keyword]`), a
//! play/task keyword or Jinja global (`[no-reserved]`), or a variable
//! Ansible populates for you to read (`[read-only]`), and inside a role
//! carry that role's name as a prefix (`[no-role-prefix]`). Ansible
//! variables end up as Python/Jinja identifiers underneath, so all but
//! the last cause real (if confusing) breakage, not style complaints.
//!
//! The `ansible_` namespace is three different things and only two are a
//! complaint: `ansible_play_name` is context you can only read,
//! `ansible_facts` is one Ansible expects you to set, and
//! `ansible_ssh_common_args` is a connection knob that is nobody's
//! business but the inventory's. Treating the whole prefix as reserved —
//! which this rule used to do — condemns ordinary host configuration.
//!
//! `[no-role-prefix]` is the odd one out: it is about collisions rather
//! than about syntax. Ansible has no namespacing for variables — every
//! role's defaults land in the same flat scope — so two roles that both
//! define `port` silently overwrite one another, with whichever ran last
//! winning. The role-name prefix is the convention that stands in for
//! the namespace Ansible does not have.
//!
//! Checked locations: vars files (`vars/`, `defaults/`, `group_vars/`,
//! `host_vars/`), play `vars:` and `roles:` entries, task `vars:`,
//! `set_fact:` arguments and `register:` names.

use crate::ansible::keywords::{
    is_allowed_special_var_name, is_python_keyword, is_read_only_var_name, is_reserved_var_name,
    is_task_keyword,
};
use crate::ansible::{FileKind, LintFile, Play, Task};
use crate::rules::{Ctx, Rule};
use crate::upstream::Upstream;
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
            check_map_keys(root, Prefix::of_role(file.role), ctx);
        }
    }

    fn check_play(&self, play: &Play, ctx: &mut Ctx) {
        // A play's own `vars:` belong to the play, not to any role, so
        // nothing here imposes a prefix.
        if let Some(vars) = play.get("vars") {
            check_map_keys(vars, Prefix::NONE, ctx);
        }
        for entry in play.get("roles").and_then(Node::as_seq).unwrap_or(&[]) {
            // `roles: [common]` — a bare name, with no variables to check.
            let Some(pairs) = entry.as_map() else {
                continue;
            };
            let name = entry
                .get("role")
                .or_else(|| entry.get("name"))
                .and_then(Node::as_str)
                .unwrap_or_default();
            let prefix = prefix_from_role_name(name, ctx.file.upstream);
            // Variables can be passed either inline beside the role name
            // or under `vars:`; both are the role's variables.
            for (key, _) in pairs {
                let Some(key_name) = key.as_str() else {
                    continue;
                };
                if is_role_entry_keyword(key_name) {
                    continue;
                }
                report_if_invalid(key_name, key, prefix, ctx);
            }
            if let Some(vars) = entry.get("vars") {
                check_map_keys(vars, prefix, ctx);
            }
        }
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        let upstream = ctx.file.upstream;
        let included = included_role_prefix(task, upstream);
        // Before 25.x `set_fact` and `register` were held to the prefix
        // of the role the task itself includes, which `set_fact` never
        // does: in a role's tasks, neither was checked against the role.
        let role = if upstream < Upstream::V25 {
            included
        } else {
            Prefix::of_role(ctx.file.role)
        };
        if let Some(vars) = task.get("vars") {
            // A task's `vars:` are scoped to that task and need no
            // prefix — unless the task is handing them to a role, which
            // is exactly the case `include_role:` covers.
            check_map_keys(vars, included, ctx);
        }
        if let Some(action) = &task.action {
            if action.short_module() == "set_fact" {
                if let Some(args) = action.params() {
                    check_map_keys_except(args, &["cacheable"], role, ctx);
                }
            }
        }
        if let Some(register) = task.get("register") {
            if let Some(name) = register.as_str() {
                report_if_invalid(name, register, role, ctx);
            }
        }
    }
}

/// The prefix variables must carry, and where it came from.
#[derive(Clone, Copy)]
struct Prefix<'a> {
    /// The role's name, when there is a role to prefix with.
    role: Option<&'a str>,
    /// The variables are handed to a role named by its collection
    /// (`acme.tools.web`). Since 24.x upstream leaves their names to that
    /// collection's conventions and does not check them against the
    /// pattern either (since 24.9).
    fqcn: bool,
}

impl<'a> Prefix<'a> {
    const NONE: Prefix<'static> = Prefix {
        role: None,
        fqcn: false,
    };

    fn of_role(role: Option<&'a str>) -> Self {
        Prefix { role, fqcn: false }
    }
}

/// The prefix a task's `vars:` must carry, which is only ever set when
/// the task passes them into a role.
fn included_role_prefix<'a>(task: &'a Task<'_>, upstream: Upstream) -> Prefix<'a> {
    let Some(action) = task.action.as_ref() else {
        return Prefix::NONE;
    };
    if !matches!(action.short_module(), "include_role" | "import_role") {
        return Prefix::NONE;
    }
    prefix_from_role_name(
        action
            .arg("name")
            .and_then(Node::as_str)
            .unwrap_or_default(),
        upstream,
    )
}

/// The prefix a role reference imposes on the variables handed to it.
///
/// A collection-qualified name yields none: whether the prefix should
/// then be the collection, the role, or both is genuinely ambiguous, and
/// ansible-lint declines to guess. So do we. Before 24.x it did guess:
/// the role's own name, the last part of `acme.tools.web`.
fn prefix_from_role_name(name: &str, upstream: Upstream) -> Prefix<'_> {
    if upstream < Upstream::V24 {
        let separator = if name.contains('/') { '/' } else { '.' };
        return Prefix::of_role(
            name.rsplit(separator)
                .next()
                .filter(|part| !part.is_empty()),
        );
    }
    let fqcn = is_fqcn(name);
    if name.contains('.') {
        return Prefix { role: None, fqcn };
    }
    // `roles/../common` and `common` name the same role.
    Prefix {
        role: name.rsplit('/').next().filter(|part| !part.is_empty()),
        fqcn,
    }
}

/// Upstream's `is_fqcn`: three or more dotted words, `ns.collection.role`.
fn is_fqcn(name: &str) -> bool {
    let parts: Vec<&str> = name.split('.').collect();
    (3..=101).contains(&parts.len())
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_alphanumeric() || c == '_'))
}

/// Keys of a `roles:` entry that configure how the role runs rather than
/// naming a variable to pass into it. Task keywords cover all but two of
/// ansible-lint's list, and treating the few extra task-only keywords as
/// reserved here costs nothing: none of them is a plausible variable
/// name, so the only effect of the wider list is fewer false positives.
fn is_role_entry_keyword(key: &str) -> bool {
    is_task_keyword(key) || matches!(key, "role" | "port")
}

fn check_map_keys(node: &Node, prefix: Prefix, ctx: &mut Ctx) {
    check_map_keys_except(node, &[], prefix, ctx);
}

fn check_map_keys_except(node: &Node, except: &[&str], prefix: Prefix, ctx: &mut Ctx) {
    let Some(entries) = node.as_map() else { return };
    for (key, _) in entries {
        let Some(name) = key.as_str() else {
            ctx.report(
                "var-naming[non-string]",
                key.span,
                "Variable names must be strings",
            );
            continue;
        };
        if except.contains(&name) {
            continue;
        }
        report_if_invalid(name, key, prefix, ctx);
    }
}

/// One name, at most one finding — in the order ansible-lint checks
/// them. The order is what decides *which* complaint a name that breaks
/// several rules gets, and telling someone their reserved name also
/// wants a role prefix is advice about a name they cannot keep anyway.
fn report_if_invalid(name: &str, node: &Node, prefix: Prefix, ctx: &mut Ctx) {
    // Variables Ansible expects people to set, whatever they are named.
    if is_allowed_special_var_name(name) {
        return;
    }
    if !name.is_ascii() {
        ctx.report(
            "var-naming[non-ascii]",
            node.span,
            format!("Variable names must be ASCII (found `{name}`)"),
        );
        return;
    }
    if is_python_keyword(name) {
        ctx.report(
            "var-naming[no-keyword]",
            node.span,
            format!("Variable names must not be Python keywords (found `{name}`)"),
        );
        return;
    }
    if is_reserved_var_name(name) {
        ctx.report(
            "var-naming[no-reserved]",
            node.span,
            format!("Variable names must not be Ansible reserved names (found `{name}`)"),
        );
        return;
    }
    if is_read_only_var_name(name) {
        ctx.report(
            "var-naming[read-only]",
            node.span,
            format!("This special variable is read-only (found `{name}`)"),
        );
        return;
    }
    // Templated names cannot be judged statically. Before 24.10
    // ansible-lint reported them all the same.
    if name.contains("{{") {
        if ctx.file.upstream < Upstream::V24 {
            ctx.report(
                "var-naming[no-jinja]",
                node.span,
                format!("Variable names must not contain Jinja templating (found `{name}`)"),
            );
        }
        return;
    }
    if !is_valid_var_name(name) && !(prefix.fqcn && ctx.file.upstream >= Upstream::V24) {
        ctx.report(
            "var-naming[pattern]",
            node.span,
            format!("Variable names should match {PATTERN_DESC} (found `{name}`)"),
        );
        return;
    }
    if !is_valid_var_name(name) {
        return;
    }
    if let Some(prefix) = prefix.role.filter(|p| is_role_name(p)) {
        if needs_role_prefix(name, prefix, ctx.file.upstream) {
            ctx.report(
                "var-naming[no-role-prefix]",
                node.span,
                format!(
                    "Variable names within a role should start with `{prefix}_` (found `{name}`)"
                ),
            );
        }
    }
}

/// Whether `name` still owes `prefix` a prefix.
///
/// Variables in the `ansible_` namespace are Ansible's own — connection
/// settings, `ansible_python_interpreter` and the like — and renaming
/// them changes what they mean, so they are exempt however deep inside a
/// role they are set. A leading underscore marks a variable as private
/// but says nothing about what it should be called, so it is stripped
/// before either comparison.
///
/// The exemption came with 26.8; before, only the few allowed special
/// names (`ansible_host`, `ansible_user`, ...) escaped the prefix.
fn needs_role_prefix(name: &str, prefix: &str, upstream: Upstream) -> bool {
    let bare = name.trim_start_matches('_');
    (upstream < Upstream::Latest || !bare.starts_with("ansible_"))
        && !bare
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('_'))
}

/// Whether a string looks like something that could name a role: a bare
/// word, or a dotted name of at least three segments (a collection FQCN).
/// Anything else — an empty string, a template, a path fragment — is not
/// a role name, and a prefix requirement derived from it would be noise.
fn is_role_name(value: &str) -> bool {
    let segments: Vec<&str> = value.split('.').collect();
    if segments.len() == 2 || segments.len() > 100 {
        return false;
    }
    segments
        .iter()
        .all(|part| !part.is_empty() && part.chars().all(|c| c.is_alphanumeric() || c == '_'))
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
    use crate::rules::testutil::{has_rule, lint, lint_as_v6, lint_tasks};

    const INCLUDE_FQCN_ROLE: &str = "\
- name: T
  ansible.builtin.include_role:
    name: acme.tools.web
  vars:
    BadName: 1
    other_setting: 2
  register: included
";

    /// Since 24.x, variables handed to a role named by its collection are
    /// that collection's business: neither the pattern nor a prefix.
    #[test]
    fn variables_for_a_collection_role_are_left_alone() {
        let results = lint("playbooks/tasks/x.yml", INCLUDE_FQCN_ROLE);
        assert!(!has_rule(&results, "var-naming[pattern]"), "{results:?}");
        assert!(
            !has_rule(&results, "var-naming[no-role-prefix]"),
            "{results:?}"
        );
    }

    /// 6.x took the role's own name for the prefix, held the include's
    /// `register` to it too, and checked the pattern.
    #[test]
    fn ansible_lint_6_prefixed_a_collection_role_with_its_name() {
        let results = lint_as_v6("playbooks/tasks/x.yml", INCLUDE_FQCN_ROLE);
        assert!(has_rule(&results, "var-naming[pattern]"), "{results:?}");
        let prefixed = results
            .iter()
            .filter(|(id, _)| id == "var-naming[no-role-prefix]")
            .count();
        assert_eq!(prefixed, 2, "other_setting and included: {results:?}");
    }

    /// 6.x checked neither `set_fact` nor `register` in a role's tasks
    /// against the role, and reported templated names.
    #[test]
    fn ansible_lint_6_on_facts_and_templated_names() {
        let src =
            "- name: T\n  ansible.builtin.set_fact:\n    unprefixed: 1\n    \"{{ x }}_y\": 2\n";
        let v6 = lint_as_v6("roles/web/tasks/main.yml", src);
        assert!(!has_rule(&v6, "var-naming[no-role-prefix]"), "{v6:?}");
        assert!(has_rule(&v6, "var-naming[no-jinja]"), "{v6:?}");
        let latest = lint_tasks(src);
        assert!(
            has_rule(&latest, "var-naming[no-role-prefix]"),
            "{latest:?}"
        );
        assert!(!has_rule(&latest, "var-naming[no-jinja]"), "{latest:?}");
    }

    #[test]
    fn non_ascii_and_non_string_names_have_their_own_variants() {
        let results = lint("group_vars/all.yml", "é: 1\n1: 2\nok: 3\n");
        assert!(has_rule(&results, "var-naming[non-ascii]"));
        assert!(has_rule(&results, "var-naming[non-string]"));
        assert!(!has_rule(&results, "var-naming[pattern]"));
    }

    #[test]
    fn role_variables_need_the_role_name_as_a_prefix() {
        let bad = lint(
            "roles/user_management/defaults/main.yml",
            "default_shell: /bin/bash\nuser_management_home: /home\n",
        );
        assert_eq!(
            bad.iter()
                .filter(|(id, _)| id == "var-naming[no-role-prefix]")
                .count(),
            1,
            "only the unprefixed name should be reported: {bad:?}"
        );
    }

    #[test]
    fn variables_outside_a_role_need_no_prefix() {
        // The same file name, but nothing names a role to prefix with.
        let results = lint("group_vars/all.yml", "default_shell: /bin/bash\n");
        assert!(!has_rule(&results, "var-naming[no-role-prefix]"));
        let inventory = lint("host_vars/web01.yml", "default_shell: /bin/bash\n");
        assert!(!has_rule(&inventory, "var-naming[no-role-prefix]"));
    }

    #[test]
    fn ansible_owned_and_private_names_are_exempt() {
        let results = lint(
            "roles/web/defaults/main.yml",
            // Renaming a connection variable would change what it means.
            "ansible_python_interpreter: /usr/bin/python3\n_web_internal: 1\n_ansible_thing: 2\n",
        );
        assert!(
            !has_rule(&results, "var-naming[no-role-prefix]"),
            "{results:?}"
        );
    }

    #[test]
    fn set_fact_and_register_inside_a_role_are_checked() {
        let results = lint(
            "roles/web/tasks/main.yml",
            "- name: Fact\n  ansible.builtin.set_fact:\n    listen_port: 80\n- name: Run\n  ansible.builtin.command: true\n  register: result\n",
        );
        assert_eq!(
            results
                .iter()
                .filter(|(id, _)| id == "var-naming[no-role-prefix]")
                .count(),
            2,
            "{results:?}"
        );
    }

    #[test]
    fn only_role_bound_task_vars_carry_a_prefix() {
        // A task's own `vars:` are scoped to that task.
        let plain =
            lint_tasks("- name: T\n  ansible.builtin.ping:\n  vars:\n    listen_port: 80\n");
        assert!(!has_rule(&plain, "var-naming[no-role-prefix]"));

        // Passing them into a role is a different matter.
        let included = lint(
            "tasks/main.yml",
            "- name: Include\n  ansible.builtin.include_role:\n    name: web\n  vars:\n    listen_port: 80\n",
        );
        assert!(has_rule(&included, "var-naming[no-role-prefix]"));
    }

    #[test]
    fn a_collection_qualified_role_imposes_no_prefix() {
        // Whether the prefix would be the collection, the role or both is
        // genuinely ambiguous, so nothing is asserted.
        let results = lint(
            "tasks/main.yml",
            "- name: Include\n  ansible.builtin.include_role:\n    name: acme.infra.web\n  vars:\n    listen_port: 80\n",
        );
        assert!(!has_rule(&results, "var-naming[no-role-prefix]"));
    }

    #[test]
    fn play_role_entries_prefix_their_variables() {
        let results = lint(
            "site.yml",
            "- hosts: all\n  roles:\n    - role: web\n      document_root: /srv\n      tags: [web]\n      vars:\n        listen_port: 80\n",
        );
        let found: Vec<u32> = results
            .iter()
            .filter(|(id, _)| id == "var-naming[no-role-prefix]")
            .map(|(_, line)| *line)
            .collect();
        // `document_root` (inline) and `port` (under `vars:`), but not
        // `tags`, which configures the role rather than naming a
        // variable to pass into it.
        assert_eq!(found, vec![4, 7], "{results:?}");
    }

    #[test]
    fn a_name_that_must_change_anyway_gets_one_finding() {
        // `lambda` is a Python keyword; telling someone it also wants a
        // role prefix is advice about a name they cannot keep.
        let results = lint("roles/web/defaults/main.yml", "lambda: 1\n");
        assert!(has_rule(&results, "var-naming[no-keyword]"));
        assert!(!has_rule(&results, "var-naming[no-role-prefix]"));
    }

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

        // A play/task keyword or Jinja global: Ansible resolves the
        // keyword and the variable is simply never seen.
        for name in ["hosts", "port", "lookup", "environment"] {
            let reserved = lint_tasks(&format!(
                "- name: T\n  ansible.builtin.set_fact:\n    {name}: 1\n"
            ));
            assert!(
                has_rule(&reserved, "var-naming[no-reserved]"),
                "expected `{name}` to be reserved"
            );
        }

        // Context Ansible populates and a playbook only reads.
        let read_only = lint_tasks("- name: T\n  ansible.builtin.set_fact:\n    groups: []\n");
        assert!(has_rule(&read_only, "var-naming[read-only]"));
        assert!(!has_rule(&read_only, "var-naming[no-reserved]"));

        let ok = lint_tasks("- name: T\n  ansible.builtin.set_fact:\n    good_name: 1\n");
        assert!(!has_rule(&ok, "var-naming[no-keyword]"));
        assert!(!has_rule(&ok, "var-naming[no-reserved]"));
    }

    /// The `ansible_` namespace is three different things, and only two
    /// of them are a complaint. Connection variables are how a host is
    /// configured, so they are nobody's finding.
    #[test]
    fn the_ansible_namespace_is_not_flagged_wholesale() {
        for tunable in [
            "ansible_ssh_common_args",
            "ansible_pipelining",
            "ansible_port",
            "ansible_facts",
            "ansible_user",
        ] {
            let results = lint("roles/web/defaults/main.yml", &format!("{tunable}: true\n"));
            assert!(
                !results.iter().any(|(id, _)| id.starts_with("var-naming")),
                "`{tunable}` should be nobody's finding, got {results:?}"
            );
        }

        // ...but the read-only context variables still are.
        let results = lint("roles/web/defaults/main.yml", "ansible_play_name: x\n");
        assert!(has_rule(&results, "var-naming[read-only]"));
    }
}
