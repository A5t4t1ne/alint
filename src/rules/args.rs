//! `args` — module arguments checked against the module's own spec.
//!
//! `ansible.builtin` specs come from [`crate::ansible::argspecs`], a
//! table generated from ansible-core and committed (see
//! `tools/gen-argspecs.py`), so they are checked without ansible
//! installed. A module named by its FQCN from any other collection is
//! checked against the collection installed on this machine, read by
//! [`crate::ansible::collections`] — the same source ansible-lint uses.
//! A module neither knows (not installed, unqualified, or one whose spec
//! cannot be trusted) produces no findings at all rather than guesses.
//!
//! # Why the checks are asymmetric
//!
//! Ansible coerces arguments far more freely than its documented types
//! suggest, and a check that ignores this flags working playbooks. The
//! rules that fall out of mirroring [`ansible.module_utils.common
//! .validation`][validation]:
//!
//! * **`str`/`path` are never type-checked.** `check_type_str` converts
//!   whatever it is given, so `mode: 0644` is not a type error (it is a
//!   *quoting* error, which `risky-octal` already reports).
//! * **`list`/`dict` are never type-checked.** A string is accepted and
//!   split — `groups: a,b` and `groups: [a, b]` both work.
//! * **`bool`/`int`/`float` are checked**, but only for values that
//!   genuinely cannot convert. `update_cache: "yes"` is fine, because
//!   Ansible's boolean set includes the string `"yes"`; `update_cache:
//!   "maybe"` is not.
//!
//! Choices get the same treatment for a subtler reason: YAML resolves an
//! unquoted `yes` to a boolean before alint ever sees it, so `apt:
//! upgrade: yes` arrives as `Bool(true)` while the spec lists the
//! *string* `"yes"`. Comparing those would flag valid input, so only
//! string values are checked against `choices` — the misspellings worth
//! catching (`state: presnt`) are strings anyway.
//!
//! [validation]: https://github.com/ansible/ansible/blob/devel/lib/ansible/module_utils/common/validation.py

use crate::ansible::argspecs::{self, ArgType, ModuleSpec};
use crate::ansible::keywords::is_builtin_module;
use crate::ansible::{Action, Task};
use crate::config::Profile;
use crate::rules::coerce::{is_templated, uncoercible};
use crate::rules::{Ctx, Rule};
use crate::yaml::{Node, Value};

pub struct ArgsRule;

impl Rule for ArgsRule {
    fn id(&self) -> &'static str {
        "args"
    }

    fn description(&self) -> &'static str {
        "Module arguments should match the module's argument specification"
    }

    fn profile(&self) -> Option<Profile> {
        Some(Profile::Moderate)
    }

    /// `experimental` is not decoration: it is in ansible-lint's
    /// [`crate::config::DEFAULT_WARN_LIST`], so carrying the tag is what
    /// makes these findings *warnings* by default the way upstream's are
    /// — same findings, same grade, and a clean run still exits 0.
    /// A project that sets its own `warn_list` drops the default and
    /// gets errors instead, again in both tools.
    fn tags(&self) -> &'static [&'static str] {
        &["syntax", "experimental"]
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        let Some(action) = &task.action else { return };
        let (spec, module) = if let Some(module) = builtin_module(action) {
            if is_action_plugin(module)
                || (!ctx.file.extra_checks && passes_through_an_action_plugin(module))
            {
                return;
            }
            let Some(spec) = argspecs::spec(module) else {
                return;
            };
            (spec, module)
        } else {
            let Some(spec) = third_party_spec(action, ctx) else {
                return;
            };
            (spec, action.module)
        };

        // `action:`/`local_action:` in mapping form carry the module name
        // as an entry of the very map holding the arguments; it is not a
        // parameter of the module.
        let action_form = task.get("action").is_some() || task.get("local_action").is_some();

        if let Some(args) = action.args {
            check_supplied(spec, module, args, action_form, ctx);
        }
        check_required(task, action, spec, module, ctx);
    }
}

/// The short name of the `ansible.builtin` module a task invokes, if it
/// invokes one at all.
///
/// Deliberately stricter than [`Action::short_module`]: that resolves a
/// handful of third-party FQCNs to bare names for rule tables keyed on
/// them, which is the wrong reading here. A collection's own `service`
/// module has nothing to do with `ansible.builtin.service`, and checking
/// one against the other's spec would invent findings — so a name that is
/// still qualified after stripping the `ansible.` prefixes is rejected.
fn builtin_module<'a>(action: &Action<'a>) -> Option<&'a str> {
    let name = action
        .module
        .strip_prefix("ansible.builtin.")
        .or_else(|| action.module.strip_prefix("ansible.legacy."))
        .unwrap_or(action.module);
    if name.contains('.') {
        return None;
    }
    is_builtin_module(name).then_some(name)
}

