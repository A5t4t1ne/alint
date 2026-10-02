//! The Ansible semantic layer: plays, tasks and action detection.
//!
//! Rules never walk raw YAML for structure; they work against [`Play`] and
//! [`Task`] views extracted here. Views borrow from the parsed tree
//! (zero-copy), so building them costs a handful of small allocations per
//! file.

use crate::yaml::{Node, Span, Value};

use super::file::{FileKind, LintFile};
use super::keywords::{is_builtin_module, is_task_keyword};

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

impl<'a> Action<'a> {
    /// Module name reduced to the short form rules key their tables on.
    ///
    /// `ansible.builtin.` / `ansible.legacy.` prefixes are stripped
    /// outright. A third-party FQCN resolves to its last segment **only
    /// when that segment is not itself a builtin module's name** — the
    /// invariant that makes generic stripping safe:
    ///
    /// > a foreign module is never aliased onto a builtin's name.
    ///
    /// Some other collection's `service` module has nothing to do with
    /// `ansible.builtin.service`, so `some.other.service` stays fully
    /// qualified and matches no table. But `community.general.pacman`
    /// (and any other collection's `pacman`) resolves to `pacman`,
    /// because no builtin claims that name and every rule table entry
    /// spelled `pacman` means the package manager.
    ///
    /// This replaced a hand-maintained FQCN list whose entries turned out
    /// to be exactly the non-builtin names the rule tables key on — the
    /// list was approximating this rule, one collection at a time, and
    /// silently missed the same module shipped by anyone else.
    pub fn short_module(&self) -> &'a str {
        if let Some(rest) = self
            .module
            .strip_prefix("ansible.builtin.")
            .or_else(|| self.module.strip_prefix("ansible.legacy."))
        {
            return rest;
        }
        // An FQCN is exactly `namespace.collection.module`; anything with
        // a different shape is not one, and is left alone.
        let mut segments = self.module.split('.');
        match (
            segments.next(),
            segments.next(),
            segments.next(),
            segments.next(),
        ) {
            (Some(_), Some(_), Some(last), None) if !is_builtin_module(last) => last,
            _ => self.module,
        }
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
    /// Whether `module_defaults` is set on this task or anything
    /// enclosing it. Defaults supply module parameters that are nowhere
    /// in the task's own text, so `args[missing]` must stay quiet when
    /// one is in scope rather than report a parameter that is in fact
    /// provided.
    pub module_defaults_in_scope: bool,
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
                let play_defaults = play.get("module_defaults").is_some();
                for (section, is_handler) in PLAY_TASK_SECTIONS {
                    if let Some(seq) = play.get(section) {
                        collect_tasks(
                            seq,
                            is_handler,
                            play_become,
                            strategy_free,
                            play_defaults,
                            &mut out,
                        );
                    }
                }
            }
        }
        FileKind::Tasks => collect_tasks(root, false, false, false, false, &mut out),
        FileKind::Handlers => collect_tasks(root, true, false, false, false, &mut out),
        _ => {}
    }
    out
}

fn collect_tasks<'a>(
    seq: &'a Node,
    is_handler: bool,
    inherit_become: bool,
    strategy_free: bool,
    inherit_module_defaults: bool,
    out: &mut Vec<Task<'a>>,
) {
    let Some(items) = seq.as_seq() else { return };
    for item in items {
        let Some(map) = item.as_map() else { continue };
        let become_here = item
            .get("become")
            .map(Node::truthy)
            .unwrap_or(inherit_become);
        // Unlike `become`, defaults only ever accumulate: an inner
        // `module_defaults` adds to the enclosing one rather than
        // replacing it, so presence anywhere up the chain counts.
        let defaults_here = inherit_module_defaults || item.has("module_defaults");
        let is_block = item.has("block") || item.has("rescue") || item.has("always");
        // A block is a task too. It carries `when`, `ignore_errors`,
        // `vars`, a `name` — keywords whose rules apply to it exactly as
        // they apply to anything else, and which are invisible to every
        // rule if only the block's children are ever handed out.
        // ansible-lint yields blocks for the same reason, and the two
        // rules it withholds from them (`no-changed-when`,
        // `risky-shell-pipe`) both need a module, which a block has not
        // got — so they exclude themselves here.
        out.push(Task {
            node: item,
            is_handler,
            become_inherited: inherit_become,
            play_strategy_free: strategy_free,
            module_defaults_in_scope: defaults_here,
            action: detect_action(map),
        });
        if is_block {
            for section in ["block", "rescue", "always"] {
                if let Some(inner) = item.get(section) {
                    collect_tasks(
                        inner,
                        is_handler,
                        become_here,
                        strategy_free,
                        defaults_here,
                        out,
                    );
                }
            }
        }
    }
}

