//! Rules about the shape of a play, a tasks file or a role's loops:
//! `complexity` and `loop-var-prefix`, as ansible-lint checks them.

use crate::ansible::{FileKind, LintFile, Play, Task};
use crate::config::Profile;
use crate::rules::{Ctx, Rule};
use crate::upstream::Upstream;
use crate::yaml::{Node, Pos, Span};

/// `complexity` — a play with too many tasks (`[play]`), blocks nested
/// too deep (`[nesting]`), and since 26.x a tasks file with too many
/// tasks (`[tasks]`). The limits are `max_tasks` and `max_block_depth`.
pub struct ComplexityRule;

impl Rule for ComplexityRule {
    fn id(&self) -> &'static str {
        "complexity"
    }

    fn description(&self) -> &'static str {
        "Checks for complex plays and tasks"
    }

    // In no upstream profile: it runs only when none is selected.
    fn profile(&self) -> Option<Profile> {
        Some(Profile::Production)
    }

    fn tags(&self) -> &'static [&'static str] {
        &["experimental"]
    }

    fn check_play(&self, play: &Play, ctx: &mut Ctx) {
        let max = ctx.file.options.max_tasks;
        let count = play
            .get("tasks")
            .and_then(Node::as_seq)
            .map_or(0, <[Node]>::len);
        if count > max {
            ctx.report(
                "complexity[play]",
                play.node.span,
                format!("Maximum tasks allowed in a play is {max}."),
            );
        }
    }

    fn check_document(&self, file: &LintFile, ctx: &mut Ctx) {
        let Some(root) = file.root else { return };
        let max_depth = file.options.max_block_depth;
        // How many `block:` lists each block sits in.
        let mut lists: Vec<&Node> = Vec::new();
        match file.kind {
            FileKind::Playbook => {
                for play in root.as_seq().unwrap_or(&[]) {
                    for section in ["pre_tasks", "tasks", "post_tasks", "handlers"] {
                        lists.extend(play.get(section));
                    }
                }
            }
            FileKind::Tasks | FileKind::Handlers => lists.push(root),
            _ => return,
        }
        for list in lists {
            nesting(list, 0, max_depth, ctx);
        }
        // A whole tasks file, blocks counted as tasks too (26.x).
        if file.upstream >= Upstream::Latest
            && matches!(file.kind, FileKind::Tasks | FileKind::Handlers)
        {
            let max = file.options.max_tasks;
            let count = crate::ansible::tasks(file).len();
            if count > max {
                ctx.report(
                    "complexity[tasks]",
                    Span::point(Pos { line: 1, col: 0 }),
                    format!(
                        "File contains {count} tasks, exceeding the maximum of {max}. Consider using `ansible.builtin.include_tasks` to split the tasks into smaller files."
                    ),
                );
            }
        }
    }
}

/// Report each block that sits in more than `max` `block:` lists.
fn nesting(list: &Node, depth: usize, max: usize, ctx: &mut Ctx) {
    for item in list.as_seq().unwrap_or(&[]) {
        if !(item.has("block") || item.has("rescue") || item.has("always")) {
            continue;
        }
        if depth > max {
            ctx.report(
                "complexity[nesting]",
                item.span,
                format!(
                    "Replace nested block with an include_tasks to make code easier to maintain. Maximum block depth allowed is {max}."
                ),
            );
        }
        if let Some(inner) = item.get("block") {
            nesting(inner, depth + 1, max, ctx);
        }
        for section in ["rescue", "always"] {
            if let Some(inner) = item.get(section) {
                nesting(inner, depth, max, ctx);
            }
        }
    }
}

/// `loop-var-prefix` — a loop in a role names its variable with the
/// configured prefix (`loop_var_prefix`, e.g. `^(__|{role}_)`), so it
/// cannot clash with a loop in the playbook using the role.
pub struct LoopVarPrefixRule;

