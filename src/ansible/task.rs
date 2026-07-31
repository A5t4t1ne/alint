//! The Ansible semantic layer: plays, tasks and action detection.
//!
//! Rules never walk raw YAML for structure; they work against [`Play`] and
//! [`Task`] views extracted here. Views borrow from the parsed tree
//! (zero-copy), so building them costs a handful of small allocations per
//! file.

use crate::yaml::{Node, Span, Value};

use super::file::{FileKind, LintFile};
use super::keywords::is_task_keyword;

/// A play inside a playbook.
pub struct Play<'a> {
    pub node: &'a Node,
}

impl<'a> Play<'a> {
    pub fn get(&self, key: &str) -> Option<&'a Node> {
        self.node.get(key)
    }

    /// `- import_playbook:` entries are plays syntactically but carry no
    /// hosts/tasks; several rules skip them.
    pub fn is_playbook_import(&self) -> bool {
        self.node.has("import_playbook")
    }
}

/// All plays in a playbook file.
pub fn plays<'a>(file: &LintFile<'a>) -> Vec<Play<'a>> {
    if file.kind != FileKind::Playbook {
        return Vec::new();
    }
    file.root
        .and_then(|r| r.as_seq())
        .map(|items| {
            items
                .iter()
                .filter(|item| item.as_map().is_some())
                .map(|node| Play { node })
                .collect()
        })
        .unwrap_or_default()
}

/// The module invocation inside a task.
pub struct Action<'a> {
    /// Module name as written (possibly fully qualified).
    pub module: &'a str,
    /// Span of the key naming the module — the natural diagnostic anchor.
    pub key_span: Span,
    /// Argument mapping for dict-form invocations. For `action:`/
    /// `local_action:` map form this includes the `module` entry itself.
    pub args: Option<&'a Node>,
    /// Free-form argument string, e.g. `command: echo hi`.
    pub free_form: Option<&'a str>,
}

/// Third-party collection modules that rules key on by short name (package
/// managers, `hg`, `htpasswd`/`ini_file`, `archive`). Listed explicitly —
/// the same way ansible-lint's own rule tables enumerate both spellings —
/// rather than stripping any collection prefix generically, which would
/// risk mistaking an unrelated third-party module for a same-named
/// builtin one (e.g. some other collection's own `service` module).
const KNOWN_COLLECTION_MODULES: &[(&str, &str)] = &[
    ("community.general.apk", "apk"),
    ("community.general.archive", "archive"),
    ("community.general.hg", "hg"),
    ("community.general.homebrew", "homebrew"),
    ("community.general.htpasswd", "htpasswd"),
    ("community.general.ini_file", "ini_file"),
    ("community.general.pacman", "pacman"),
    ("community.general.zypper", "zypper"),
];

impl<'a> Action<'a> {
    /// Module name with any `ansible.builtin.` / `ansible.legacy.` prefix
    /// stripped, or a known third-party FQCN resolved to its short name,
    /// for rules keyed on the short name.
    pub fn short_module(&self) -> &'a str {
        self.module
            .strip_prefix("ansible.builtin.")
            .or_else(|| self.module.strip_prefix("ansible.legacy."))
            .or_else(|| {
                KNOWN_COLLECTION_MODULES
                    .iter()
                    .find(|(fqcn, _)| *fqcn == self.module)
                    .map(|(_, short)| *short)
            })
            .unwrap_or(self.module)
    }

    pub fn arg(&self, name: &str) -> Option<&'a Node> {
        self.args?.get(name)
    }

    /// Whether a parameter is present in either dict args or as a
    /// `name=value` pair inside the free-form string.
    pub fn has_param(&self, name: &str) -> bool {
        if self.arg(name).is_some() {
            return true;
        }
        match self.free_form {
            Some(text) => text.split_whitespace().any(|token| {
                token
                    .strip_prefix(name)
                    .is_some_and(|rest| rest.starts_with('='))
            }),
            None => false,
        }
    }

    /// The command text for command-ish modules: the free-form string or
    /// the `cmd` argument.
    pub fn command_text(&self) -> Option<&'a str> {
        self.free_form
            .or_else(|| self.arg("cmd").and_then(|n| n.as_str()))
    }
}

