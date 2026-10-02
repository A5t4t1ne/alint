//! `keyword` — play and task keywords checked against their declared
//! types.
//!
//! The gap this closes: [`super::args`] validates what is inside a
//! module's argument mapping, but `no_log`, `check_mode`, `retries` and
//! the rest sit on the *task* mapping alongside the module, not within
//! it. `no_log: asdf` is a hard runtime failure that nothing else here
//! notices — ansible-lint catches it only via a full `syntax-check`,
//! which alint deliberately does not run.
//!
//! Types come from [`crate::ansible::keyword_types`], generated from
//! ansible-core, and the coercion rules are shared with `args` (see
//! [`super::coerce`]) so both agree on what Ansible actually accepts.
//! In practice that means only `bool`, `int` and `float` keywords are
//! checked; notably the conditionals (`when`, `changed_when`,
//! `failed_when`, `until`) are typed `list` by ansible-core yet accept a
//! bare string, so they are never flagged.
//!
//! # Why this one is opt-in
//!
//! It is the only rule here with no ansible-lint counterpart at all, so
//! every finding it makes is one the reference implementation cannot
//! produce under any configuration. That is precisely what breaks the
//! property alint sells — that its default output can be diffed against
//! ansible-lint's — so the command line leaves it off, and you ask for
//! it by name:
//!
//! ```console
//! alint --enable-list keyword
//! ```
//!
//! The language server turns it on regardless: an editor is not being
//! diffed against anything, and `no_log: asdf` is worth a squiggle while
//! you are still typing it.

use crate::ansible::keyword_types::keyword;
use crate::ansible::{Play, Task};
use crate::config::Profile;
use crate::rules::coerce::{is_templated, uncoercible};
use crate::rules::{Ctx, Rule};
use crate::yaml::Node;

pub struct KeywordRule;

impl Rule for KeywordRule {
    fn id(&self) -> &'static str {
        "keyword"
    }

    fn description(&self) -> &'static str {
        "Play and task keywords should hold a value of their declared type"
    }

    /// Opt-in: no profile contains it. See the module docs for why.
    fn profile(&self) -> Option<Profile> {
        None
    }

    /// A keyword's type is Ansible's own declaration, not a matter of
    /// taste — exactly what `--extra` is for.
    fn in_extras(&self) -> bool {
        true
    }

    fn tags(&self) -> &'static [&'static str] {
        &["syntax"]
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        check_mapping(task.node, false, ctx);
    }

    fn check_play(&self, play: &Play, ctx: &mut Ctx) {
        // `import_playbook` entries are plays syntactically but carry no
        // keywords worth checking.
        if play.is_playbook_import() {
            return;
        }
        check_mapping(play.node, true, ctx);
    }
}