impl Rule for LoopVarPrefixRule {
    fn id(&self) -> &'static str {
        "loop-var-prefix"
    }

    fn description(&self) -> &'static str {
        "Looping inside roles has the risk of clashing with loops from user-playbooks"
    }

    // In no upstream profile: it runs only when none is selected.
    fn profile(&self) -> Option<Profile> {
        Some(Profile::Production)
    }

    fn tags(&self) -> &'static [&'static str] {
        &["idiom"]
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        let (Some(pattern), Some(role)) = (&ctx.file.options.loop_var_prefix, ctx.file.role) else {
            return;
        };
        let Some((loop_key, _)) = task.node.as_map().and_then(|entries| {
            entries
                .iter()
                .find(|(k, _)| k.as_str() == Some("loop"))
                .or_else(|| {
                    entries
                        .iter()
                        .find(|(k, _)| k.as_str().is_some_and(|k| k.starts_with("with_")))
                })
        }) else {
            return;
        };
        let identifier: String = role
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let expanded = pattern.replace("{role}", &identifier);
        let Ok(regex) = super::schema::regex::Regex::new(&expanded) else {
            return;
        };
        let loop_var = task
            .get("loop_control")
            .and_then(|control| control.get("loop_var"))
            .filter(|var| var.as_str().is_some_and(|text| !text.is_empty()));
        match loop_var {
            Some(var) => {
                let text = var.as_str().unwrap_or_default();
                if !regex.matches_start(text) {
                    ctx.report(
                        "loop-var-prefix[wrong]",
                        var.span,
                        format!(
                            "Loop variable name does not match /{pattern}/ regex, where role={identifier}."
                        ),
                    );
                }
            }
            None => ctx.report(
                "loop-var-prefix[missing]",
                loop_key.span,
                format!(
                    "Replace unsafe implicit `item` loop variable by adding a `loop_var` that is matching /{pattern}/ regex."
                ),
            ),
        }
    }
}

/// `sanity` — the entries of a collection's `tests/sanity/ignore-*.txt`.
/// The file is not YAML: the runner reads it (see
/// `crate::runner`), and this rule only takes part in selection.
pub struct SanityRule;

impl Rule for SanityRule {
    fn id(&self) -> &'static str {
        "sanity"
    }

    fn description(&self) -> &'static str {
        "Identifies non-allowed entries in the tests/sanity/ignore*.txt files"
    }

    fn profile(&self) -> Option<Profile> {
        Some(Profile::Production)
    }

    fn tags(&self) -> &'static [&'static str] {
        &["idiom"]
    }
}

#[cfg(test)]
mod tests {
    use crate::config::Config;
    use crate::rules::testutil::{default_config, has_rule, lint_with_config};

    fn with_prefix() -> Config {
        let mut config = default_config();
        config.rule_options.loop_var_prefix = Some("^(__|{role}_)".to_string());
        config
    }

    #[test]
    fn a_role_loop_names_its_variable_with_the_prefix() {
        let lint =
            |src: &str| lint_with_config("roles/my-role/tasks/main.yml", src, &with_prefix());
        let missing = "- name: T\n  ansible.builtin.debug:\n    msg: \"{{ item }}\"\n  loop: [1]\n";
        assert!(has_rule(&lint(missing), "loop-var-prefix[missing]"));
        let wrong = format!("{missing}  loop_control:\n    loop_var: thing\n");
        assert!(has_rule(&lint(&wrong), "loop-var-prefix[wrong]"));
        let right = format!("{missing}  loop_control:\n    loop_var: my_role_thing\n");
        assert!(!has_rule(&lint(&right), "loop-var-prefix"));
        // Without the setting, or outside a role, nothing is checked.
        assert!(!has_rule(
            &lint_with_config("roles/r/tasks/main.yml", missing, &default_config()),
            "loop-var-prefix[missing]"
        ));
        assert!(!has_rule(
            &lint_with_config("tasks/main.yml", missing, &with_prefix()),
            "loop-var-prefix[missing]"
        ));
    }

    #[test]
    fn complexity_counts_tasks_and_block_depth() {
        let mut config = default_config();
        config.rule_options.max_tasks = 2;
        config.rule_options.max_block_depth = 1;
        let task = "    - name: T\n      ansible.builtin.ping:\n";
        let play = format!("---\n- name: P\n  hosts: all\n  tasks:\n{task}{task}{task}");
        assert!(has_rule(
            &lint_with_config("site.yml", &play, &config),
            "complexity[play]"
        ));
        let file = "---\n- name: T\n  ansible.builtin.ping:\n".to_string()
            + "- name: U\n  ansible.builtin.ping:\n- name: V\n  ansible.builtin.ping:\n";
        assert!(has_rule(
            &lint_with_config("roles/r/tasks/main.yml", &file, &config),
            "complexity[tasks]"
        ));
        let nested = "---\n- name: A\n  block:\n    - name: B\n      block:\n        - name: C\n          block:\n            - ansible.builtin.ping:\n";
        let found = lint_with_config("roles/r/tasks/main.yml", nested, &config);
        assert_eq!(
            found
                .iter()
                .filter(|(id, _)| id == "complexity[nesting]")
                .count(),
            1,
            "{found:?}"
        );
    }
}
