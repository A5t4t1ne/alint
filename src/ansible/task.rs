//! The Ansible semantic layer: plays, tasks and action detection.
//!
//! Rules never walk raw YAML for structure; they work against [`Play`] and
//! [`Task`] views extracted here. Views borrow from the parsed tree
//! (zero-copy), so building them costs a handful of small allocations per
//! file.

use std::borrow::Cow;

use crate::yaml::{Node, Span, Value};

use super::file::{FileKind, LintFile};
use super::keywords::{is_builtin_module, is_task_keyword};
use super::splitter;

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
    /// Argument mapping for dict-form invocations, as written. For the
    /// `action:`/`local_action:` map form this includes the `module`
    /// entry itself. Rules asking about parameters want [`Action::params`],
    /// which also sees `key=value` arguments and the task's `args:`.
    pub args: Option<&'a Node>,
    /// Free-form argument string as written, e.g. `command: echo hi` or
    /// the part of `action: copy src=a dest=b` after the module name.
    pub free_form: Option<&'a str>,
    /// The arguments as Ansible's `ModuleArgsParser` sees them, when they
    /// differ from `args`: `key=value` pairs parsed out of the free-form
    /// string and the task's `args:` mapping merged in.
    normalized: Option<Node>,
    /// What is left of the free-form string once its `key=value` pairs
    /// are taken out (Ansible's `_raw_params`).
    raw_params: Option<Cow<'a, str>>,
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

    /// The module's arguments the way Ansible hands them to it: the
    /// dict form as written, or the `key=value` pairs of a free-form
    /// string, with the task's `args:` mapping merged underneath.
    pub fn params(&self) -> Option<&Node> {
        self.normalized.as_ref().or(self.args)
    }

    pub fn arg(&self, name: &str) -> Option<&Node> {
        self.params()?.get(name)
    }

    /// Whether a parameter is passed, in whichever form.
    pub fn has_param(&self, name: &str) -> bool {
        self.arg(name).is_some()
    }

    /// The free-form part of the arguments that is not a `key=value`
    /// pair (Ansible's `_raw_params`): the command line of `command`,
    /// the file name of `include_tasks`.
    pub fn raw_params(&self) -> Option<&str> {
        self.raw_params.as_deref()
    }

    /// The command text for command-ish modules: the `cmd` argument, or
    /// else the free-form command line — without the `creates=`-style
    /// parameters that may ride along in it — the way upstream's
    /// `get_cmd_args` picks it.
    pub fn command_text(&self) -> Option<&str> {
        self.arg("cmd")
            .and_then(Node::as_str)
            .or_else(|| self.raw_params())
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
    // The task's `args:` keyword: a mapping is merged underneath the
    // module's own arguments (which win on a clash), as Ansible does.
    let task_args = map
        .iter()
        .find(|(k, _)| k.as_str() == Some("args"))
        .map(|(_, v)| v)
        .filter(|v| v.as_map().is_some());

    for (key_node, value) in map {
        let Some(key) = key_node.as_str() else {
            continue;
        };

        if key == "action" || key == "local_action" {
            return match &value.value {
                Value::Str(text) => {
                    let (module, rest) = split_module_string(text)?;
                    Some(Action::new(
                        module,
                        key_node.span,
                        None,
                        rest,
                        value.span,
                        task_args,
                    ))
                }
                Value::Map(_) => {
                    let spec = value.get("module")?;
                    let (module, rest) = split_module_string(spec.as_str()?)?;
                    Some(Action::new(
                        module,
                        key_node.span,
                        Some(value),
                        rest,
                        spec.span,
                        task_args,
                    ))
                }
                _ => None,
            };
        }

        if !is_task_keyword(key) {
            return Some(match &value.value {
                Value::Str(text) => {
                    Action::new(key, key_node.span, None, Some(text), value.span, task_args)
                }
                Value::Map(_) => {
                    Action::new(key, key_node.span, Some(value), None, value.span, task_args)
                }
                // e.g. `setup:` with null args.
                _ => Action::new(key, key_node.span, None, None, value.span, task_args),
            });
        }
    }
    None
}

/// The module name and the rest of an `action: <module> <args>` string,
/// split the way Ansible splits it — so `{{ packager }} pkg=x` names the
/// templated module `{{ packager }}`, not `{{`.
fn split_module_string(text: &str) -> Option<(&str, Option<&str>)> {
    let first = splitter::split_args(text)
        .and_then(|tokens| tokens.into_iter().next())
        .map(|token| token.trim().to_string());
    let module_len = match &first {
        Some(token) if !token.is_empty() && text.trim_start().starts_with(token.as_str()) => {
            token.len()
        }
        // Unbalanced quoting: fall back to the first whitespace-separated word.
        _ => text
            .trim_start()
            .find(char::is_whitespace)
            .unwrap_or(text.trim_start().len()),
    };
    let trimmed = text.trim_start();
    let module = &trimmed[..module_len];
    if module.is_empty() {
        return None;
    }
    let rest = trimmed[module_len..].trim();
    Some((module, (!rest.is_empty()).then_some(rest)))
}

/// Modules whose free-form string is a command line (`MODULE_REQUIRE_ARGS`):
/// only a few known parameters are pulled out of it as `key=value`.
fn takes_raw_command(module: &str) -> bool {
    let short = module
        .strip_prefix("ansible.builtin.")
        .or_else(|| module.strip_prefix("ansible.legacy."))
        .unwrap_or(module);
    matches!(
        short,
        "command" | "raw" | "script" | "shell" | "win_command" | "win_shell"
    ) || matches!(
        module,
        "ansible.windows.win_command" | "ansible.windows.win_shell"
    )
}

