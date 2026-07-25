//! `jinja[spacing]` — `{{var}}` should be written `{{ var }}`.
//!
//! This is a lexical check over every string scalar in a task; it does not
//! evaluate templates. One finding is reported per offending scalar to
//! avoid drowning the output when a long template is misformatted.

use crate::ansible::Task;
use crate::config::Profile;
use crate::rules::{Ctx, Rule};

pub struct JinjaSpacingRule;

impl Rule for JinjaSpacingRule {
    fn id(&self) -> &'static str {
        "jinja"
    }

    fn description(&self) -> &'static str {
        "Rules that check Jinja2 string formatting"
    }

    fn profile(&self) -> Option<Profile> {
        Some(Profile::Moderate)
    }

    fn tags(&self) -> &'static [&'static str] {
        &["formatting"]
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        task.node.walk_strings(&mut |node, text| {
            if has_bad_jinja_spacing(text) {
                ctx.report(
                    "jinja[spacing]",
                    node.span,
                    "Jinja2 spacing could be improved: use `{{ var }}` not `{{var}}`",
                );
            }
        });
    }
}

fn has_bad_jinja_spacing(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b'{' && bytes[i + 1] == b'{' {
            // Skip `{{{` runs (raw braces, not a template).
            if i + 2 < bytes.len() && bytes[i + 2] == b'{' {
                i += 3;
                continue;
            }
            // After `{{` (and an optional whitespace-control `-`) there
            // must be whitespace.
            let mut j = i + 2;
            if j < bytes.len() && bytes[j] == b'-' {
                j += 1;
            }
            match bytes.get(j) {
                Some(b) if !b.is_ascii_whitespace() => return true,
                None => return true, // dangling `{{` at end of string
                _ => {}
            }
            i = j;
        } else if bytes[i] == b'}' && bytes[i + 1] == b'}' {
            // Before `}}` (and an optional `-`) there must be whitespace.
            let mut j = i; // index just past the char preceding `}}`
            if j > 0 && bytes[j - 1] == b'-' {
                j -= 1;
            }
            match j.checked_sub(1).map(|k| bytes[k]) {
                Some(b) if !b.is_ascii_whitespace() && b != b'{' => return true,
                None => return true, // string starts with `}}`
                _ => {}
            }
            i += 2;
            continue;
        }
        i += 1;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::has_bad_jinja_spacing;
    use crate::rules::testutil::{has_rule, lint_tasks};

    #[test]
    fn spacing_detection() {
        assert!(has_bad_jinja_spacing("{{var}}"));
        assert!(has_bad_jinja_spacing("{{ var}}"));
        assert!(has_bad_jinja_spacing("{{var }}"));
        assert!(!has_bad_jinja_spacing("{{ var }}"));
        assert!(!has_bad_jinja_spacing("{{- var -}}"));
        assert!(!has_bad_jinja_spacing("no templates here"));
        assert!(!has_bad_jinja_spacing("literal {{ a }} and {{ b }}"));
    }

    #[test]
    fn task_with_tight_template_is_flagged() {
        let bad = lint_tasks("- name: T\n  ansible.builtin.debug:\n    msg: '{{msg}}'\n");
        assert!(has_rule(&bad, "jinja[spacing]"));
        let ok = lint_tasks("- name: T\n  ansible.builtin.debug:\n    msg: '{{ msg }}'\n");
        assert!(!has_rule(&ok, "jinja[spacing]"));
    }
}
