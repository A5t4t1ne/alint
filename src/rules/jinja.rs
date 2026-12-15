//! `jinja[spacing]` — templates spaced the way ansible-lint asks.
//!
//! Upstream reformats every expression of a template with the Python
//! formatter black and reports the template when that changes it; see
//! [`super::jinja_format`] for how the same answer is reached here. The
//! strings looked at are upstream's too: every value of a task — module
//! arguments one by one, a `key=value` string's values included — and
//! every value of a vars file. `when`, `changed_when`, `failed_when` and
//! `until` hold a bare expression, which is checked as the `{{ }}` it is
//! implicitly. One written as a template anyway (`failed_when: "{{ x }}"`)
//! is reported too, as upstream does, with a message saying to drop the
//! `{{ }}` — except in `when`, where that is no-jinja-when's finding.
//!
//! One divergence: upstream means to check those bare expressions in
//! tasks files and playbooks, but compares the file kind against `"task"`
//! (it is called `"tasks"`), so in practice it only checks playbooks.
//! alint checks both.

use crate::ansible::{FileKind, LintFile, Task};
use crate::config::Profile;
use crate::rules::jinja_format::reformat;
use crate::rules::{Ctx, Rule};
use crate::yaml::{Node, Pos, Span, Value};

pub struct JinjaSpacingRule;

/// Keywords holding an expression rather than a template.
const IMPLICIT_TEMPLATE_KEYWORDS: &[&str] = &["changed_when", "failed_when", "until", "when"];

impl Rule for JinjaSpacingRule {
    fn id(&self) -> &'static str {
        "jinja"
    }

    fn description(&self) -> &'static str {
        "Rules that check Jinja2 string formatting"
    }

    fn profile(&self) -> Option<Profile> {
        Some(Profile::Basic)
    }

    fn tags(&self) -> &'static [&'static str] {
        &["formatting"]
    }

    fn check_document(&self, file: &LintFile, ctx: &mut Ctx) {
        if file.kind != FileKind::Vars {
            return;
        }
        let Some(root) = file.root.filter(|root| root.as_map().is_some()) else {
            return;
        };
        check_entries(root, ctx);
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        let entries = task.node.as_map().unwrap_or(&[]);
        let action_key = task.action.as_ref().map(|action| action.key_span);
        for (key, value) in entries {
            let Some(name) = key.as_str() else { continue };
            // A block's tasks are tasks of their own and are checked as
            // such; walking into them from the block would report each
            // string twice.
            if matches!(name.rsplit('.').next(), Some("block" | "rescue" | "always")) {
                continue;
            }
            // The module's arguments are checked as Ansible parses them:
            // `path={{x}} state=directory` is two values, not one.
            if Some(key.span) == action_key || name == "args" {
                continue;
            }
            if IMPLICIT_TEMPLATE_KEYWORDS.contains(&name) {
                if let Some(text) = value.as_str() {
                    // A `when` written as a template is no-jinja-when's.
                    if name != "when" && text.contains("{{") && text.contains("}}") {
                        templated_condition(name, value, text, ctx);
                    } else {
                        check(value, text, true, ctx);
                    }
                    continue;
                }
            }
            walk_values(value, &mut |node, text| check(node, text, false, ctx));
        }
        if let Some(action) = &task.action {
            if let Some(params) = action.params() {
                walk_values(params, &mut |node, text| check(node, text, false, ctx));
            }
            if let (Some(raw), Some(node)) = (
                action.raw_params(),
                task.get(action.module)
                    .or_else(|| task.get("action"))
                    .or_else(|| task.get("local_action")),
            ) {
                check(node, raw, false, ctx);
            }
        }
    }
}

/// A vars file's values, each finding scoped for `# noqa` to the entry
/// holding it — from its key to the end of its value — as a task's
/// findings are scoped to the task.
fn check_entries(node: &Node, ctx: &mut Ctx) {
    // The lines from `start` to the end of the string `value`.
    let scope = |start: Pos, value: &Node, text: &str| Span {
        start,
        end: Pos {
            line: value.span.start.line + text.lines().count().saturating_sub(1) as u32 + 1,
            col: 0,
        },
    };
    match &node.value {
        Value::Map(entries) => {
            for (key, value) in entries {
                if let Value::Str(text) = &value.value {
                    ctx.enter_scope(Some(scope(key.span.start, value, text)));
                    check(value, text, false, ctx);
                } else {
                    check_entries(value, ctx);
                }
            }
        }
        // A list's strings are values too (`known_hosts: ["{{x}}/a"]`).
        Value::Seq(items) => {
            for item in items {
                if let Value::Str(text) = &item.value {
                    ctx.enter_scope(Some(scope(item.span.start, item, text)));
                    check(item, text, false, ctx);
                } else {
                    check_entries(item, ctx);
                }
            }
        }
        _ => {}
    }
}

fn check(node: &Node, text: &str, implicit: bool, ctx: &mut Ctx) {
    let Some(reformatted) = reformat(text, implicit) else {
        return;
    };
    if reformatted == text {
        return;
    }
    let message = if text.len() + reformatted.len() <= 120
        && !text.contains('\n')
        && !reformatted.contains('\n')
    {
        format!("Jinja2 spacing could be improved: {text} -> {reformatted}")
    } else {
        "Jinja2 spacing could be improved".to_string()
    };
    ctx.report("jinja[spacing]", node.span, message);
}