/// The installed spec of a module named by a third-party FQCN.
///
/// Only a fully qualified name is looked up. An unqualified one could be
/// any collection's, depending on the play's `collections:` keyword and
/// on what is installed, and resolving it wrongly would check the task
/// against some other module's spec. Action-plugin modules need no list
/// here: the loader recognizes them by their missing `main()`.
fn third_party_spec(action: &Action, ctx: &Ctx) -> Option<&'static ModuleSpec> {
    if action.module.matches('.').count() < 2
        || action.module.starts_with("ansible.builtin.")
        || action.module.starts_with("ansible.legacy.")
    {
        return None;
    }
    ctx.file.collections?.module_spec(action.module)
}

/// Checks over the arguments actually written in the task.
fn check_supplied(
    spec: &'static ModuleSpec,
    module: &str,
    args: &Node,
    action_form: bool,
    ctx: &mut Ctx,
) {
    let Some(entries) = args.as_map() else { return };
    for (key, value) in entries {
        let Some(name) = key.as_str() else { continue };
        if action_form && name == "module" {
            continue;
        }
        let Some(param) = spec.param(name) else {
            if !spec.arbitrary_params {
                ctx.report(
                    "args[unknown]",
                    key.span,
                    format!("`{name}` is not a parameter of `{module}`"),
                );
            }
            continue;
        };

        // A templated value's runtime type and content are unknown.
        if is_templated(value) {
            continue;
        }

        if !param.choices.is_empty() {
            if let Some(invalid) = invalid_choice(param.ty, param.choices, value) {
                ctx.report(
                    "args[choice]",
                    value.span,
                    format!(
                        "`{name}` must be one of {} (found `{invalid}`)",
                        param.choices.join(", ")
                    ),
                );
                continue;
            }
        }

        if let Some(expected) = uncoercible(param.ty, value) {
            ctx.report(
                "args[type]",
                value.span,
                format!("`{name}` expects {expected}, which this value cannot convert to"),
            );
        }
    }
}

/// The first value that is not among `choices`, if any — Ansible's
/// `_validate_argument_values`, reproduced:
///
/// * For a `list` parameter every element must be a choice, and a string
///   is a list too, split on commas the way `check_type_list` splits it
///   (without trimming: `"a, b"` has the element `" b"`).
/// * The strings `"True"`/`"False"` are accepted for a choice list
///   holding exactly one boolean-like spelling of that value
///   (`raid_reset_config: "True"` against `[true, false]` is `true`).
///   Ansible does this to undo YAML turning such words into booleans.
///
/// Only string values are compared (see the module docs).
fn invalid_choice<'v>(ty: ArgType, choices: &[&str], value: &'v Node) -> Option<&'v str> {
    let invalid = |text: &'v str| (!choices.contains(&text)).then_some(text);
    match (&value.value, ty) {
        (Value::Str(text), ArgType::List) => text.split(',').find_map(invalid),
        (Value::Str(text), _) => {
            let boolean_spellings: &[&str] = match text.as_str() {
                "True" => &["y", "yes", "on", "1", "true", "t"],
                "False" => &["n", "no", "off", "0", "false", "f"],
                _ => &[],
            };
            let overlap = choices
                .iter()
                .filter(|choice| boolean_spellings.contains(choice))
                .count();
            if overlap == 1 {
                return None;
            }
            invalid(text)
        }
        (Value::Seq(items), ArgType::List) => items
            .iter()
            .filter(|item| !is_templated(item))
            .find_map(|item| match &item.value {
                Value::Str(text) => invalid(text),
                _ => None,
            }),
        _ => None,
    }
}

/// Modules implemented as an action plugin rather than as a module with
/// a `main()` — `package` dispatching to `apt`/`dnf`, `template`
/// rendering locally before it copies, the `include_*` family.
///
/// Their documented argument spec is not the one that runs: the action
/// plugin fills in, renames and consumes parameters before anything is
/// validated, so `package: name=htop` is complete even though the docs
/// mark `state` required. ansible-lint skips every one of these for the
/// same reason (it detects them by importing the module and finding no
/// `main()`), and checking them here would report arguments that are in
/// fact supplied.
fn is_action_plugin(module: &str) -> bool {
    ACTION_PLUGIN_MODULES.binary_search(&module).is_ok()
}

