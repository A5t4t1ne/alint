//! `name` — plays and tasks should be named, and named well.
//!
//! Variants: `name[play]`, `name[missing]`, `name[casing]`,
//! `name[template]`, and the opt-in `name[prefix]`.

use crate::ansible::{FileKind, Play, Task};
use crate::config::Profile;
use crate::fix::Fix;
use crate::rules::{Ctx, Rule};
use crate::yaml::{Node, Pos};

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

    /// An `import_playbook` entry is a play to Ansible, and takes a
    /// `name` like any other; upstream reports it unnamed too.
    fn check_play(&self, play: &Play, ctx: &mut Ctx) {
        match play.get("name") {
            None => ctx.report("name[play]", play.node.span, "All plays should be named"),
            Some(name) => check_name_quality(name, name.as_str().unwrap_or_default(), true, ctx),
        }
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        // An empty or null `name:` names nothing.
        let Some(name) = task.get("name").filter(|name| name.py_truthy()) else {
            ctx.report("name[missing]", task.span(), "All tasks should be named");
            return;
        };
        let Some(text) = name.as_str() else { return };
        let mut effective = text;
        if let Some(prefix) = expected_prefix(ctx) {
            match text.strip_prefix(prefix.as_str()) {
                Some(rest) => effective = rest,
                None if ctx.file.options.name_prefix_enabled => {
                    ctx.report(
                        "name[prefix]",
                        name.span,
                        format!("Task name should start with '{prefix}'"),
                    );
                    return;
                }
                None => {}
            }
        }
        // A handler is notified by its name, from this file or another
        // one, so renaming it could orphan a `notify:`. A tasks file can be
        // pulled in under `handlers:` too; one whose path says so is held
        // to the same.
        let renamable = !task.is_handler && !ctx.file.rel_path.contains("handler");
        check_name_quality(name, effective, renamable, ctx);
    }
}

/// The prefix a task name in this file is expected to start with:
/// `task_name_prefix` (by default `"{stem} | "`) applied to each part of
/// the file's stem — its name, preceded by its directory unless that is
/// `tasks` itself — so `tasks/install.yml` wants `install | ` and
/// `tasks/setup/users.yml` wants `setup | users | `. Only tasks files
/// other than a `main` have one, as upstream has it.
fn expected_prefix(ctx: &Ctx) -> Option<String> {
    if ctx.file.kind != FileKind::Tasks {
        return None;
    }
    let path = std::path::Path::new(ctx.file.rel_path);
    let stem = path.file_stem()?.to_str()?;
    let dir = path
        .parent()
        .and_then(|dir| dir.file_name())
        .and_then(|dir| dir.to_str())
        .filter(|dir| !dir.starts_with("tasks"));
    if dir.is_none() && stem == "main" {
        return None;
    }
    let template = ctx.file.options.task_name_prefix();
    Some(
        dir.into_iter()
            .chain(std::iter::once(stem))
            .map(|part| template.replace("{stem}", part))
            .collect(),
    )
}

/// Casing is judged on `effective` — the name without its expected
/// prefix — and template placement on the whole name.
fn check_name_quality(name: &Node, effective: &str, renamable: bool, ctx: &mut Ctx) {
    let Some(text) = name.as_str() else { return };

    // Names should start with an uppercase letter; one that starts with
    // anything but a letter (a template, a digit) is not judged.
    if effective.chars().next().is_some_and(char::is_lowercase) {
        ctx.report_fix(
            "name[casing]",
            name.span,
            "All names should start with an uppercase letter",
            renamable
                .then(|| casing_fix(name, &text[..text.len() - effective.len()], effective, ctx))
                .flatten(),
        );
    }

    // Templates are only allowed at the end of the name, so that the
    // static part is always the prefix people can grep for.
    if template_followed_by_a_word(text) {
        ctx.report(
            "name[template]",
            name.span,
            "Jinja templates should only be at the end of 'name'",
        );
    }
}

/// Uppercase the first letter of `effective`, the part of the name after
/// `prefix`. Only offered where the source spells that much of the name
/// out literally — no escape or line fold before the letter — so the
/// column is the letter's, not a guess. A block scalar's position is its
/// first line of text, which is literal by definition.
fn casing_fix(name: &Node, prefix: &str, effective: &str, ctx: &Ctx) -> Option<Fix> {
    let first = effective.chars().next()?;
    let mut upper = first.to_uppercase();
    let replacement = upper.next()?;
    if upper.next().is_some() || replacement == first {
        return None;
    }
    let at = name.span.start;
    let line = ctx
        .file
        .content
        .lines()
        .nth(at.line.checked_sub(1)? as usize)?;
    let mut source = line.chars().skip(at.col as usize).peekable();
    let opening = match source.peek()? {
        '\'' | '"' => 1,
        _ => 0,
    };
    let literal: String = source
        .skip(opening)
        .take(prefix.chars().count() + 1)
        .collect();
    if literal.strip_prefix(prefix) != Some(first.encode_utf8(&mut [0; 4])) {
        return None;
    }
    Some(Fix::replace_token(
        "Capitalize the name",
        Pos {
            line: at.line,
            col: at.col + opening as u32 + prefix.chars().count() as u32,
        },
        first.encode_utf8(&mut [0; 4]),
        replacement.to_string(),
    ))
}

