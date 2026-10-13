//! Small single-purpose rules that need no shared helpers:
//! `deprecated-local-action`, `ignore-errors`, `package-latest`, `latest`,
//! `partial-become`, `no-relative-paths`, `literal-compare`,
//! `empty-string-compare`, `no-jinja-when`, `key-order`, `no-handler`,
//! `run-once`, `only-builtins`.

use crate::ansible::keywords::is_builtin_module;
use crate::ansible::{Play, Task};
use crate::config::Profile;
use crate::rules::{Ctx, Rule};
use crate::yaml::{Node, Value};

// ---------------------------------------------------------------------------

pub struct DeprecatedLocalActionRule;

impl Rule for DeprecatedLocalActionRule {
    fn id(&self) -> &'static str {
        "deprecated-local-action"
    }

    fn description(&self) -> &'static str {
        "Do not use 'local_action', use 'delegate_to: localhost'"
    }

    fn tags(&self) -> &'static [&'static str] {
        &["deprecations"]
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        if let Some((key, _)) = task.entry("local_action") {
            ctx.report(
                "deprecated-local-action",
                key.span,
                "Do not use 'local_action', use 'delegate_to: localhost'",
            );
        }
    }
}

// ---------------------------------------------------------------------------

pub struct IgnoreErrorsRule;

impl Rule for IgnoreErrorsRule {
    fn id(&self) -> &'static str {
        "ignore-errors"
    }

    fn description(&self) -> &'static str {
        "Use failed_when and specify error conditions instead of using ignore_errors"
    }

    fn tags(&self) -> &'static [&'static str] {
        &["unpredictability"]
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        let Some(value) = task.get("ignore_errors") else {
            return;
        };
        // A templated value counts. `ignore_errors: "{{ dr_ignore }}"`
        // resolves at run time to something this rule cannot see, and
        // the whole point is that errors get ignored unconditionally —
        // so ansible-lint reports it, with one carve-out for the
        // check-mode idiom, which is the one case where ignoring errors
        // is the documented thing to do.
        let check_mode_idiom = value
            .as_str()
            .is_some_and(|t| t == "{{ ansible_check_mode }}");
        let set = value.py_truthy() && !check_mode_idiom;
        // Ignoring errors is acceptable when the result is registered and
        // presumably inspected later.
        if set && task.get("register").is_none() {
            ctx.report(
                "ignore-errors",
                value.span,
                "Use failed_when and specify error conditions instead of using ignore_errors",
            );
        }
    }
}

// ---------------------------------------------------------------------------

pub struct PackageLatestRule;

/// ansible-lint's package managers, entry for entry.
///
/// Upstream compares them against the module name *as written*, after
/// dropping only an `ansible.builtin.`/`ansible.legacy.` prefix: a bare
/// `pacman:` matches, `community.general.pacman:` does not (verified
/// against ansible-lint). The second spelling is just as unpinned, so it
/// is reported under `--extra`.
const PACKAGE_MODULES: &[&str] = &[
    "apk",
    "apt",
    "bower",
    "bundler",
    "dnf",
    "easy_install",
    "gem",
    "homebrew",
    "jenkins_plugin",
    "npm",
    "openbsd_package",
    "openbsd_pkg",
    "package",
    "pacman",
    "pear",
    "pip",
    "pkg5",
    "pkgutil",
    "portage",
    "slackpkg",
    "sorcery",
    "swdepot",
    "win_chocolatey",
    "yarn",
    "yum",
    "zypper",
];

/// Package managers upstream's list does not know, reported under
/// `--extra`.
const EXTRA_PACKAGE_MODULES: &[&str] = &["dnf5"];

/// Arguments that make `state: latest` deliberate rather than an
/// unpinned install: an explicit version, or "only upgrade what is
/// already installed" / "only download" — upstream exempts exactly these.
const LATEST_EXEMPTING_ARGS: &[&str] = &["version", "update_only", "only_upgrade", "download_only"];

/// The package manager a task invokes, if it is one this rule covers.
fn package_manager(module: &str, extra: bool) -> Option<&str> {
    let short = module
        .strip_prefix("ansible.builtin.")
        .or_else(|| module.strip_prefix("ansible.legacy."));
    let name = match short {
        Some(short) => short,
        None if !module.contains('.') => module,
        // Another collection's FQCN, which upstream never matches.
        None if extra => module.rsplit('.').next()?,
        None => return None,
    };
    (PACKAGE_MODULES.contains(&name) || (extra && EXTRA_PACKAGE_MODULES.contains(&name)))
        .then_some(name)
}