/// One task, flattened out of any block/rescue/always nesting.
pub struct Task<'a> {
    pub node: &'a Node,
    pub is_handler: bool,
    /// `become` set on an enclosing play or block (used by `partial-become`
    /// to avoid false positives when privilege escalation is inherited).
    pub become_inherited: bool,
    /// Whether the enclosing play sets `strategy: free` (used by
    /// `run-once`, since `run_once` combined with the free strategy is a
    /// well-known Ansible gotcha: the "one host" is not deterministic).
    pub play_strategy_free: bool,
    pub action: Option<Action<'a>>,
}

impl<'a> Task<'a> {
    pub fn get(&self, key: &str) -> Option<&'a Node> {
        self.node.get(key)
    }

    pub fn entry(&self, key: &str) -> Option<(&'a Node, &'a Node)> {
        self.node.entry(key)
    }

    pub fn span(&self) -> Span {
        self.node.span
    }
}

/// Sections of a play that contain tasks, with their handler-ness.
const PLAY_TASK_SECTIONS: [(&str, bool); 4] = [
    ("pre_tasks", false),
    ("tasks", false),
    ("post_tasks", false),
    ("handlers", true),
];

/// Extract every task in a file, recursing through blocks.
pub fn tasks<'a>(file: &LintFile<'a>) -> Vec<Task<'a>> {
    let mut out = Vec::new();
    let Some(root) = file.root else {
        return out;
    };
    match file.kind {
        FileKind::Playbook => {
            for play in plays(file) {
                let play_become = play.get("become").is_some_and(Node::truthy);
                let strategy_free = play.get("strategy").and_then(Node::as_str) == Some("free");
                for (section, is_handler) in PLAY_TASK_SECTIONS {
                    if let Some(seq) = play.get(section) {
                        collect_tasks(seq, is_handler, play_become, strategy_free, &mut out);
                    }
                }
            }
        }
        FileKind::Tasks => collect_tasks(root, false, false, false, &mut out),
        FileKind::Handlers => collect_tasks(root, true, false, false, &mut out),
        _ => {}
    }
    out
}

fn collect_tasks<'a>(
    seq: &'a Node,
    is_handler: bool,
    inherit_become: bool,
    strategy_free: bool,
    out: &mut Vec<Task<'a>>,
) {
    let Some(items) = seq.as_seq() else { return };
    for item in items {
        let Some(map) = item.as_map() else { continue };
        let become_here = item
            .get("become")
            .map(Node::truthy)
            .unwrap_or(inherit_become);
        let is_block = item.has("block") || item.has("rescue") || item.has("always");
        if is_block {
            for section in ["block", "rescue", "always"] {
                if let Some(inner) = item.get(section) {
                    collect_tasks(inner, is_handler, become_here, strategy_free, out);
                }
            }
        } else {
            out.push(Task {
                node: item,
                is_handler,
                become_inherited: inherit_become,
                play_strategy_free: strategy_free,
                action: detect_action(map),
            });
        }
    }
}