/// Whether a name has real text *after* a template, mirroring
/// ansible-lint's `.*\{\{.*\}\}.*\w.*$`.
///
/// Two details of that regex carry their weight, and getting either
/// wrong changes which names are reported:
///
/// * what follows must contain a **word character**. Trailing
///   punctuation — `Deploy {{ app }}'`, or a name ending in `}}.` — is
///   not text the template got in the way of, so it is not a finding.
/// * the anchor is the **first** `}}`, not the last. `Deploy {{ a }} and
///   {{ b }}` ends in a template yet still buries `and` in the middle,
///   which is exactly what the rule is about.
fn template_followed_by_a_word(text: &str) -> bool {
    let Some(open) = text.find("{{") else {
        return false;
    };
    let Some(close) = text[open + 2..].find("}}") else {
        return false;
    };
    let after = &text[open + 2 + close + 2..];
    after.chars().any(|c| c.is_alphanumeric() || c == '_')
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
    fn an_unnamed_playbook_import_is_an_unnamed_play() {
        let src = "- ansible.builtin.import_playbook: other.yml\n- name: Named\n  ansible.builtin.import_playbook: other.yml\n";
        let results = lint("site.yml", src);
        assert_eq!(
            results.iter().filter(|(id, _)| id == "name[play]").count(),
            1
        );
    }

    /// With `name[prefix]` enabled, a task in `tasks/install.yml` must be
    /// named `install | ...`, and a missing prefix is reported instead of
    /// the casing; the casing is judged after the prefix either way.
    #[test]
    fn task_name_prefixes_follow_upstream() {
        use crate::config::Config;
        use crate::rules::testutil::{default_config, lint_with_config};
        let enabled = Config {
            enable_list: vec!["name[prefix]".to_string()],
            ..default_config()
        }
        .merge_cli(None, &[], &[], &[]);
        let ids = |path: &str, src: &str, config: &Config| -> Vec<String> {
            lint_with_config(path, src, config)
                .into_iter()
                .map(|(id, _)| id)
                .filter(|id| id.starts_with("name"))
                .collect()
        };
        let lower = "- name: install it\n  ansible.builtin.ping:\n";
        let prefixed = "- name: install | Do it\n  ansible.builtin.ping:\n";
        let prefixed_lower = "- name: install | do it\n  ansible.builtin.ping:\n";
        let path = "roles/r/tasks/install.yml";
        assert_eq!(ids(path, lower, &enabled), ["name[prefix]"]);
        assert!(ids(path, prefixed, &enabled).is_empty());
        assert_eq!(ids(path, prefixed_lower, &enabled), ["name[casing]"]);
        // Not enabled: the prefix is still stripped when present.
        let default = default_config();
        assert_eq!(ids(path, lower, &default), ["name[casing]"]);
        assert!(ids(path, prefixed, &default).is_empty());
        // `main` and nested directories.
        assert!(ids(
            "roles/r/tasks/main.yml",
            "- name: Do it\n  ansible.builtin.ping:\n",
            &enabled
        )
        .is_empty());
        assert!(ids(
            "roles/r/tasks/setup/users.yml",
            "- name: setup | users | Add\n  ansible.builtin.ping:\n",
            &enabled
        )
        .is_empty());
        // Handlers have no prefix.
        assert!(ids(
            "roles/r/handlers/extra.yml",
            "- name: Restart\n  ansible.builtin.ping:\n",
            &enabled
        )
        .is_empty());
    }

    #[test]
    fn an_empty_name_is_no_name() {
        assert!(has_rule(
            &lint_tasks("- name: \"\"\n  ansible.builtin.ping:\n"),
            "name[missing]"
        ));
        assert!(has_rule(
            &lint_tasks("- name:\n  ansible.builtin.ping:\n"),
            "name[missing]"
        ));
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

    /// Only a *word* after the template counts. Trailing punctuation and
    /// whitespace are not text the template got in the way of.
    #[test]
    fn trailing_punctuation_after_a_template_is_not_a_finding() {
        for name in [
            "Deploy {{ app }}'",
            "Deploy {{ app }} ",
            "Deploy {{ app }}.",
            "Deploy {{ app }}\"",
        ] {
            let results = lint_tasks(&format!("- name: \"{name}\"\n  ansible.builtin.ping:\n"));
            assert!(
                !has_rule(&results, "name[template]"),
                "`{name}` should not be a finding"
            );
        }
    }

    /// Ending in a template is not enough — the first one still has to
    /// be last, or there is static text buried in the middle.
    #[test]
    fn a_template_buried_between_two_others_is_flagged() {
        let results =
            lint_tasks("- name: Deploy {{ app }} and {{ other }}\n  ansible.builtin.ping:\n");
        assert!(has_rule(&results, "name[template]"));
    }

    #[test]
    fn templated_start_skips_casing() {
        let results = lint_tasks("- name: '{{ item }}'\n  ansible.builtin.ping:\n");
        assert!(!has_rule(&results, "name[casing]"));
    }
}