impl Rule for PackageLatestRule {
    fn id(&self) -> &'static str {
        "package-latest"
    }

    fn description(&self) -> &'static str {
        "Package installs should not use latest"
    }

    fn profile(&self) -> Option<Profile> {
        Some(Profile::Safety)
    }

    fn tags(&self) -> &'static [&'static str] {
        &["idempotency"]
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        let Some(action) = &task.action else { return };
        if package_manager(action.module, ctx.file.extra_checks).is_none() {
            return;
        }
        if LATEST_EXEMPTING_ARGS
            .iter()
            .any(|name| action.arg(name).is_some_and(Node::py_truthy))
        {
            return;
        }
        if let Some(state) = action.arg("state") {
            if state.as_str() == Some("latest") {
                ctx.report(
                    "package-latest",
                    state.span,
                    "Package installs should not use latest; pin the version for repeatable runs",
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------

/// `latest[git]` / `latest[hg]` — checkouts must pin an explicit version.
pub struct LatestRule;

impl Rule for LatestRule {
    fn id(&self) -> &'static str {
        "latest"
    }

    fn description(&self) -> &'static str {
        "Result of the command may vary on subsequent runs"
    }

    fn profile(&self) -> Option<Profile> {
        Some(Profile::Safety)
    }

    fn tags(&self) -> &'static [&'static str] {
        &["idempotency"]
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        let Some(action) = &task.action else { return };
        let (id, param) = match action.short_module() {
            "git" => ("latest[git]", "version"),
            "hg" => ("latest[hg]", "revision"),
            _ => return,
        };
        let pinned = match action.arg(param) {
            Some(node) => !matches!(
                node.as_str(),
                Some("HEAD") | Some("latest") | Some("default")
            ),
            None => action.has_param(param),
        };
        if !pinned {
            ctx.report(
                id,
                action.key_span,
                format!("Result may vary between runs; pin `{param}` to an explicit value"),
            );
        }
    }
}

// ---------------------------------------------------------------------------

pub struct PartialBecomeRule;

impl Rule for PartialBecomeRule {
    fn id(&self) -> &'static str {
        "partial-become"
    }

    fn description(&self) -> &'static str {
        "become_user requires become to work as expected"
    }

    fn profile(&self) -> Option<Profile> {
        Some(Profile::Safety)
    }

    fn tags(&self) -> &'static [&'static str] {
        &["unpredictability"]
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        let Some((key, _)) = task.entry("become_user") else {
            return;
        };
        let has_become = task.get("become").is_some() || task.become_inherited;
        if !has_become {
            ctx.report(
                "partial-become",
                key.span,
                "become_user requires become to work as expected",
            );
        }
    }
}

// ---------------------------------------------------------------------------

pub struct NoRelativePathsRule;

impl Rule for NoRelativePathsRule {
    fn id(&self) -> &'static str {
        "no-relative-paths"
    }

    fn description(&self) -> &'static str {
        "Doing a copy or template with a relative parent path"
    }

    fn profile(&self) -> Option<Profile> {
        Some(Profile::Moderate)
    }

    fn tags(&self) -> &'static [&'static str] {
        &["idiom"]
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        let Some(action) = &task.action else { return };
        if !matches!(
            action.short_module(),
            "copy" | "template" | "win_copy" | "win_template"
        ) {
            return;
        }
        let Some(src) = action.arg("src") else { return };
        let Some(path) = src.as_str() else { return };
        if path.starts_with("../") || path.contains("/../") {
            ctx.report(
                "no-relative-paths",
                src.span,
                "Do not use parent-relative paths (`../`) in `src`; \
                 rely on role file/template search paths instead",
            );
        }
    }
}

// ---------------------------------------------------------------------------

/// Conditional keywords checked by `literal-compare` and `no-jinja-when`.
/// Every task keyword whose value is a Jinja condition.
///
/// ansible-lint inspects only `when:`. The others are conditions in
/// exactly the same sense — `failed_when: result.stdout == ""` is the
/// same mistake wherever it is written — so alint can see more here, but
/// only when asked: reporting on a key upstream never reads is reporting
/// something upstream can never agree with.
const CONDITION_KEYS: &[&str] = &["when", "changed_when", "failed_when", "until"];