/// Find the module invocation in a task mapping: either the first key that
/// is not a task keyword, or the `action:`/`local_action:` forms.
fn detect_action<'a>(map: &'a [(Node, Node)]) -> Option<Action<'a>> {
    for (key_node, value) in map {
        let Some(key) = key_node.as_str() else { continue };

        if key == "action" || key == "local_action" {
            match &value.value {
                Value::Str(text) => {
                    let mut parts = text.splitn(2, char::is_whitespace);
                    let module = parts.next().filter(|m| !m.is_empty())?;
                    let rest = parts.next().map(str::trim).filter(|r| !r.is_empty());
                    return Some(Action {
                        module,
                        key_span: key_node.span,
                        args: None,
                        free_form: rest,
                    });
                }
                Value::Map(_) => {
                    let module = value.get("module")?.as_str()?;
                    return Some(Action {
                        module,
                        key_span: key_node.span,
                        args: Some(value),
                        free_form: None,
                    });
                }
                _ => return None,
            }
        }

        if !is_task_keyword(key) {
            return Some(match &value.value {
                Value::Str(text) => Action {
                    module: key,
                    key_span: key_node.span,
                    args: None,
                    free_form: Some(text),
                },
                Value::Map(_) => Action {
                    module: key,
                    key_span: key_node.span,
                    args: Some(value),
                    free_form: None,
                },
                // e.g. `setup:` with null args.
                _ => Action {
                    module: key,
                    key_span: key_node.span,
                    args: None,
                    free_form: None,
                },
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ansible::file::classify;
    use crate::config::YamllintConfig;
    use crate::yaml::parse_str;

    fn with_file<T>(path: &str, src: &str, f: impl FnOnce(&LintFile) -> T) -> T {
        let parsed = parse_str(src).unwrap();
        let root = parsed.docs.first();
        let yamllint = YamllintConfig::default();
        let file = LintFile {
            rel_path: path,
            kind: classify(path, root),
            content: src,
            root,
            load_warnings: &parsed.warnings,
            yamllint: &yamllint,
        };
        f(&file)
    }

    #[test]
    fn playbook_tasks_flatten_blocks_and_track_become() {
        let src = "\
- hosts: all
  become: true
  tasks:
    - name: Plain
      ansible.builtin.command: echo hi
    - block:
        - name: Nested
          ansible.builtin.shell: echo deep
      rescue:
        - name: Saved
          ansible.builtin.debug:
            msg: oops
  handlers:
    - name: Restart thing
      ansible.builtin.service:
        name: thing
        state: restarted
";
        with_file("site.yml", src, |file| {
            let tasks = tasks(file);
            assert_eq!(tasks.len(), 4);
            assert!(tasks.iter().take(3).all(|t| t.become_inherited));
            assert!(tasks[3].is_handler);
            let modules: Vec<_> = tasks
                .iter()
                .map(|t| t.action.as_ref().unwrap().short_module())
                .collect();
            assert_eq!(modules, ["command", "shell", "debug", "service"]);
        });
    }

    #[test]
    fn action_forms_are_recognized() {
        let src = "\
- action: ansible.builtin.copy src=a dest=b
- local_action:
    module: ansible.builtin.shell
    cmd: ls
- ansible.builtin.setup:
";
        with_file("roles/r/tasks/main.yml", src, |file| {
            let tasks = tasks(file);
            let a0 = tasks[0].action.as_ref().unwrap();
            assert_eq!(a0.short_module(), "copy");
            assert_eq!(a0.free_form, Some("src=a dest=b"));
            assert!(a0.has_param("dest"));
            let a1 = tasks[1].action.as_ref().unwrap();
            assert_eq!(a1.short_module(), "shell");
            assert_eq!(a1.command_text(), Some("ls"));
            let a2 = tasks[2].action.as_ref().unwrap();
            assert_eq!(a2.short_module(), "setup");
            assert!(a2.free_form.is_none());
        });
    }

    #[test]
    fn short_module_resolves_known_third_party_collections() {
        let src = "\
- community.general.htpasswd:
    path: /a
- community.general.pacman:
    name: nginx
- some.other.unrelated_module:
    x: 1
";
        with_file("roles/r/tasks/main.yml", src, |file| {
            let tasks = tasks(file);
            assert_eq!(
                tasks[0].action.as_ref().unwrap().short_module(),
                "htpasswd"
            );
            assert_eq!(
                tasks[1].action.as_ref().unwrap().short_module(),
                "pacman"
            );
            // Unknown collections are left fully qualified rather than
            // guessed at, so they can never collide with an unrelated
            // builtin of the same last segment.
            assert_eq!(
                tasks[2].action.as_ref().unwrap().short_module(),
                "some.other.unrelated_module"
            );
        });
    }
}
