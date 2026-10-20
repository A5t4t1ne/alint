//! `syntax-check` — the part of upstream's `ansible-playbook
//! --syntax-check` that can be decided without running Ansible.
//!
//! Upstream runs ansible-core over every playbook and reports the first
//! error it raises. Most of those need Ansible itself (an uninstalled
//! role or module, an inventory), and alint does not run it. One
//! everyday mistake is plain structure, though: a play's `tasks:` (or
//! `pre_tasks`, `post_tasks`, `handlers`, or a block's `block`, `rescue`,
//! `always`) written as a mapping, its `-` forgotten. Ansible refuses the
//! playbook, and so does this rule — with or without ansible-lint
//! installed, which the `schema` rule (that would also notice) needs.

use crate::ansible::{FileKind, LintFile};
use crate::config::Profile;
use crate::rules::schema::json::J;
use crate::rules::{Ctx, Rule};
use crate::yaml::{Node, Span, Value};

pub struct SyntaxCheckRule;

impl Rule for SyntaxCheckRule {
    fn id(&self) -> &'static str {
        "syntax-check"
    }

    fn description(&self) -> &'static str {
        "Ansible must be able to load the playbook"
    }

    fn profile(&self) -> Option<Profile> {
        Some(Profile::Min)
    }

    fn tags(&self) -> &'static [&'static str] {
        &["core", "unskippable"]
    }

    fn check_document(&self, file: &LintFile, ctx: &mut Ctx) {
        if file.kind != FileKind::Playbook {
            return;
        }
        if let Some((span, message)) = file.root.and_then(malformed_block) {
            ctx.report("syntax-check[specific]", span, message);
        }
    }
}

/// The first task list in a playbook that is neither a list nor empty,
/// the way Ansible meets it: where, and its message.
pub(crate) fn malformed_block(root: &Node) -> Option<(Span, String)> {
    for play in root.as_seq()? {
        for section in ["pre_tasks", "tasks", "post_tasks", "handlers"] {
            if let Some(found) = play
                .entry(section)
                .and_then(|(k, v)| check_list(section, k, v))
            {
                return Some(found);
            }
        }
    }
    None
}

/// `section`'s value must be a list (or nothing); its blocks' sections
/// too.
fn check_list(section: &str, key: &Node, value: &Node) -> Option<(Span, String)> {
    let items = match &value.value {
        Value::Seq(items) => items,
        Value::Null => return None,
        _ => {
            let shown = J::from_node(value).map_or_else(String::new, |v| v.repr());
            let class = match &value.value {
                Value::Map(_) => "dict",
                Value::Str(_) => "str",
                Value::Int(_) => "int",
                Value::Float(_) => "float",
                Value::Bool(_) => "bool",
                Value::Seq(_) | Value::Null => "list",
            };
            return Some((
                key.span,
                format!(
                    "A malformed block was encountered while loading {section}: {shown} should be a list or None but is <class '{class}'>"
                ),
            ));
        }
    };
    for item in items {
        if !item.has("block") {
            continue;
        }
        for inner in ["block", "rescue", "always"] {
            if let Some(found) = item.entry(inner).and_then(|(k, v)| check_list(inner, k, v)) {
                return Some(found);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use crate::rules::testutil::lint;

    fn found(src: &str) -> Vec<u32> {
        lint("site.yml", src)
            .into_iter()
            .filter(|(id, _)| id == "syntax-check[specific]")
            .map(|(_, line)| line)
            .collect()
    }

    #[test]
    fn a_task_list_written_as_a_mapping_is_reported() {
        let src = "---\n- name: P\n  hosts: all\n  tasks:\n    name: Not a list\n    ansible.builtin.debug:\n      msg: hi\n";
        assert_eq!(found(src), [4]);
        let nested = "---\n- name: P\n  hosts: all\n  tasks:\n    - name: B\n      block:\n        name: Inner\n";
        assert_eq!(found(nested), [6]);
        assert!(found("---\n- name: P\n  hosts: all\n  tasks:\n  handlers: []\n").is_empty());
        // Only the first one: Ansible stops there.
        let two = "---\n- name: P\n  hosts: all\n  tasks: {}\n  handlers: x\n";
        assert_eq!(found(two), [4]);
    }
}