fn condition_keys(extra_checks: bool) -> &'static [&'static str] {
    if extra_checks {
        CONDITION_KEYS
    } else {
        &CONDITION_KEYS[..1]
    }
}

pub struct LiteralCompareRule;

impl Rule for LiteralCompareRule {
    fn id(&self) -> &'static str {
        "literal-compare"
    }

    fn description(&self) -> &'static str {
        "Don't compare to literal True/False"
    }

    fn tags(&self) -> &'static [&'static str] {
        &["idiom"]
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        for key in condition_keys(ctx.file.extra_checks) {
            if let Some(value) = task.get(key) {
                for_each_condition(value, &mut |node, text| {
                    if compares_to_literal_bool(text) {
                        ctx.report(
                            "literal-compare",
                            node.span,
                            "Don't compare to literal True/False; \
                             use `when: var` or `when: not var`",
                        );
                    }
                });
            }
        }
    }
}

/// Apply `f` to a condition value, descending into list-form conditions.
fn for_each_condition(node: &Node, f: &mut impl FnMut(&Node, &str)) {
    match &node.value {
        Value::Str(s) => f(node, s),
        Value::Seq(items) => {
            for item in items {
                for_each_condition(item, f);
            }
        }
        _ => {}
    }
}

/// Extract the right-hand operand of every `==`/`!=` comparison in a
/// Jinja-ish condition string, whichever way it's spaced (`x == y`,
/// `x==y`, `x ==y`), and hand each to `f`. Shared by `literal-compare`
/// and `empty-string-compare`, which only differ in what operand they
/// consider suspicious.
fn each_comparison_operand(text: &str, mut f: impl FnMut(&str)) {
    let mut tokens = text.split_whitespace().peekable();
    while let Some(token) = tokens.next() {
        let (glued_operand, next_is_operand) = match token {
            "==" | "!=" => (None, true),
            t => match t.split_once("==").or_else(|| t.split_once("!=")) {
                Some((_, rest)) if !rest.is_empty() => (Some(rest), false),
                Some(_) => (None, true), // `x==` -> operand is next token
                None => continue,
            },
        };
        let operand = if next_is_operand {
            tokens.peek().copied().unwrap_or("")
        } else {
            glued_operand.unwrap_or("")
        };
        f(operand);
    }
}

fn compares_to_literal_bool(text: &str) -> bool {
    let lowered = text.to_ascii_lowercase();
    let mut found = false;
    each_comparison_operand(&lowered, |operand| {
        found |= matches!(operand, "true" | "false");
    });
    found
}

// ---------------------------------------------------------------------------

pub struct EmptyStringCompareRule;

impl Rule for EmptyStringCompareRule {
    fn id(&self) -> &'static str {
        "empty-string-compare"
    }

    fn description(&self) -> &'static str {
        "Don't compare to empty string"
    }

    /// Opt-in, as upstream has it (`tags = ["idiom", "opt-in"]`): a
    /// default ansible-lint run never reports this, so a default alint run
    /// that did was 18 findings adrift on kolla-ansible alone.
    fn profile(&self) -> Option<Profile> {
        None
    }

    fn tags(&self) -> &'static [&'static str] {
        &["idiom", "opt-in"]
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        for key in condition_keys(ctx.file.extra_checks) {
            if let Some(value) = task.get(key) {
                for_each_condition(value, &mut |node, text| {
                    if compares_to_empty_string(text) {
                        ctx.report(
                            "empty-string-compare",
                            node.span,
                            "Don't compare to an empty string; \
                             use `when: var` or `when: not var`",
                        );
                    }
                });
            }
        }
    }
}

fn compares_to_empty_string(text: &str) -> bool {
    let mut found = false;
    each_comparison_operand(text, |operand| {
        found |= operand == "\"\"" || operand == "''";
    });
    found
}

// ---------------------------------------------------------------------------

pub struct NoJinjaWhenRule;

impl Rule for NoJinjaWhenRule {
    fn id(&self) -> &'static str {
        "no-jinja-when"
    }

    fn description(&self) -> &'static str {
        "No Jinja2 in when"
    }

    fn tags(&self) -> &'static [&'static str] {
        &["deprecations"]
    }

    fn check_play(&self, play: &Play, ctx: &mut Ctx) {
        if let Some(when) = play.get("when") {
            self.check_when(when, ctx);
        }
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        if let Some(when) = task.get("when") {
            self.check_when(when, ctx);
        }
    }
}

