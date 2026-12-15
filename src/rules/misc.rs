//! Small single-purpose rules that need no shared helpers:
//! `deprecated-local-action`, `ignore-errors`, `package-latest`, `latest`,
//! `partial-become`, `no-relative-paths`, `literal-compare`,
//! `empty-string-compare`, `no-jinja-when`, `key-order`, `no-handler`,
//! `run-once`, `only-builtins`.

use crate::ansible::keywords::is_builtin_module;
use crate::ansible::{FileKind, Play, Task};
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
        // `download_only` joined the exemptions in 25.x.
        let exempting: &[&str] = if ctx.file.upstream < crate::upstream::Upstream::V25 {
            &LATEST_EXEMPTING_ARGS[..3]
        } else {
            LATEST_EXEMPTING_ARGS
        };
        if exempting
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
        // Upstream's test: no revision, or the one that means "whatever
        // is newest" — `HEAD` for git, `default` for Mercurial (whose
        // `revision` is also spelled `version`).
        let (id, param, value) = match action.short_module() {
            "git" => ("latest[git]", "version", action.arg("version")),
            "hg" => (
                "latest[hg]",
                "revision",
                action.arg("revision").or_else(|| action.arg("version")),
            ),
            _ => return,
        };
        let floating = if id == "latest[git]" {
            "HEAD"
        } else {
            "default"
        };
        let pinned = value.is_some_and(|node| node.as_str() != Some(floating));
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

/// `partial-become[task]` / `partial-become[play]` — `become_user`
/// without `become` *at the same level*.
///
/// Ansible would inherit `become: true` from an enclosing play or block,
/// and alint once looked for it there. Upstream deliberately does not:
/// the rule asks for both keys side by side, so a task keeps working
/// when it is moved, included from elsewhere, or its play loses its
/// `become`. alint asks the same.
pub struct PartialBecomeRule;

impl Rule for PartialBecomeRule {
    fn id(&self) -> &'static str {
        "partial-become"
    }

    fn description(&self) -> &'static str {
        "become_user should have a corresponding become at the same level as itself"
    }

    fn profile(&self) -> Option<Profile> {
        Some(Profile::Basic)
    }

    fn tags(&self) -> &'static [&'static str] {
        &["unpredictability"]
    }

    fn check_play(&self, play: &Play, ctx: &mut Ctx) {
        check_partial_become(play.node, "partial-become[play]", ctx);
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        check_partial_become(task.node, "partial-become[task]", ctx);
    }
}