/// `failed_when: "{{ rc != 0 }}"`: a bare condition written as a
/// template. Upstream reports it as a spacing finding whose suggestion
/// drops the outer `{{ }}`; no-jinja-when, which would say so plainly,
/// only looks at `when`. The suggestion here is the condition without
/// its markers, when that is clear: the whole value one `{{ }}`.
fn templated_condition(name: &str, node: &Node, text: &str, ctx: &mut Ctx) {
    let reason = format!("`{name}` is already a raw Jinja2 expression, drop the `{{{{ }}}}`");
    let inner = text
        .trim()
        .strip_prefix("{{")
        .and_then(|rest| rest.strip_suffix("}}"))
        .map(str::trim)
        .filter(|inner| !inner.contains("{{") && !inner.contains("}}") && !inner.is_empty());
    let bare = inner
        .map(|inner| reformat(inner, true).unwrap_or_else(|| inner.to_string()))
        .filter(|bare| !bare.contains('\n'));
    let message = match bare {
        Some(bare) if text.len() + bare.len() <= 120 && !text.contains('\n') => {
            format!("{reason}: {text} -> {bare}")
        }
        _ => reason,
    };
    ctx.report("jinja[spacing]", node.span, message);
}

/// Every string value under `node` — mapping keys are names, not
/// templates, and upstream does not look at them either.
fn walk_values(node: &Node, f: &mut impl FnMut(&Node, &str)) {
    match &node.value {
        Value::Str(text) => f(node, text),
        Value::Seq(items) => items.iter().for_each(|item| walk_values(item, f)),
        Value::Map(entries) => entries.iter().for_each(|(_, v)| walk_values(v, f)),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use crate::rules::testutil::{has_rule, lint, lint_tasks};

    #[test]
    fn task_with_tight_template_is_flagged() {
        let bad = lint_tasks("- name: T\n  ansible.builtin.debug:\n    msg: '{{msg}}'\n");
        assert!(has_rule(&bad, "jinja[spacing]"));
        let ok = lint_tasks("- name: T\n  ansible.builtin.debug:\n    msg: '{{ msg }}'\n");
        assert!(!has_rule(&ok, "jinja[spacing]"));
    }

    /// `failed_when`, `changed_when` and `until` written as templates are
    /// reported, as upstream does; `when` is left to no-jinja-when.
    #[test]
    fn conditions_written_as_templates_are_flagged() {
        let task = |cond: &str| {
            lint_tasks(&format!(
                "- name: T\n  ansible.builtin.command: 'true'\n  register: out\n  {cond}\n"
            ))
            .into_iter()
            .filter(|(id, _)| id == "jinja[spacing]")
            .count()
        };
        assert_eq!(task("failed_when: \"{{ out.rc != 0 }}\""), 1);
        assert_eq!(task("changed_when: \"{{ out.rc }} != 0\""), 1);
        assert_eq!(task("until: \"{{out is succeeded}}\""), 1);
        assert_eq!(task("failed_when: out.rc != 0"), 0);
        assert_eq!(task("when: \"{{ out.rc != 0 }}\""), 0);
    }

    /// Each `key=value` value is its own template, as upstream sees it.
    #[test]
    fn free_form_values_are_checked_one_by_one() {
        let src =
            "- name: T\n  ansible.builtin.file: path={{a}} dest={{b}} state=directory mode=0755\n";
        let count = lint_tasks(src)
            .iter()
            .filter(|(id, _)| id == "jinja[spacing]")
            .count();
        assert_eq!(count, 2);
    }

    #[test]
    fn bare_conditions_are_checked_as_expressions() {
        let src = "- name: T\n  ansible.builtin.ping:\n  when: x==1\n";
        assert!(has_rule(&lint_tasks(src), "jinja[spacing]"));
        let ok = "- name: T\n  ansible.builtin.ping:\n  when: x == 1\n";
        assert!(!has_rule(&lint_tasks(ok), "jinja[spacing]"));
    }

    #[test]
    fn spacing_beyond_the_delimiters_is_checked() {
        for bad in [
            "'{{ x|lower }}'",
            "'{{ [ 1, 2 ] }}'",
            "'{{ f(a,b) }}'",
            "'{{ x  }}'",
        ] {
            let src = format!("- name: T\n  ansible.builtin.debug:\n    msg: {bad}\n");
            assert!(has_rule(&lint_tasks(&src), "jinja[spacing]"), "{bad}");
        }
        // What black cannot parse is not judged at all, as upstream.
        let src = "- name: T\n  ansible.builtin.debug:\n    msg: '{{ a ~ b }}{{x}}'\n";
        assert!(!has_rule(&lint_tasks(src), "jinja[spacing]"));
    }

    #[test]
    fn strings_in_a_vars_file_list_are_checked() {
        let found = crate::rules::testutil::lint(
            "group_vars/all.yml",
            "---\nknown_hosts:\n  - \"{{ lookup('env','HOME') }}/.ssh/known_hosts\"\n  - /etc/ssh/ssh_known_hosts\n",
        );
        assert!(has_rule(&found, "jinja[spacing]"), "{found:?}");
    }

    #[test]
    fn vars_files_are_checked() {
        assert!(has_rule(
            &lint("group_vars/all.yml", "x: '{{y}}'\n"),
            "jinja[spacing]"
        ));
        assert!(!has_rule(
            &lint("group_vars/all.yml", "x: '{{ y }}'\n"),
            "jinja[spacing]"
        ));
    }
}