impl NoJinjaWhenRule {
    fn check_when(&self, node: &Node, ctx: &mut Ctx) {
        for_each_condition(node, &mut |n, text| {
            if text.contains("{{") {
                ctx.report(
                    "no-jinja-when",
                    n.span,
                    "`when` is already a raw Jinja2 expression; remove the `{{ }}` markers",
                );
            }
        });
    }
}

// ---------------------------------------------------------------------------

/// `key-order[task]` / `key-order[play]` — `name` should come first, so a
/// reader scanning the file sees what each unit does before how.
pub struct KeyOrderRule;

impl Rule for KeyOrderRule {
    fn id(&self) -> &'static str {
        "key-order"
    }

    fn description(&self) -> &'static str {
        "Ensure specific order of keys in mappings"
    }

    fn tags(&self) -> &'static [&'static str] {
        &["formatting"]
    }

    fn check_play(&self, play: &Play, ctx: &mut Ctx) {
        check_name_first(play.node, "key-order[play]", "play", ctx);
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        check_name_first(task.node, "key-order[task]", "task", ctx);
    }
}

fn check_name_first(node: &Node, id: &'static str, what: &str, ctx: &mut Ctx) {
    let Some(entries) = node.as_map() else { return };
    let has_name_elsewhere = entries
        .iter()
        .skip(1)
        .any(|(k, _)| k.as_str() == Some("name"));
    if has_name_elsewhere {
        ctx.report(
            id,
            node.span,
            format!("`name` should be the first key of the {what}"),
        );
    }
}

// ---------------------------------------------------------------------------

/// `no-handler` — a task gated on a registered result's `.changed` should
/// usually be a handler notified by the task that produced the change,
/// not a manually chained `when:`.
pub struct NoHandlerRule;

impl Rule for NoHandlerRule {
    fn id(&self) -> &'static str {
        "no-handler"
    }

    fn description(&self) -> &'static str {
        "Tasks that run when changed should likely be handlers"
    }

    fn tags(&self) -> &'static [&'static str] {
        &["idiom"]
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        if task.is_handler {
            return;
        }
        let Some(when) = task.get("when") else { return };
        // A `when:` list is an implicit `and`, so anything longer than a
        // single entry gates the task on more than the change alone —
        // the same reason [`references_changed`] bails on a compound
        // condition, and the same cut ansible-lint makes.
        let condition = match &when.value {
            Value::Str(_) => when,
            Value::Seq(items) if items.len() == 1 => &items[0],
            _ => return,
        };
        let Some(text) = condition.as_str() else {
            return;
        };
        if references_changed(text) {
            ctx.report(
                "no-handler",
                condition.span,
                "Tasks that run when changed should likely be handlers; \
                 consider `notify:` plus a handler instead",
            );
        }
    }
}

/// Whether a `when:` condition tests *only* whether something changed.
///
/// A condition that also tests something else is not a handler in
/// disguise: a handler runs on notification, so moving the task would
/// silently drop the other half of the test. Hence the bail-out on
/// `and`/`or`/`not`, which is a whole-word match — `and(x)` is a call,
/// not the operator, and ansible-lint reads it the same way.
fn references_changed(text: &str) -> bool {
    if text
        .split_whitespace()
        .any(|word| matches!(word, "and" | "or" | "not"))
    {
        return false;
    }
    // Every spelling Ansible accepts for "did this change": attribute,
    // the deprecated `changed` filter, either subscript, and the test.
    const CHANGED: [&str; 5] = [
        ".changed",
        "|changed",
        "[\"changed\"]",
        "['changed']",
        "is changed",
    ];
    CHANGED.iter().any(|needle| text.contains(needle))
}

// ---------------------------------------------------------------------------

/// `run-once` — `run_once` combined with `strategy: free` is a well-known
/// Ansible gotcha: the "one host" it runs on is not deterministic under
/// the free strategy, unlike under the default linear strategy.
pub struct RunOnceRule;