impl<'a> Action<'a> {
    /// Assemble an action and work out its effective parameters.
    /// `dict` is the argument mapping as written (for the `action:` map
    /// form, the whole mapping including `module`), `free_form` the
    /// argument string, `span` where that string sits.
    fn new(
        module: &'a str,
        key_span: Span,
        dict: Option<&'a Node>,
        free_form: Option<&'a str>,
        span: Span,
        task_args: Option<&'a Node>,
    ) -> Self {
        let mut action = Action {
            module,
            key_span,
            args: dict,
            free_form,
            normalized: None,
            raw_params: None,
        };

        let parsed = free_form.and_then(|text| splitter::parse_kv(text, takes_raw_command(module)));
        let from_map_form = dict.is_some_and(|d| d.has("module"));
        let has_pairs = parsed.as_ref().is_some_and(|kv| !kv.pairs.is_empty());

        action.raw_params = match (&parsed, free_form) {
            (Some(kv), Some(text)) => kv.raw_params.as_ref().map(|raw| {
                if raw == text {
                    Cow::Borrowed(text)
                } else {
                    Cow::Owned(raw.clone())
                }
            }),
            // Unbalanced quotes: Ansible rejects the task; keep the text.
            (None, Some(text)) => Some(Cow::Borrowed(text)),
            _ => None,
        };

        if !(has_pairs || from_map_form || task_args.is_some()) {
            return action;
        }

        let mut entries: Vec<(Node, Node)> = Vec::new();
        let mut set = |key: Node, value: Node| {
            let name = key.as_str().map(str::to_string);
            match entries
                .iter_mut()
                .find(|(k, _)| k.as_str().map(str::to_string) == name)
            {
                Some(existing) => existing.1 = value,
                None => entries.push((key, value)),
            }
        };
        for (k, v) in task_args.and_then(Node::as_map).unwrap_or(&[]) {
            set(k.clone(), v.clone());
        }
        for (k, v) in dict.and_then(Node::as_map).unwrap_or(&[]) {
            if from_map_form && k.as_str() == Some("module") {
                continue;
            }
            set(k.clone(), v.clone());
        }
        for (k, v) in parsed.map(|kv| kv.pairs).unwrap_or_default() {
            let node = |text: String| Node {
                value: Value::Str(text),
                span,
            };
            set(node(k), node(v));
        }
        action.normalized = Some(Node {
            value: Value::Map(entries),
            span: dict.map_or(span, |d| d.span),
        });
        action
    }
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

    /// Arguments written as `key=value` are the arguments Ansible sees,
    /// so they are the ones rules see.
    #[test]
    fn key_value_arguments_are_normalized_like_ansible_does() {
        let src = "\
- file: path=/x state=directory mode=0755
- command: creates=/x echo hi chdir=/tmp
- action: copy src=a dest=b
- local_action:
    module: shell cmd=ls warn=no
    chdir: /tmp
- apt:
    name: x
  args:
    name: overridden
    state: present
- debug: msg hi
";
        with_file("roles/r/tasks/main.yml", src, |file| {
            let tasks = tasks(file);
            let text = |i: usize, key: &str| {
                tasks[i]
                    .action
                    .as_ref()
                    .unwrap()
                    .arg(key)
                    .and_then(Node::as_str)
                    .map(str::to_string)
            };
            // Values stay strings, as `parse_kv` leaves them.
            assert_eq!(text(0, "mode").as_deref(), Some("0755"));
            assert_eq!(text(0, "state").as_deref(), Some("directory"));
            assert!(tasks[0].action.as_ref().unwrap().raw_params().is_none());

            // A command line keeps everything but its own parameters.
            let command = tasks[1].action.as_ref().unwrap();
            assert_eq!(text(1, "creates").as_deref(), Some("/x"));
            assert_eq!(text(1, "chdir").as_deref(), Some("/tmp"));
            assert_eq!(command.raw_params(), Some("echo hi"));
            assert_eq!(command.command_text(), Some("echo hi"));

            assert_eq!(text(2, "dest").as_deref(), Some("b"));

            // The map form's `module` is the module, not a parameter;
            // for `shell`, `cmd=ls` is part of the command line while
            // `warn=` is one of the parameters it takes inline.
            let shell = tasks[3].action.as_ref().unwrap();
            assert_eq!(shell.module, "shell");
            assert!(!shell.has_param("module"));
            assert_eq!(text(3, "chdir").as_deref(), Some("/tmp"));
            assert_eq!(text(3, "warn").as_deref(), Some("no"));
            assert_eq!(shell.raw_params(), Some("cmd=ls"));

            // `args:` sits underneath the module's own arguments.
            assert_eq!(text(4, "name").as_deref(), Some("x"));
            assert_eq!(text(4, "state").as_deref(), Some("present"));

            let debug = tasks[5].action.as_ref().unwrap();
            assert_eq!(debug.raw_params(), Some("msg hi"));
            assert!(debug.params().is_none());
        });
    }

    /// `action: "{{ packager }} pkg=x"` names a templated module; the
    /// name is split the way Ansible splits it, not at the first space.
    #[test]
    fn a_templated_module_name_is_kept_whole() {
        let src = "- action: \"{{ packager }} pkg=x state=latest\"\n";
        with_file("roles/r/tasks/main.yml", src, |file| {
            let tasks = tasks(file);
            let action = tasks[0].action.as_ref().unwrap();
            assert_eq!(action.module, "{{ packager }}");
            assert_eq!(action.arg("state").and_then(Node::as_str), Some("latest"));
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
