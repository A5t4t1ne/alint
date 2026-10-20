//! `deprecated-bare-vars` — a `with_*` loop over what looks like a bare
//! variable name (`with_items: users`) rather than `{{ users }}`: Ansible
//! stopped templating those long ago, so the loop iterates over the
//! name's characters, or over a one-item list holding the name.

use super::schema::{has_jinja, json::J};
use crate::ansible::Task;
use crate::rules::{Ctx, Rule};
use crate::yaml::{Node, Value};

pub struct DeprecatedBareVarsRule;

impl Rule for DeprecatedBareVarsRule {
    fn id(&self) -> &'static str {
        "deprecated-bare-vars"
    }

    fn description(&self) -> &'static str {
        "Using bare variables is deprecated"
    }

    fn tags(&self) -> &'static [&'static str] {
        &["deprecations"]
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        // The first `with_*` key, as upstream takes it.
        let Some((key, value)) = task
            .node
            .as_map()
            .unwrap_or(&[])
            .iter()
            .find(|(k, _)| k.as_str().is_some_and(|k| k.starts_with("with_")))
        else {
            return;
        };
        let Some(loop_type) = key.as_str() else {
            return;
        };
        // What upstream looks at: lookups that take several lists check
        // their first argument only; a few take no variable at all.
        let first = match loop_type {
            "with_nested"
            | "with_together"
            | "with_flattened"
            | "with_filetree"
            | "with_community.general.filetree" => match &value.value {
                Value::Seq(items) => match items.first() {
                    Some(item) => Candidate::Node(item),
                    None => return,
                },
                _ => Candidate::Node(value),
            },
            // Upstream indexes the value: a list's first element, a
            // string's first character.
            "with_subelements" => match &value.value {
                Value::Seq(items) => match items.first() {
                    Some(item) => Candidate::Node(item),
                    None => return,
                },
                Value::Str(text) => match text.chars().next() {
                    Some(c) => Candidate::Text(c.to_string()),
                    None => return,
                },
                _ => return,
            },
            "with_sequence" | "with_ini" | "with_inventory_hostnames" => return,
            _ => Candidate::Node(value),
        };
        let text = match &first {
            Candidate::Node(node) => match node.as_str() {
                Some(text) => text,
                None => return,
            },
            Candidate::Text(text) => text.as_str(),
        };
        if has_jinja(text) || !is_fqcn_or_name(text) {
            return;
        }
        let valid = match loop_type {
            "with_fileglob" => text.contains(['[', ']', '*', '?']),
            "with_filetree" => text.ends_with('/'),
            _ => false,
        };
        if valid {
            return;
        }
        // Upstream prints the loop's whole value, the way Python's
        // `str()` does.
        let shown = match value.as_str() {
            Some(text) => text.to_string(),
            None => J::from_node(value).map_or_else(String::new, |v| v.repr()),
        };
        ctx.report(
            "deprecated-bare-vars",
            value.span,
            format!(
                "Possible bare variable '{shown}' used in a '{loop_type}' loop. You should use the full variable syntax ('{{{{ {shown} }}}}') or convert it to a list if that is not really a variable."
            ),
        );
    }
}

enum Candidate<'a> {
    Node(&'a Node),
    Text(String),
}

/// `^\w+(\.\w+){2,100}$|^\w+$`: a plain name, or a fully qualified one.
fn is_fqcn_or_name(text: &str) -> bool {
    let is_word =
        |part: &str| !part.is_empty() && part.chars().all(|c| c.is_alphanumeric() || c == '_');
    let parts: Vec<&str> = text.split('.').collect();
    parts.iter().all(|part| is_word(part)) && (parts.len() == 1 || (3..=101).contains(&parts.len()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::testutil::lint_tasks;

    fn lines(src: &str) -> Vec<u32> {
        lint_tasks(src)
            .into_iter()
            .filter(|(id, _)| id == "deprecated-bare-vars")
            .map(|(_, line)| line)
            .collect()
    }

    #[test]
    fn bare_names_in_loops_are_reported() {
        let task =
            |lookup: &str| format!("- name: T\n  ansible.builtin.debug:\n    msg: x\n  {lookup}\n");
        assert_eq!(lines(&task("with_items: users")), [4]);
        assert_eq!(lines(&task("with_dict: ns.coll.thing")), [4]);
        assert_eq!(lines(&task("with_nested: [users, '{{ groups }}']")), [4]);
        assert_eq!(lines(&task("with_subelements: [users, keys]")), [4]);
        for fine in [
            "with_items: \"{{ users }}\"",
            "with_items: [a, b]",
            "with_items: ns.users",
            "with_fileglob: '*.conf'",
            "with_filetree: files/",
            "with_sequence: start=1 end=3",
            "with_nested: ['{{ a }}', users]",
        ] {
            assert!(lines(&task(fine)).is_empty(), "{fine}");
        }
    }

    #[test]
    fn names_are_plain_or_fully_qualified() {
        assert!(is_fqcn_or_name("users"));
        assert!(is_fqcn_or_name("a.b.c"));
        assert!(!is_fqcn_or_name("a.b"));
        assert!(!is_fqcn_or_name("a b"));
        assert!(!is_fqcn_or_name(""));
    }
}
