//! `jinja[spacing]` — `{{var}}` should be written `{{ var }}`.
//!
//! This is a lexical check over every string scalar in a task; it does not
//! evaluate templates. One finding is reported per offending scalar to
//! avoid drowning the output when a long template is misformatted.

use crate::ansible::Task;
use crate::config::Profile;
use crate::rules::{Ctx, Rule};
use crate::yaml::{Node, Value};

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
        // A block's tasks are tasks of their own and are checked as such;
        // walking into them from the block too would report each string
        // twice.
        let entries = task.node.as_map().unwrap_or(&[]);
        for (key, value) in entries {
            let nested = key.as_str().is_some_and(|key| {
                matches!(key.rsplit('.').next(), Some("block" | "rescue" | "always"))
            });
            if nested {
                continue;
            }
            walk_values(value, &mut |node, text| {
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

/// Whether some `{{ ... }}` expression lacks a space just inside one of
/// its delimiters (after an optional `-`/`+` whitespace-control mark).
///
/// Each expression is scanned for its *own* closing `}}`: one inside a
/// string literal (`{{ '}}' }}`) or closing a nested dict (`{{ {'a':
/// {'b': 1}} }}`) does not end it. An expression that never closes is
/// not a spacing problem but an invalid template, and is left alone.
fn has_bad_jinja_spacing(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if !(bytes[i] == b'{' && bytes[i + 1] == b'{') {
            i += 1;
            continue;
        }
        // Skip `{{{` runs (raw braces, not a template).
        if bytes.get(i + 2) == Some(&b'{') {
            i += 3;
            continue;
        }
        let mut start = i + 2;
        if matches!(bytes.get(start), Some(b'-' | b'+')) {
            start += 1;
        }
        let Some(close) = expression_end(bytes, start) else {
            return false;
        };
        let opens_well = bytes.get(start).is_some_and(u8::is_ascii_whitespace);
        let mut end = close;
        if end > start && matches!(bytes[end - 1], b'-' | b'+') {
            end -= 1;
        }
        let closes_well = end > start && bytes[end - 1].is_ascii_whitespace();
        if !(opens_well && closes_well) {
            return true;
        }
        i = close + 2;
    }
    false
}

/// The index of the `}}` that closes an expression whose body starts at
/// `start`, skipping string literals and bracketed literals.
fn expression_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut quote: Option<u8> = None;
    let mut k = start;
    while k < bytes.len() {
        let c = bytes[k];
        if let Some(q) = quote {
            if c == b'\\' {
                k += 2;
                continue;
            }
            if c == q {
                quote = None;
            }
            k += 1;
            continue;
        }
        match c {
            b'\'' | b'"' => quote = Some(c),
            b'{' | b'[' | b'(' => depth += 1,
            b'}' if depth == 0 && bytes.get(k + 1) == Some(&b'}') => return Some(k),
            b'}' | b']' | b')' => depth = depth.saturating_sub(1),
            _ => {}
        }
        k += 1;
    }
    None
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
        assert!(has_bad_jinja_spacing("{{ a }} and {{b}}"));
        assert!(has_bad_jinja_spacing("{{[a, b]}}"));
    }

    /// Delimiters inside string literals are text, not delimiters.
    #[test]
    fn quoted_braces_are_not_delimiters() {
        assert!(!has_bad_jinja_spacing("{{ '{{' }} name {{ '}}' }}"));
        assert!(!has_bad_jinja_spacing("{{ \"}}\" }}"));
        assert!(has_bad_jinja_spacing("{{ '{{' }} name {{' }}' }}"));
        // Unterminated: an invalid template, not a spacing problem.
        assert!(!has_bad_jinja_spacing("{{ a"));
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