fn check_mapping(node: &Node, is_play: bool, ctx: &mut Ctx) {
    let Some(entries) = node.as_map() else { return };
    for (key, value) in entries {
        let Some(name) = key.as_str() else { continue };
        let Some(spec) = keyword(name) else { continue };
        // A keyword valid on a play but not a task (or vice versa) is a
        // different problem, and not one this rule claims to report.
        if is_play && !spec.on_play {
            continue;
        }
        if !is_play && !spec.on_task {
            continue;
        }
        if is_templated(value) {
            continue;
        }
        if let Some(expected) = uncoercible(spec.ty, value) {
            ctx.report(
                "keyword[type]",
                value.span,
                format!("`{name}` expects {expected}, which this value cannot convert to"),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::rules::testutil::{has_rule, lint, lint_tasks};

    fn hit(src: &str) -> bool {
        has_rule(&lint_tasks(src), "keyword[type]")
    }

    #[test]
    fn a_non_boolean_no_log_is_flagged() {
        assert!(hit("- name: T\n  ansible.builtin.ping:\n  no_log: asdf\n"));
    }

    #[test]
    fn the_other_boolean_keywords_are_flagged_too() {
        for name in [
            "check_mode",
            "ignore_errors",
            "ignore_unreachable",
            "run_once",
            "become",
            "diff",
            "any_errors_fatal",
            "delegate_facts",
        ] {
            let src = format!("- name: T\n  ansible.builtin.ping:\n  {name}: asdf\n");
            assert!(hit(&src), "{name}: asdf should be flagged");
        }
    }

    #[test]
    fn numeric_keywords_are_flagged() {
        assert!(hit("- name: T\n  ansible.builtin.ping:\n  retries: soon\n"));
        assert!(hit("- name: T\n  ansible.builtin.ping:\n  async: later\n"));
        assert!(hit("- name: T\n  ansible.builtin.ping:\n  timeout: ages\n"));
    }

    #[test]
    fn values_ansible_accepts_are_not_flagged() {
        for value in ["true", "false", "yes", "'yes'", "\"no\"", "1", "0", "on"] {
            let src = format!("- name: T\n  ansible.builtin.ping:\n  no_log: {value}\n");
            assert!(
                !hit(&src),
                "no_log: {value} is valid and must not be flagged"
            );
        }
        assert!(!hit("- name: T\n  ansible.builtin.ping:\n  retries: 3\n"));
        assert!(!hit("- name: T\n  ansible.builtin.ping:\n  retries: '3'\n"));
        // `delay` is a float, so an integer is fine.
        assert!(!hit("- name: T\n  ansible.builtin.ping:\n  delay: 5\n"));
    }

    #[test]
    fn conditionals_are_never_flagged() {
        // ansible-core types these as lists, but every real playbook
        // passes a string or a boolean. Checking them would be a
        // catastrophe of false positives.
        for name in ["when", "changed_when", "failed_when", "until"] {
            for value in ["result.rc != 0", "true", "'{{ x }}'"] {
                let src =
                    format!("- name: T\n  ansible.builtin.command: /bin/true\n  {name}: {value}\n");
                assert!(!hit(&src), "{name}: {value} must not be flagged");
            }
        }
    }

    #[test]
    fn string_keywords_are_never_flagged() {
        // `check_type_str` converts anything, so this is not a type error.
        assert!(!hit(
            "- name: T\n  ansible.builtin.ping:\n  become_user: 1234\n"
        ));
    }

    #[test]
    fn templated_values_are_skipped() {
        assert!(!hit(
            "- name: T\n  ansible.builtin.ping:\n  no_log: \"{{ hide_output }}\"\n"
        ));
    }

    #[test]
    fn an_omitted_value_is_not_flagged() {
        assert!(!hit("- name: T\n  ansible.builtin.ping:\n  no_log:\n"));
    }

    #[test]
    fn module_arguments_are_left_to_the_args_rule() {
        // `name` is a keyword *and* an apt parameter. Inside the module
        // mapping it is the module's, and this rule must not reach in.
        let results = lint_tasks("- name: T\n  ansible.builtin.apt:\n    name: nginx\n");
        assert!(!has_rule(&results, "keyword[type]"));
    }

    #[test]
    fn play_level_keywords_are_checked() {
        let src = "---\n- name: P\n  hosts: all\n  no_log: asdf\n  tasks: []\n";
        assert!(has_rule(&lint("site.yml", src), "keyword[type]"));
    }

    #[test]
    fn a_task_only_keyword_on_a_play_is_ignored() {
        // `retries` is not a play keyword; whether that is an error is a
        // different rule's business, not a type complaint.
        let src = "---\n- name: P\n  hosts: all\n  retries: soon\n  tasks: []\n";
        assert!(!has_rule(&lint("site.yml", src), "keyword[type]"));
    }

    #[test]
    fn handlers_are_checked_like_tasks() {
        let src = "\
---
- name: P
  hosts: all
  tasks: []
  handlers:
    - name: H
      ansible.builtin.service:
        name: x
      no_log: asdf
";
        assert!(has_rule(&lint("site.yml", src), "keyword[type]"));
    }
}