fn check_partial_become(node: &Node, id: &'static str, ctx: &mut Ctx) {
    let Some((key, _)) = node.entry("become_user") else {
        return;
    };
    if !node.has("become") {
        ctx.report(
            id,
            key.span,
            "`become_user` should have a corresponding `become` at the same level",
        );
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
        // The directory Ansible already searches for each module's `src`:
        // reaching into it through `../` is what the rule is about, as
        // upstream has it. Any other `../` (a file outside the role, say)
        // is left alone.
        let folder = match action.short_module() {
            "copy" | "win_copy" => "files",
            "template" => "templates",
            "win_template" => "win_templates",
            _ => return,
        };
        let Some(src) = action.arg("src") else { return };
        let Some(path) = src.as_str() else { return };
        if path.contains(&format!("../{folder}")) {
            ctx.report(
                "no-relative-paths",
                src.span,
                format!(
                    "`src` reaches into `{folder}/` through `../`; \
                     Ansible looks there already, so name the file alone"
                ),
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
        // A `roles:` entry's `when` is a condition like any other.
        for role in play.get("roles").and_then(Node::as_seq).unwrap_or(&[]) {
            if let Some(when) = role.get("when") {
                self.check_when(when, ctx);
            }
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
            if text.contains("{{") && text.contains("}}") {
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

/// `key-order[task]` / `key-order[play]` — `name` comes first, so a
/// reader scanning the file sees what each unit does before how; and a
/// block's `block`/`rescue`/`always` come last, in that order, so the
/// keywords that govern a block (`when`, `become`, ...) are read before
/// the tasks they govern rather than after a screenful of them.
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
        check_key_order(play.node, "key-order[play]", "play", ctx);
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        check_key_order(task.node, "key-order[task]", "task", ctx);
    }
}

/// Where a key belongs, upstream's `SORTER_TASKS`: `name`, then
/// everything else in its written order, then `block`, `rescue`,
/// `always`.
fn key_rank(key: &str) -> u8 {
    match key {
        "name" => 0,
        "block" => 2,
        "rescue" => 3,
        "always" => 4,
        _ => 1,
    }
}

fn check_key_order(node: &Node, id: &'static str, what: &str, ctx: &mut Ctx) {
    let Some(entries) = node.as_map() else { return };
    // Upstream leaves out keys starting with `_`, its own annotations.
    let keys: Vec<(&str, &Node)> = entries
        .iter()
        .filter_map(|(k, _)| k.as_str().map(|name| (name, k)))
        .filter(|(name, _)| !name.starts_with('_'))
        .collect();
    let mut sorted = keys.clone();
    sorted.sort_by_key(|(name, _)| key_rank(name));
    let Some(first_misplaced) = keys
        .iter()
        .zip(&sorted)
        .find(|(written, wanted)| written.0 != wanted.0)
        .map(|(written, _)| written.1)
    else {
        return;
    };
    let order: Vec<&str> = sorted.iter().map(|(name, _)| *name).collect();
    ctx.report(
        id,
        first_misplaced.span,
        format!(
            "You can improve the {what} key order to: {}",
            order.join(", ")
        ),
    );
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

/// `run-once` — `run_once` and the `free` strategy do not mix: under
/// `free` the "one host" a `run_once` task picks is not deterministic.
///
/// Upstream's two variants, as it defines them: `run-once[play]` for a
/// play that sets `strategy: free`, and `run-once[task]` for any task in
/// a playbook that sets `run_once` — whatever its play's strategy, since
/// the strategy can just as well come from `ansible.cfg` or the command
/// line.
pub struct RunOnceRule;

impl Rule for RunOnceRule {
    fn id(&self) -> &'static str {
        "run-once"
    }

    fn description(&self) -> &'static str {
        "Run once should use strategy other than free"
    }

    fn tags(&self) -> &'static [&'static str] {
        &["idiom"]
    }

    fn check_play(&self, play: &Play, ctx: &mut Ctx) {
        if let Some((key, value)) = play.node.entry("strategy") {
            if value.as_str() == Some("free") {
                ctx.report("run-once[play]", key.span, "Play uses strategy: free");
            }
        }
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        if ctx.file.kind != FileKind::Playbook {
            return;
        }
        let Some((key, value)) = task.entry("run_once") else {
            return;
        };
        if value.py_truthy() {
            ctx.report(
                "run-once[task]",
                key.span,
                "Using run_once may behave differently if strategy is set to free",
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

    /// Upstream's test: git floats on `HEAD` (or no `version`), Mercurial
    /// on `default` (or no `revision`, also spelled `version`).
    #[test]
    fn latest_follows_upstream() {
        let git = |extra: &str| {
            has_rule(
                &lint_tasks(&format!(
                    "- name: T\n  ansible.builtin.git:\n    repo: r\n    dest: /d\n{extra}"
                )),
                "latest[git]",
            )
        };
        assert!(git(""));
        assert!(git("    version: HEAD\n"));
        assert!(!git("    version: v1.2\n"));
        let hg = |extra: &str| {
            has_rule(
                &lint_tasks(&format!(
                    "- name: T\n  community.general.hg:\n    repo: r\n    dest: /d\n{extra}"
                )),
                "latest[hg]",
            )
        };
        assert!(hg(""));
        assert!(hg("    revision: default\n"));
        assert!(!hg("    version: abc123\n"));
    }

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

    /// Both keys at the same level, as upstream asks — an enclosing
    /// play's `become` does not count.
    #[test]
    fn become_user_without_become_is_flagged() {
        let bad = lint_tasks("- name: T\n  ansible.builtin.ping:\n  become_user: postgres\n");
        assert!(has_rule(&bad, "partial-become[task]"));
        let inherited = lint(
            "site.yml",
            "- hosts: all\n  become: true\n  tasks:\n    - name: T\n      ansible.builtin.ping:\n      become_user: postgres\n",
        );
        assert!(has_rule(&inherited, "partial-become[task]"));
        let ok = lint_tasks(
            "- name: T\n  ansible.builtin.ping:\n  become: true\n  become_user: postgres\n",
        );
        assert!(!ok.iter().any(|(id, _)| id.starts_with("partial-become")));
        let play = lint(
            "site.yml",
            "- name: P\n  hosts: all\n  become_user: postgres\n  tasks: []\n",
        );
        assert!(has_rule(&play, "partial-become[play]"));
    }

    #[test]
    fn relative_parent_src_is_flagged() {
        let flagged = |module: &str, src: &str| {
            has_rule(
                &lint_tasks(&format!(
                    "- name: T\n  {module}:\n    src: {src}\n    dest: /x\n    mode: '0644'\n"
                )),
                "no-relative-paths",
            )
        };
        assert!(flagged("ansible.builtin.copy", "../../files/x"));
        assert!(flagged("ansible.builtin.template", "../templates/x.j2"));
        // Only a way back into the folder Ansible searches anyway, as
        // upstream has it: a file outside the role is somewhere else.
        assert!(!flagged(
            "ansible.builtin.copy",
            "{{ role_path }}/../../../utils/x"
        ));
        assert!(!flagged("ansible.builtin.copy", "../templates/x"));
        assert!(!flagged("ansible.builtin.template", "../files/x.j2"));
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
    fn jinja_in_a_roles_entry_when_is_flagged() {
        let src = "- name: P\n  hosts: all\n  roles:\n    - role: r\n      when: \"{{ x }}\"\n    - role: s\n      when:\n        - \"{{ y }}\"\n";
        let count = lint("site.yml", src)
            .iter()
            .filter(|(id, _)| id == "no-jinja-when")
            .count();
        assert_eq!(count, 2);
    }

    #[test]
    fn jinja_in_when_is_flagged() {
        let bad = lint_tasks("- name: T\n  ansible.builtin.ping:\n  when: '{{ enabled }}'\n");
        assert!(has_rule(&bad, "no-jinja-when"));
        let ok = lint_tasks("- name: T\n  ansible.builtin.ping:\n  when: enabled\n");
        assert!(!has_rule(&ok, "no-jinja-when"));
    }

    /// A block's own keywords come before its tasks: `when` after
    /// `block` is out of order, as is `rescue` before `block`.
    #[test]
    fn block_sections_come_last() {
        let flagged = |src: &str| has_rule(&lint_tasks(src), "key-order[task]");
        assert!(flagged(
            "- name: B\n  block:\n    - name: T\n      ansible.builtin.ping:\n  when: x\n"
        ));
        assert!(!flagged(
            "- name: B\n  when: x\n  block:\n    - name: T\n      ansible.builtin.ping:\n"
        ));
        assert!(flagged("- name: B\n  rescue: []\n  block: []\n"));
        assert!(!flagged(
            "- name: B\n  block: []\n  rescue: []\n  always: []\n"
        ));
        // A play is held to the same order.
        let play = "- hosts: all\n  name: P\n  tasks: []\n";
        assert!(has_rule(&lint("site.yml", play), "key-order[play]"));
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
    fn run_once_follows_upstream() {
        let free = lint(
            "site.yml",
            "- name: P\n  hosts: all\n  strategy: free\n  tasks:\n    - name: T\n      ansible.builtin.ping:\n      run_once: true\n",
        );
        assert!(has_rule(&free, "run-once[play]"));
        assert!(has_rule(&free, "run-once[task]"));
        // Any `run_once` in a playbook: the strategy may come from elsewhere.
        let linear = lint(
            "site.yml",
            "- name: P\n  hosts: all\n  tasks:\n    - name: T\n      ansible.builtin.ping:\n      run_once: true\n",
        );
        assert!(has_rule(&linear, "run-once[task]"));
        assert!(!has_rule(&linear, "run-once[play]"));
        // Not in a tasks file, as upstream only looks at playbooks.
        let tasks = lint_tasks("- name: T\n  ansible.builtin.ping:\n  run_once: true\n");
        assert!(!tasks.iter().any(|(id, _)| id.starts_with("run-once")));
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