impl Rule for RunOnceRule {
    fn id(&self) -> &'static str {
        "run-once"
    }

    fn description(&self) -> &'static str {
        "Using run_once may not work as expected under the free strategy"
    }

    fn profile(&self) -> Option<Profile> {
        Some(Profile::Moderate)
    }

    fn tags(&self) -> &'static [&'static str] {
        &["unpredictability"]
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        let Some((key, value)) = task.entry("run_once") else {
            return;
        };
        if value.truthy() && task.play_strategy_free {
            ctx.report(
                "run-once",
                key.span,
                "`run_once` picks a host at task time; combined with \
                 `strategy: free` that choice is not deterministic",
            );
        }
    }
}

// ---------------------------------------------------------------------------

/// `only-builtins` — restrict action modules to `ansible.builtin`. Opt-in:
/// most projects use third-party collections deliberately, so this only
/// makes sense for environments that explicitly want to restrict to it.
pub struct OnlyBuiltinsRule;

impl Rule for OnlyBuiltinsRule {
    fn id(&self) -> &'static str {
        "only-builtins"
    }

    fn description(&self) -> &'static str {
        "Use only builtin actions"
    }

    fn profile(&self) -> Option<Profile> {
        None
    }

    fn tags(&self) -> &'static [&'static str] {
        &["opt-in"]
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        let Some(action) = &task.action else { return };
        let module = action.module;
        let is_allowed = module.starts_with("ansible.builtin.")
            || module.starts_with("ansible.legacy.")
            || (!module.contains('.') && is_builtin_module(module));
        if !is_allowed {
            ctx.report(
                "only-builtins",
                action.key_span,
                format!(
                    "Only builtin actions are allowed, found `{}`",
                    action.short_module()
                ),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::rules::testutil::{has_rule, lint, lint_tasks, lint_tasks_with_extras};

    #[test]
    fn package_latest_reads_free_form_arguments() {
        let flagged = |src: &str| has_rule(&lint_tasks(src), "package-latest");
        assert!(flagged(
            "- name: T\n  ansible.builtin.pip: name=pymongo state=latest\n"
        ));
        assert!(!flagged(
            "- name: T\n  ansible.builtin.pip: name=pymongo state=present\n"
        ));
        assert!(!flagged(
            "- name: T\n  ansible.builtin.apt: name=x state=latest only_upgrade=yes\n"
        ));
    }

    #[test]
    fn local_action_is_flagged() {
        let bad = lint_tasks(
            "- name: T\n  local_action: ansible.builtin.command echo hi\n  changed_when: false\n",
        );
        assert!(has_rule(&bad, "deprecated-local-action"));
    }

    #[test]
    fn ignore_errors_without_register_is_flagged() {
        let bad = lint_tasks("- name: T\n  ansible.builtin.ping:\n  ignore_errors: true\n");
        assert!(has_rule(&bad, "ignore-errors"));
        let ok = lint_tasks(
            "- name: T\n  ansible.builtin.ping:\n  ignore_errors: true\n  register: result\n",
        );
        assert!(!has_rule(&ok, "ignore-errors"));
        let ok2 = lint_tasks("- name: T\n  ansible.builtin.ping:\n  ignore_errors: false\n");
        assert!(!has_rule(&ok2, "ignore-errors"));
    }

    #[test]
    fn state_latest_is_flagged() {
        let bad =
            lint_tasks("- name: T\n  ansible.builtin.apt:\n    name: nginx\n    state: latest\n");
        assert!(has_rule(&bad, "package-latest"));
        let ok =
            lint_tasks("- name: T\n  ansible.builtin.apt:\n    name: nginx\n    state: present\n");
        assert!(!has_rule(&ok, "package-latest"));
    }

    /// Upstream matches the module name as written: a bare `pacman:` is
    /// flagged, `community.general.pacman:` is not — so alint reports the
    /// latter only under `--extra`.
    #[test]
    fn third_party_package_managers_by_fqcn_are_extra() {
        let fqcn = "- name: T\n  community.general.pacman:\n    name: nginx\n    state: latest\n";
        assert!(!has_rule(&lint_tasks(fqcn), "package-latest"));
        assert!(has_rule(&lint_tasks_with_extras(fqcn), "package-latest"));
        let bare = "- name: T\n  pacman:\n    name: nginx\n    state: latest\n";
        assert!(has_rule(&lint_tasks(bare), "package-latest"));
    }

    /// From a real project: upgrading only what is installed is the
    /// point of `latest` there, and upstream exempts it.
    #[test]
    fn deliberate_latest_is_not_flagged() {
        for exempting in [
            "only_upgrade: true",
            "update_only: true",
            "download_only: true",
            "version: 1.2.3",
        ] {
            let src = format!(
                "- name: T\n  ansible.builtin.apt:\n    name: \"{{{{ pkgs }}}}\"\n    state: latest\n    {exempting}\n"
            );
            assert!(
                !has_rule(&lint_tasks(&src), "package-latest"),
                "{exempting}"
            );
        }
        let src = "- name: T\n  ansible.builtin.apt:\n    name: x\n    state: latest\n    only_upgrade: false\n";
        assert!(has_rule(&lint_tasks(src), "package-latest"));
    }

    #[test]
    fn unpinned_git_is_flagged() {
        let bad = lint_tasks("- name: T\n  ansible.builtin.git:\n    repo: r\n    dest: /d\n");
        assert!(has_rule(&bad, "latest[git]"));
        let ok = lint_tasks(
            "- name: T\n  ansible.builtin.git:\n    repo: r\n    dest: /d\n    version: v1.2.3\n",
        );
        assert!(!has_rule(&ok, "latest[git]"));
    }

    #[test]
    fn unpinned_hg_is_flagged() {
        // `hg` is a community.general module, unlike `git`.
        let bad = lint_tasks("- name: T\n  community.general.hg:\n    repo: r\n    dest: /d\n");
        assert!(has_rule(&bad, "latest[hg]"));
        let ok = lint_tasks(
            "- name: T\n  community.general.hg:\n    repo: r\n    dest: /d\n    revision: abc123\n",
        );
        assert!(!has_rule(&ok, "latest[hg]"));
    }

    #[test]
    fn become_user_without_become_is_flagged() {
        let bad = lint_tasks("- name: T\n  ansible.builtin.ping:\n  become_user: postgres\n");
        assert!(has_rule(&bad, "partial-become"));
        let ok = lint(
            "site.yml",
            "- hosts: all\n  become: true\n  tasks:\n    - name: T\n      ansible.builtin.ping:\n      become_user: postgres\n",
        );
        assert!(!has_rule(&ok, "partial-become"));
    }

    #[test]
    fn relative_parent_src_is_flagged() {
        let bad = lint_tasks(
            "- name: T\n  ansible.builtin.copy:\n    src: ../../files/x\n    dest: /x\n    mode: '0644'\n",
        );
        assert!(has_rule(&bad, "no-relative-paths"));
    }

    #[test]
    fn literal_bool_compare_is_flagged() {
        let bad = lint_tasks("- name: T\n  ansible.builtin.ping:\n  when: enabled == True\n");
        assert!(has_rule(&bad, "literal-compare"));
        let bad2 = lint_tasks("- name: T\n  ansible.builtin.ping:\n  when: enabled==false\n");
        assert!(has_rule(&bad2, "literal-compare"));
        let ok = lint_tasks("- name: T\n  ansible.builtin.ping:\n  when: enabled\n");
        assert!(!has_rule(&ok, "literal-compare"));
        let ok2 = lint_tasks("- name: T\n  ansible.builtin.ping:\n  when: x == 'true-ish'\n");
        assert!(!has_rule(&ok2, "literal-compare"));
    }

    #[test]
    fn jinja_in_when_is_flagged() {
        let bad = lint_tasks("- name: T\n  ansible.builtin.ping:\n  when: '{{ enabled }}'\n");
        assert!(has_rule(&bad, "no-jinja-when"));
        let ok = lint_tasks("- name: T\n  ansible.builtin.ping:\n  when: enabled\n");
        assert!(!has_rule(&ok, "no-jinja-when"));
    }

    #[test]
    fn name_not_first_is_flagged() {
        let bad = lint_tasks("- ansible.builtin.ping:\n  name: T\n");
        assert!(has_rule(&bad, "key-order[task]"));
        let ok = lint_tasks("- name: T\n  ansible.builtin.ping:\n");
        assert!(!has_rule(&ok, "key-order[task]"));
    }

    #[test]
    fn empty_string_compare_is_flagged() {
        let bad = lint_tasks("- name: T\n  ansible.builtin.ping:\n  when: myvar == \"\"\n");
        assert!(has_rule(&bad, "empty-string-compare"));
        let bad2 = lint_tasks("- name: T\n  ansible.builtin.ping:\n  when: myvar != ''\n");
        assert!(has_rule(&bad2, "empty-string-compare"));
        let ok = lint_tasks("- name: T\n  ansible.builtin.ping:\n  when: myvar == 'x'\n");
        assert!(!has_rule(&ok, "empty-string-compare"));
    }

    #[test]
    fn no_handler_flags_when_changed_outside_handlers() {
        let bad = lint_tasks(
            "- name: T\n  ansible.builtin.command: restart-thing\n  when: config_result.changed\n  changed_when: false\n",
        );
        assert!(has_rule(&bad, "no-handler"));

        // The same condition inside an actual handlers file is fine.
        let ok = crate::rules::testutil::lint(
            "roles/test/handlers/main.yml",
            "- name: T\n  ansible.builtin.command: restart-thing\n  when: config_result.changed\n  changed_when: false\n",
        );
        assert!(!has_rule(&ok, "no-handler"));
    }

    /// Every spelling and every escape hatch, checked case by case
    /// against ansible-lint's `_changed_in_when`.
    #[test]
    fn no_handler_matches_upstreams_notion_of_a_change_test() {
        let fires = |when: &str| {
            let src = format!(
                "- name: T\n  ansible.builtin.command: restart-thing\n  when: {when}\n  changed_when: false\n"
            );
            has_rule(&lint_tasks(&src), "no-handler")
        };

        // The five spellings Ansible accepts.
        assert!(fires("result.changed"));
        assert!(fires("result is changed"));
        assert!(fires("result|changed"));
        assert!(fires("result['changed']"));
        assert!(fires("result[\"changed\"]"));
        assert!(fires("result.changed | bool"));

        // A compound condition tests more than the change, so a handler
        // would not preserve what it means.
        assert!(!fires("result.changed and other"));
        assert!(!fires("result.changed or other"));
        assert!(!fires("not result.changed"));
        // ...but only as a whole word: `and(x)` is a call, not the operator.
        assert!(fires("result.changed and(other)"));

        assert!(!fires("other_thing"));
    }

    /// A `when:` list is an implicit `and`: one entry is the condition,
    /// more than one is a compound the rule stays out of.
    #[test]
    fn no_handler_reads_a_when_list_the_way_ansible_does() {
        let listed = |entries: &str| {
            let src = format!(
                "- name: T\n  ansible.builtin.command: restart-thing\n  when:\n{entries}  changed_when: false\n"
            );
            has_rule(&lint_tasks(&src), "no-handler")
        };
        assert!(listed("    - result.changed\n"));
        assert!(!listed("    - result.changed\n    - other\n"));
        assert!(!listed("    - other\n    - result.changed\n"));
    }

    #[test]
    fn run_once_with_free_strategy_is_flagged() {
        let bad = lint(
            "site.yml",
            "- hosts: all\n  strategy: free\n  tasks:\n    - name: T\n      ansible.builtin.ping:\n      run_once: true\n",
        );
        assert!(has_rule(&bad, "run-once"));

        let ok = lint(
            "site.yml",
            "- hosts: all\n  tasks:\n    - name: T\n      ansible.builtin.ping:\n      run_once: true\n",
        );
        assert!(!has_rule(&ok, "run-once"));
    }

    #[test]
    fn only_builtins_is_opt_in_and_flags_third_party_actions() {
        use crate::config::Config;
        use crate::rules::REGISTRY;
        use crate::runner::lint_source;

        let config = Config {
            enable_list: vec!["only-builtins".into()],
            ..Config::default()
        };
        let src = "- name: T\n  community.general.something:\n";
        let out = lint_source("roles/test/tasks/main.yml", src, &config, REGISTRY);
        assert!(out.iter().any(|v| v.rule == "only-builtins"));

        let ok_src = "- name: T\n  ansible.builtin.ping:\n";
        let ok = lint_source("roles/test/tasks/main.yml", ok_src, &config, REGISTRY);
        assert!(!ok.iter().any(|v| v.rule == "only-builtins"));

        // active_rules() is what main.rs actually uses to filter by
        // profile/enable_list; confirm the rule is excluded there without
        // an explicit enable.
        use crate::rules::active_rules;
        let rules = active_rules(None, false, |_, _| false);
        assert!(!rules.iter().any(|r| r.id() == "only-builtins"));
    }
}
