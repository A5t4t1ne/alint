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
    // Depth of dict/set literal braces opened inside the current template
    // expression (e.g. `combine({'a': {'b': 1}})`). A `}` while this is
    // above zero closes a nested literal, not the template's own `}}` —
    // without this, closing two nested dicts back-to-back produces a
    // literal `}}` that would otherwise be mistaken for (or missed as)
    // the expression's real closing delimiter.
    let mut dict_openings: u32 = 0;
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b'{' {
            if bytes[i + 1] != b'{' {
                // A lone `{` opens a dict/set literal, not a template.
                dict_openings += 1;
                i += 1;
                continue;
            }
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
        } else if bytes[i] == b'}' {
            if dict_openings > 0 {
                // Closes a nested dict/set literal, not the expression.
                dict_openings -= 1;
                i += 1;
                continue;
            }
            if bytes[i + 1] != b'}' {
                i += 1;
                continue;
            }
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
    fn nested_dict_close_is_not_mistaken_for_template_close() {
        // Two adjacent `}` closing nested dict/set literals inside a
        // filter call must not be mistaken for the expression's own
        // closing `}}` (a false positive on well-spaced templates).
        assert!(!has_bad_jinja_spacing(
            "{{ base | combine({'a': {'b': 'c'}}) }}"
        ));
        assert!(!has_bad_jinja_spacing("{{ {'a': {'b': 1}} }}"));
        // Longer, multi-character dict keys must not desync the scan.
        assert!(!has_bad_jinja_spacing(
            "{{ combine({'longkey': {'other': 1}}) }}"
        ));
        // A real spacing violation right after a nested-dict close must
        // still be caught, not swallowed by the dict-depth tracking.
        assert!(has_bad_jinja_spacing("{{ combine({})}}"));
        assert!(has_bad_jinja_spacing("{{combine({'a': 1})}}"));
    }

    #[test]
    fn task_with_tight_template_is_flagged() {
        let bad = lint_tasks("- name: T\n  ansible.builtin.debug:\n    msg: '{{msg}}'\n");
        assert!(has_rule(&bad, "jinja[spacing]"));
        let ok = lint_tasks("- name: T\n  ansible.builtin.debug:\n    msg: '{{ msg }}'\n");
        assert!(!has_rule(&ok, "jinja[spacing]"));
    }
}