/// Kept sorted for `binary_search`; a unit test enforces it.
///
/// `service` and `dnf` belong here for the same reason as `package`:
/// their action plugin hands the task to whichever backend the host uses
/// (`systemd`, `sysvinit`, `dnf5`, ...), and that backend decides which
/// parameters are valid — `service: masked: false` is fine on a systemd
/// host though `service` itself does not document `masked`.
static ACTION_PLUGIN_MODULES: &[&str] = &[
    "add_host",
    "assert",
    "debug",
    "dnf",
    "fail",
    "fetch",
    "gather_facts",
    "group_by",
    "import_playbook",
    "import_role",
    "import_tasks",
    "include_role",
    "include_tasks",
    "include_vars",
    "meta",
    "package",
    "pause",
    "raw",
    "reboot",
    "script",
    "service",
    "set_fact",
    "set_stats",
    "shell",
    "template",
    "validate_argument_spec",
    "wait_for_connection",
];

/// Modules ansible-lint does not validate either — they too have an
/// action plugin, and it never reaches their `main()` — but whose action
/// plugin passes the arguments through to the module itself, so the
/// documented spec *is* the one that runs and a misspelled parameter is a
/// real error. Checked under `--extra` only, since upstream never reports
/// them. The set was measured, not inferred: one task per `ansible.builtin`
/// module with a bogus parameter, run through ansible-lint, which flagged
/// 38 of 71 modules — these, plus [`ACTION_PLUGIN_MODULES`], are the rest.
/// Kept sorted for `binary_search`.
static PASS_THROUGH_ACTION_PLUGIN_MODULES: &[&str] = &[
    "assemble",
    "async_status",
    "command",
    "copy",
    "unarchive",
    "uri",
];

fn passes_through_an_action_plugin(module: &str) -> bool {
    PASS_THROUGH_ACTION_PLUGIN_MODULES
        .binary_search(&module)
        .is_ok()
}