/// Find the module invocation in a task mapping: either the first key that
/// is not a task keyword, or the `action:`/`local_action:` forms.
fn detect_action<'a>(map: &'a [(Node, Node)]) -> Option<Action<'a>> {
    for (key_node, value) in map {
        let Some(key) = key_node.as_str() else {
            continue;
        };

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
    use crate::ansible::file::{classify, role_of, Workspace};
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
            supported_ansible_also: &[],
            extra_checks: false,
            parse_failed: false,
            role: role_of(path),
            workspace: Workspace::default(),
            collections: None,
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
            // Four real tasks plus the block itself, which is a task as
            // far as the keyword rules are concerned.
            assert_eq!(tasks.len(), 5);
            assert!(tasks.iter().all(|t| t.become_inherited));
            assert!(tasks[4].is_handler);

            // The block carries no module, so the action-based rules
            // pass over it without needing to know what it is.
            assert!(tasks[1].action.is_none());
            assert!(tasks[1].node.has("block"));

            let modules: Vec<_> = tasks
                .iter()
                .filter_map(|t| t.action.as_ref())
                .map(|a| a.short_module())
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

    /// `short_module()` for a single-task snippet.
    fn short_of(src: &str) -> String {
        with_file("roles/r/tasks/main.yml", src, |file| {
            tasks(file)[0]
                .action
                .as_ref()
                .expect("snippet must have an action")
                .short_module()
                .to_string()
        })
    }

    #[test]
    fn short_module_strips_the_ansible_prefixes() {
        assert_eq!(short_of("- ansible.builtin.copy:\n    dest: /a\n"), "copy");
        assert_eq!(short_of("- ansible.legacy.copy:\n    dest: /a\n"), "copy");
        assert_eq!(short_of("- copy:\n    dest: /a\n"), "copy");
    }

    #[test]
    fn short_module_resolves_any_collections_non_builtin_module() {
        // No builtin claims these names, so the collection that ships
        // them does not matter — which is the point: the old explicit
        // list only knew about community.general.
        assert_eq!(
            short_of("- community.general.pacman:\n    name: x\n"),
            "pacman"
        );
        assert_eq!(short_of("- kewlfft.aur.pacman:\n    name: x\n"), "pacman");
        assert_eq!(
            short_of("- community.general.htpasswd:\n    path: /a\n"),
            "htpasswd"
        );
        assert_eq!(
            short_of("- community.general.ini_file:\n    path: /a\n"),
            "ini_file"
        );
        assert_eq!(
            short_of("- some.vendor.archive:\n    path: /a\n"),
            "archive"
        );
    }

    #[test]
    fn short_module_never_aliases_a_foreign_module_onto_a_builtin() {
        // The invariant that makes generic stripping safe: another
        // collection's `service`/`copy`/`file` is a different module, so
        // it stays qualified and matches no rule table keyed on the
        // builtin's short name.
        for module in ["service", "copy", "file", "template", "command", "set_fact"] {
            let src = format!("- some.other.{module}:\n    x: 1\n");
            assert_eq!(
                short_of(&src),
                format!("some.other.{module}"),
                "a foreign `{module}` must not resolve to the builtin"
            );
        }
    }

    #[test]
    fn no_builtin_name_is_reachable_from_a_foreign_fqcn() {
        // The invariant above, checked against the whole builtin table
        // rather than a sample: generic stripping must not be able to
        // produce *any* builtin's short name from another collection's
        // module, whatever gets added to that table later.
        for module in super::super::keywords::BUILTIN_MODULES {
            let resolved = short_of(&format!("- some.other.{module}:\n    x: 1\n"));
            assert_eq!(
                resolved,
                format!("some.other.{module}"),
                "foreign `{module}` leaked onto the builtin name"
            );
        }
    }

    #[test]
    fn short_module_leaves_non_fqcn_shapes_alone() {
        // An FQCN is exactly namespace.collection.module; anything else
        // is not one and is not second-guessed.
        assert_eq!(short_of("- two.segments:\n    x: 1\n"), "two.segments");
        assert_eq!(short_of("- a.b.c.d:\n    x: 1\n"), "a.b.c.d");
    }
}
