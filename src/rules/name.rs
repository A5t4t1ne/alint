//! `name` — plays and tasks should be named, and named well.
//!
//! Variants: `name[play]`, `name[missing]`, `name[casing]`, `name[template]`.

use crate::ansible::{Play, Task};
use crate::config::Profile;
use crate::rules::{Ctx, Rule};
use crate::yaml::Node;

pub struct NameRule;

impl Rule for NameRule {
    fn id(&self) -> &'static str {
        "name"
    }

    fn description(&self) -> &'static str {
        "Rules related to naming of plays and tasks"
    }

    fn profile(&self) -> Option<Profile> {
        Some(Profile::Basic)
    }

    fn tags(&self) -> &'static [&'static str] {
        &["idiom"]
    }

    fn check_play(&self, play: &Play, ctx: &mut Ctx) {
        if play.is_playbook_import() {
            return;
        }
        match play.get("name") {
            None => ctx.report(
                "name[play]",
                play.node.span,
                "All plays should be named",
            ),
            Some(name) => check_name_quality(name, ctx),
        }
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        match task.get("name") {
            None => ctx.report(
                "name[missing]",
                task.span(),
                "All tasks should be named",
            ),
            Some(name) => check_name_quality(name, ctx),
        }
    }
}

fn check_name_quality(name: &Node, ctx: &mut Ctx) {
    let Some(text) = name.as_str() else { return };

    // Casing: names should start with an uppercase letter. Names that
    // start with a template cannot be judged statically, so skip them.
    if !text.starts_with("{{") {
        if let Some(first) = text.chars().next() {
            if first.is_lowercase() {
                ctx.report(
                    "name[casing]",
                    name.span,
                    "All names should start with an uppercase letter",
                );
            }
        }
    }

    // Templates are only allowed at the end of the name, so that the
    // static part is always the prefix people can grep for.
    if let Some(close) = text.rfind("}}") {
        if text.contains("{{") && !text[close + 2..].trim().is_empty() {
            ctx.report(
                "name[template]",
                name.span,
                "Jinja templates should only be at the end of 'name'",
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::rules::testutil::{has_rule, lint, lint_tasks};

    #[test]
    fn unnamed_task_and_play_are_flagged() {
        let results = lint(
            "site.yml",
            "- hosts: all\n  tasks:\n    - ansible.builtin.ping:\n",
        );
        assert!(has_rule(&results, "name[play]"));
        assert!(has_rule(&results, "name[missing]"));
    }

    #[test]
    fn lowercase_name_is_flagged() {
        let results = lint_tasks("- name: do things\n  ansible.builtin.ping:\n");
        assert!(has_rule(&results, "name[casing]"));
        let ok = lint_tasks("- name: Do things\n  ansible.builtin.ping:\n");
        assert!(!has_rule(&ok, "name[casing]"));
    }

    #[test]
    fn template_not_at_end_is_flagged() {
        let bad = lint_tasks("- name: Deploy {{ app }} now\n  ansible.builtin.ping:\n");
        assert!(has_rule(&bad, "name[template]"));
        let ok = lint_tasks("- name: Deploy {{ app }}\n  ansible.builtin.ping:\n");
        assert!(!has_rule(&ok, "name[template]"));
    }

    #[test]
    fn templated_start_skips_casing() {
        let results = lint_tasks("- name: '{{ item }}'\n  ansible.builtin.ping:\n");
        assert!(!has_rule(&results, "name[casing]"));
    }
}