/// `args[missing]`, guarded by everything that could supply a parameter
/// from outside the task's own mapping.
fn check_required(
    task: &Task,
    action: &Action,
    spec: &'static ModuleSpec,
    module: &str,
    ctx: &mut Ctx,
) {
    // `args:` merges a mapping in at runtime; `module_defaults` supplies
    // values from the play or an enclosing block; a free-form string is
    // the module's own shorthand for its main parameter. In each case the
    // task text simply does not show what was provided, so requiring
    // anything here would be guessing.
    if task.get("args").is_some() || task.module_defaults_in_scope || action.free_form.is_some() {
        return;
    }
    let supplied = action.args.and_then(Node::as_map).unwrap_or(&[]);
    for param in spec.params.iter().filter(|param| param.required) {
        let present = supplied
            .iter()
            .filter_map(|(key, _)| key.as_str())
            .any(|name| param.matches(name));
        if !present {
            ctx.report(
                "args[missing]",
                action.key_span,
                format!("`{module}` requires the `{}` parameter", param.name),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::rules::testutil::{has_rule, lint_tasks, lint_tasks_with_extras};

    fn ids(src: &str) -> Vec<String> {
        lint_tasks(src).into_iter().map(|(id, _)| id).collect()
    }

    #[test]
    fn true_and_false_strings_resolve_to_a_lone_boolean_like_choice() {
        use super::invalid_choice;
        use crate::ansible::argspecs::ArgType;
        use crate::yaml::Value;
        let text = |s: &str| {
            let mut node = crate::yaml::parse_str("x: placeholder\n").unwrap().docs[0]
                .get("x")
                .unwrap()
                .clone();
            node.value = Value::Str(s.to_string());
            node
        };
        let choices = ["true", "false"];
        assert_eq!(invalid_choice(ArgType::Str, &choices, &text("True")), None);
        assert_eq!(invalid_choice(ArgType::Str, &choices, &text("False")), None);
        // Only those two exact spellings get the benefit of the doubt...
        assert_eq!(
            invalid_choice(ArgType::Str, &choices, &text("TRUE")),
            Some("TRUE")
        );
        // ...and only when exactly one choice could be meant.
        let ambiguous = ["yes", "true", "no"];
        assert_eq!(
            invalid_choice(ArgType::Str, &ambiguous, &text("True")),
            Some("True")
        );
    }

    /// The task from a real project: ansible-lint's own id in a `# noqa`
    /// must silence alint's split variants of it.
    #[test]
    fn noqa_args_module_covers_every_args_variant() {
        let src = "- name: Block\n  block:\n    - name: Make changes\n      ansible.builtin.lineinfile:  # noqa: args[module]\n        path: /etc/x.conf\n        regexp: \"{{ item.regexp }}\"\n        line: \"{{ item.line }}\"\n        loop:\n          - {regexp: a, line: b}\n";
        assert!(!lint_tasks(src).iter().any(|(id, _)| id.starts_with("args")));
        // Without it, the misplaced `loop` is reported: it is an argument
        // of `lineinfile` here, not the task's loop.
        let bare = src.replace("  # noqa: args[module]", "");
        assert!(has_rule(&lint_tasks(&bare), "args[unknown]"));
    }

    /// `service` hands its arguments to the host's service manager;
    /// `masked` is valid for `systemd`, so it is not reported — not even
    /// under `--extra`.
    #[test]
    fn service_arguments_are_left_to_the_backend() {
        let src = "- name: T\n  ansible.builtin.service:\n    name: auditd\n    state: started\n    masked: false\n";
        assert!(!lint_tasks(src).iter().any(|(id, _)| id.starts_with("args")));
        assert!(!lint_tasks_with_extras(src)
            .iter()
            .any(|(id, _)| id.starts_with("args")));
    }

    /// ansible-lint never validates `copy` (it has an action plugin), but
    /// the plugin passes arguments straight to the module: a typo is a
    /// real error, reported under `--extra`.
    #[test]
    fn pass_through_action_plugins_are_checked_only_under_extras() {
        let src = "- name: T\n  ansible.builtin.copy:\n    src: a\n    dest: /b\n    mode: \"0644\"\n    colour: red\n";
        assert!(!has_rule(&lint_tasks(src), "args[unknown]"));
        assert!(has_rule(&lint_tasks_with_extras(src), "args[unknown]"));
    }

    #[test]
    fn the_action_plugin_table_is_sorted_for_binary_search() {
        assert!(super::ACTION_PLUGIN_MODULES.windows(2).all(|w| w[0] < w[1]));
        assert!(super::PASS_THROUGH_ACTION_PLUGIN_MODULES
            .windows(2)
            .all(|w| w[0] < w[1]));
    }

    /// `package` documents `state` as required, but the action plugin
    /// hands the call to `apt`/`dnf`/... which supply their own default.
    /// ansible-lint skips these modules wholesale; so do we.
    #[test]
    fn modules_implemented_as_action_plugins_are_not_checked() {
        let src = "- name: Install\n  ansible.builtin.package:\n    name: htop\n";
        assert!(
            !ids(src).iter().any(|id| id.starts_with("args")),
            "{:?}",
            ids(src)
        );

        // A real module with a real argument spec still is.
        let git = "- name: Clone\n  ansible.builtin.git:\n    dest: /opt/x\n    version: v1\n";
        assert!(has_rule(&lint_tasks(git), "args[missing]"));
    }

    // ---- args[unknown] -------------------------------------------------

    #[test]
    fn a_misspelled_parameter_is_flagged() {
        let src = "- name: Install\n  ansible.builtin.apt:\n    nmae: nginx\n";
        assert!(has_rule(&lint_tasks(src), "args[unknown]"));
    }

    #[test]
    fn documented_parameters_and_aliases_are_accepted() {
        let src = "\
- name: Install
  ansible.builtin.apt:
    pkg: nginx
    state: present
    update_cache: true
";
        assert!(!ids(src).iter().any(|id| id.starts_with("args[")));
    }

    #[test]
    fn open_ended_modules_accept_any_key() {
        // `set_fact` takes arbitrary fact names; flagging them would
        // break every playbook that uses it.
        let src = "- name: Remember\n  ansible.builtin.set_fact:\n    my_custom_fact: 1\n";
        assert!(!ids(src).iter().any(|id| id.starts_with("args[")));

        let src = "- name: Register\n  ansible.builtin.add_host:\n    name: web1\n    my_var: x\n";
        assert!(!ids(src).iter().any(|id| id.starts_with("args[")));
    }

    #[test]
    fn third_party_modules_are_never_checked() {
        // A collection's own module may share a builtin's last segment;
        // checking it against the builtin's spec would invent findings.
        let src = "- name: T\n  community.general.pacman:\n    whatever: 1\n";
        assert!(!ids(src).iter().any(|id| id.starts_with("args[")));

        let src = "- name: T\n  some.other.service:\n    not_a_real_param: 1\n";
        assert!(!ids(src).iter().any(|id| id.starts_with("args[")));
    }

    #[test]
    fn the_action_form_does_not_flag_its_own_module_key() {
        let src = "\
- name: T
  action:
    module: ansible.builtin.file
    path: /tmp/x
    state: touch
";
        assert!(!ids(src).iter().any(|id| id.starts_with("args[")));
    }

    // ---- args[choice] --------------------------------------------------

    #[test]
    fn an_invalid_choice_is_flagged() {
        let src = "- name: Install\n  ansible.builtin.apt:\n    name: nginx\n    state: presnt\n";
        assert!(has_rule(&lint_tasks(src), "args[choice]"));
    }

    #[test]
    fn yaml_retyped_choices_are_not_flagged() {
        // `upgrade` documents the *strings* "yes"/"no"/"safe"/"dist",
        // but YAML resolves an unquoted `yes` to a boolean long before
        // the rule sees it. Comparing those would flag valid input.
        let src = "- name: Upgrade\n  ansible.builtin.apt:\n    upgrade: yes\n";
        assert!(!has_rule(&lint_tasks(src), "args[choice]"));

        let src =
            "- name: Fetch\n  ansible.builtin.uri:\n    url: http://x\n    follow_redirects: no\n";
        assert!(!has_rule(&lint_tasks(src), "args[choice]"));

        // Same for numeric choices, which arrive as integers.
        let src = "\
- name: Rule
  ansible.builtin.iptables:
    log_level: 4
";
        assert!(!has_rule(&lint_tasks(src), "args[choice]"));
    }

    #[test]
    fn quoted_choices_still_match() {
        let src = "\
- name: Rule
  ansible.builtin.iptables:
    log_level: '4'
";
        assert!(!has_rule(&lint_tasks(src), "args[choice]"));
    }

    // ---- args[type] ----------------------------------------------------

    #[test]
    fn an_uncoercible_boolean_is_flagged() {
        let src =
            "- name: Install\n  ansible.builtin.apt:\n    name: nginx\n    update_cache: maybe\n";
        assert!(has_rule(&lint_tasks(src), "args[type]"));
    }

    #[test]
    fn ansible_boolean_spellings_are_accepted() {
        // Every one of these is a value Ansible converts without complaint.
        for value in ["yes", "'yes'", "\"no\"", "true", "'1'", "0", "on", "off"] {
            let src = format!(
                "- name: Install\n  ansible.builtin.apt:\n    name: nginx\n    update_cache: {value}\n"
            );
            assert!(
                !has_rule(&lint_tasks(&src), "args[type]"),
                "update_cache: {value} should be accepted"
            );
        }
    }

    #[test]
    fn strings_are_never_type_checked() {
        // `check_type_str` converts anything, so this is not a *type*
        // error — `risky-octal` and `yaml[octal-values]` own the real
        // complaint about an unquoted mode.
        let src = "- name: Touch\n  ansible.builtin.file:\n    path: /tmp/x\n    mode: 0644\n";
        assert!(!has_rule(&lint_tasks(src), "args[type]"));
    }

    #[test]
    fn a_string_is_accepted_where_a_list_is_declared() {
        // Ansible splits a comma-separated string into a list.
        let src = "- name: Find\n  ansible.builtin.find:\n    paths: /a,/b\n";
        assert!(!has_rule(&lint_tasks(src), "args[type]"));
    }

    #[test]
    fn an_uncoercible_integer_is_flagged() {
        let src = "\
- name: Wait
  ansible.builtin.wait_for:
    port: soon
";
        assert!(has_rule(&lint_tasks(src), "args[type]"));
    }

    #[test]
    fn templated_values_are_never_checked() {
        // The runtime value is unknowable, so nothing can be asserted.
        let src = "\
- name: Install
  ansible.builtin.apt:
    name: nginx
    update_cache: \"{{ should_update }}\"
    state: \"{{ desired_state }}\"
";
        assert!(!ids(src).iter().any(|id| id.starts_with("args[")));
    }

    // ---- args[missing] -------------------------------------------------

    #[test]
    fn a_missing_required_parameter_is_flagged() {
        let src = "- name: Touch\n  ansible.builtin.file:\n    state: touch\n";
        assert!(has_rule(&lint_tasks(src), "args[missing]"));
    }

    #[test]
    fn a_required_parameter_given_by_alias_counts_as_present() {
        let src = "- name: Install\n  ansible.builtin.apt:\n    pkg: nginx\n";
        assert!(!has_rule(&lint_tasks(src), "args[missing]"));
    }

    #[test]
    fn args_key_suppresses_the_required_check() {
        // `args:` merges parameters in at runtime; their names are not
        // visible here, so requiring anything would be guessing.
        let src = "\
- name: Touch
  ansible.builtin.file:
    state: touch
  args:
    path: /tmp/x
";
        assert!(!has_rule(&lint_tasks(src), "args[missing]"));
    }

    #[test]
    fn free_form_suppresses_the_required_check() {
        let src = "- name: Run\n  ansible.builtin.command: echo hi\n  changed_when: false\n";
        assert!(!has_rule(&lint_tasks(src), "args[missing]"));
    }

    // ---- third-party modules, read from an installed collection ------

    mod third_party {
        use std::path::PathBuf;
        use std::sync::Arc;

        use crate::ansible::collections::Collections;
        use crate::config::Config;
        use crate::rules::testutil::{lint, lint_with_config};

        const WIDGET: &str = r#"DOCUMENTATION = r'''
module: widget
options:
  name:
    type: str
    required: true
    aliases: [id]
  state:
    type: str
    choices: [present, absent]
  features:
    type: list
    choices: [fast, safe]
  count:
    type: int
'''

def main():
    pass
"#;

        /// A one-module collection, `acme.tools.widget`, installed under
        /// a throwaway directory.
        struct Installed(PathBuf);

        impl Installed {
            fn new(name: &str) -> Self {
                let dir =
                    std::env::temp_dir().join(format!("alint-args-{name}-{}", std::process::id()));
                let _ = std::fs::remove_dir_all(&dir);
                let module = dir.join("ansible_collections/acme/tools/plugins/modules/widget.py");
                std::fs::create_dir_all(module.parent().unwrap()).unwrap();
                std::fs::write(module, WIDGET).unwrap();
                Installed(dir)
            }

            fn config(&self) -> Config {
                Config {
                    collections: Some(Arc::new(Collections::in_roots(vec![self.0.clone()], None))),
                    ..Config::default()
                }
            }

            fn ids(&self, task_body: &str) -> Vec<String> {
                let src = format!("- name: T\n{task_body}");
                lint_with_config("roles/r/tasks/main.yml", &src, &self.config())
                    .into_iter()
                    .map(|(id, _)| id)
                    .filter(|id| id.starts_with("args"))
                    .collect()
            }
        }

        impl Drop for Installed {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        #[test]
        fn an_installed_modules_spec_is_enforced() {
            let installed = Installed::new("enforced");
            assert!(installed
                .ids("  acme.tools.widget:\n    name: a\n    state: present\n")
                .is_empty());
            // By alias, and a comma-separated list of valid choices.
            assert!(installed
                .ids("  acme.tools.widget:\n    id: a\n    features: fast,safe\n")
                .is_empty());
            assert_eq!(
                installed.ids("  acme.tools.widget:\n    name: a\n    colour: red\n"),
                vec!["args[unknown]"]
            );
            assert_eq!(
                installed.ids("  acme.tools.widget:\n    state: present\n"),
                vec!["args[missing]"]
            );
            assert_eq!(
                installed.ids("  acme.tools.widget:\n    name: a\n    state: presnt\n"),
                vec!["args[choice]"]
            );
            assert_eq!(
                installed.ids("  acme.tools.widget:\n    name: a\n    features: [fast, slow]\n"),
                vec!["args[choice]"]
            );
            assert_eq!(
                installed.ids("  acme.tools.widget:\n    name: a\n    count: many\n"),
                vec!["args[type]"]
            );
            // Split exactly as Ansible splits: no trimming.
            assert_eq!(
                installed.ids("  acme.tools.widget:\n    name: a\n    features: fast, safe\n"),
                vec!["args[choice]"]
            );
        }

        #[test]
        fn anything_unknown_stays_silent() {
            let installed = Installed::new("silent");
            // Not installed.
            assert!(installed
                .ids("  acme.tools.gadget:\n    colour: red\n")
                .is_empty());
            assert!(installed
                .ids("  other.coll.widget:\n    colour: red\n")
                .is_empty());
            // Unqualified: which collection it means depends on the play.
            assert!(installed.ids("  widget:\n    colour: red\n").is_empty());
            // No collections configured at all, as in every other test.
            let src = "- name: T\n  acme.tools.widget:\n    colour: red\n";
            assert!(!lint("roles/r/tasks/main.yml", src)
                .iter()
                .any(|(id, _)| id.starts_with("args")));
        }
    }
}
