//! Rules around `command`/`shell`/`script`/`raw` usage.
//!
//! All of these share the same task anatomy, so they live together:
//! `no-free-form`, `command-instead-of-shell`, `command-instead-of-module`,
//! `inline-env-var`, `no-changed-when`, `risky-shell-pipe`.

use crate::ansible::Task;
use crate::config::Profile;
use crate::rules::{Ctx, Rule};

/// Modules whose free-form argument is a command line.
fn is_command_like(short: &str) -> bool {
    matches!(short, "command" | "shell" | "raw" | "script")
}

/// Characters whose presence in a command line means shell processing is
/// genuinely required (pipes, redirection, globbing, substitution, ...).
fn needs_shell(text: &str) -> bool {
    text.bytes().any(|b| {
        matches!(
            b,
            b'|' | b';' | b'&' | b'<' | b'>' | b'`' | b'$' | b'*' | b'?'
        )
    })
}

/// Leading `VAR=value` environment assignments in a command line.
fn leading_env_assignment(text: &str) -> Option<&str> {
    let first = text.split_whitespace().next()?;
    let eq = first.find('=')?;
    let name = &first[..eq];
    let valid = !name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    valid.then_some(first)
}

/// First word of the command with env assignments and any path prefix
/// stripped: `FOO=1 /usr/bin/curl -s x` -> `curl`.
fn first_program(text: &str) -> Option<&str> {
    text.split_whitespace()
        .find(|token| leading_env_assignment(token).is_none())
        .map(|token| token.rsplit('/').next().unwrap_or(token))
}

// ---------------------------------------------------------------------------

/// `no-free-form` — prefer the explicit dict syntax for module arguments.
pub struct NoFreeFormRule;

/// Modules for which free-form invocation is idiomatic and allowed
/// (flagged only when they smuggle `key=value` module params inline).
const FREE_FORM_OK: &[&str] = &[
    "command",
    "shell",
    "script",
    "raw",
    "meta",
    "import_tasks",
    "include_tasks",
    "win_command",
    "win_shell",
];

/// Module parameters that people embed as `key=value` in free-form
/// command strings; restricting the check to these avoids false positives
/// on commands that legitimately contain `=` (e.g. `dd if=... of=...`).
const INLINE_PARAM_KEYS: &[&str] = &[
    "argv",
    "chdir",
    "cmd",
    "creates",
    "executable",
    "file",
    "removes",
    "stdin",
    "stdin_add_newline",
    "strip_empty_ends",
    "warn",
];

impl Rule for NoFreeFormRule {
    fn id(&self) -> &'static str {
        "no-free-form"
    }

    fn description(&self) -> &'static str {
        "Rule for detecting discouraged free-form syntax for action modules"
    }

    fn profile(&self) -> Option<Profile> {
        Some(Profile::Moderate)
    }

    fn tags(&self) -> &'static [&'static str] {
        &["syntax", "risk"]
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        let Some(action) = &task.action else { return };
        let Some(free_form) = action.free_form else {
            return;
        };
        let short = action.short_module();

        if FREE_FORM_OK.contains(&short) {
            let embedded = free_form.split_whitespace().any(|token| {
                token
                    .split_once('=')
                    .is_some_and(|(key, _)| INLINE_PARAM_KEYS.contains(&key))
            });
            if embedded {
                ctx.report(
                    "no-free-form",
                    action.key_span,
                    format!(
                        "Avoid embedding `key=value` module parameters in the free-form \
                         command for `{short}`; use `args:` instead"
                    ),
                );
            }
        } else {
            ctx.report(
                "no-free-form",
                action.key_span,
                format!("Avoid using free-form syntax when calling `{short}`"),
            );
        }
    }
}

// ---------------------------------------------------------------------------

/// `command-instead-of-shell` — use `command` unless shell features are used.
pub struct CommandInsteadOfShellRule;

impl Rule for CommandInsteadOfShellRule {
    fn id(&self) -> &'static str {
        "command-instead-of-shell"
    }

    fn description(&self) -> &'static str {
        "Use shell only when shell functionality is required"
    }

    fn profile(&self) -> Option<Profile> {
        Some(Profile::Basic)
    }

    fn tags(&self) -> &'static [&'static str] {
        &["command-shell", "idiom"]
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        let Some(action) = &task.action else { return };
        if action.short_module() != "shell" {
            return;
        }
        // An explicit interpreter is a deliberate choice for shell.
        if action.arg("executable").is_some() {
            return;
        }
        let Some(text) = action.command_text() else {
            return;
        };
        if !needs_shell(text) {
            ctx.report(
                "command-instead-of-shell",
                action.key_span,
                "Use shell only when shell functionality is required",
            );
        }
    }
}

// ---------------------------------------------------------------------------

/// `command-instead-of-module` — a dedicated module exists for this command.
pub struct CommandInsteadOfModuleRule;

/// Command basename -> module suggestion.
///
/// This mirrors ansible-lint's table entry for entry, deliberately — it
/// is the whole compatibility surface of this rule, and a linter that
/// flags a command the reference implementation does not is a linter
/// whose output cannot be diffed against it. That cuts both ways: the
/// obvious additions (`apt`, `dnf`, `pip`, `firewall-cmd`, ...) are
/// absent because upstream does not have them, and `letsencrypt` and
/// `mktemp` are present because upstream does.
const COMMAND_TO_MODULE: &[(&str, &str)] = &[
    ("apt-get", "ansible.builtin.apt"),
    ("chkconfig", "ansible.builtin.service"),
    ("curl", "ansible.builtin.get_url or ansible.builtin.uri"),
    ("git", "ansible.builtin.git"),
    ("hg", "community.general.hg"),
    ("letsencrypt", "community.crypto.acme_certificate"),
    ("mktemp", "ansible.builtin.tempfile"),
    ("mount", "ansible.posix.mount"),
    ("patch", "ansible.posix.patch"),
    ("rpm", "ansible.builtin.yum or ansible.builtin.rpm_key"),
    ("rsync", "ansible.posix.synchronize"),
    (
        "sed",
        "ansible.builtin.template, ansible.builtin.replace or ansible.builtin.lineinfile",
    ),
    ("service", "ansible.builtin.service"),
    ("supervisorctl", "community.general.supervisorctl"),
    ("svn", "ansible.builtin.subversion"),
    ("systemctl", "ansible.builtin.systemd_service"),
    ("tar", "ansible.builtin.unarchive"),
    ("unzip", "ansible.builtin.unarchive"),
    ("wget", "ansible.builtin.get_url or ansible.builtin.uri"),
    ("yum", "ansible.builtin.yum"),
];

/// Subcommands that only query state, which no module replaces; flagging
/// them would be pure noise (`git log`, `systemctl status`, ...).
///
/// Upstream's list, again entry for entry. It only ever inspects the
/// *second* word, so `yum clean all` is exempt via `clean` alone.
const READ_ONLY_SUBCOMMANDS: &[(&str, &[&str])] = &[
    ("git", &["branch", "clean", "lfs", "log", "rev-parse"]),
    (
        "systemctl",
        &[
            "--version",
            "get-default",
            "kill",
            "reset-failed",
            "set-default",
            "set-environment",
            "set-property",
            "show-environment",
            "status",
            "unset-environment",
        ],
    ),
    ("yum", &["clean", "history", "info"]),
    ("rpm", &["--nodeps"]),
];

impl Rule for CommandInsteadOfModuleRule {
    fn id(&self) -> &'static str {
        "command-instead-of-module"
    }

    fn description(&self) -> &'static str {
        "Using command rather than an available module"
    }

    fn profile(&self) -> Option<Profile> {
        Some(Profile::Basic)
    }

    fn tags(&self) -> &'static [&'static str] {
        &["command-shell", "idiom"]
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        let Some(action) = &task.action else { return };
        if !matches!(action.short_module(), "command" | "shell") {
            return;
        }
        let Some(text) = action.command_text() else {
            return;
        };
        let Some(program) = first_program(text) else {
            return;
        };
        let Some((_, suggestion)) = COMMAND_TO_MODULE.iter().find(|(cmd, _)| *cmd == program)
        else {
            return;
        };
        // Skip read-only subcommands.
        let mut words = text.split_whitespace().skip_while(|t| {
            leading_env_assignment(t).is_some() || t.rsplit('/').next() != Some(program)
        });
        words.next(); // the program itself
        if let Some(sub) = words.next() {
            let read_only = READ_ONLY_SUBCOMMANDS
                .iter()
                .find(|(cmd, _)| *cmd == program)
                .is_some_and(|(_, subs)| subs.contains(&sub));
            if read_only {
                return;
            }
        }
        ctx.report(
            "command-instead-of-module",
            action.key_span,
            format!("Consider using the {suggestion} module rather than running '{program}'"),
        );
    }
}

// ---------------------------------------------------------------------------

/// `inline-env-var` — `command: FOO=bar prog` silently ignores the intent.
pub struct InlineEnvVarRule;

impl Rule for InlineEnvVarRule {
    fn id(&self) -> &'static str {
        "inline-env-var"
    }

    fn description(&self) -> &'static str {
        "Command module does not accept setting environment variables inline"
    }

    fn profile(&self) -> Option<Profile> {
        Some(Profile::Basic)
    }

    fn tags(&self) -> &'static [&'static str] {
        &["command-shell", "idiom"]
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        let Some(action) = &task.action else { return };
        if action.short_module() != "command" {
            return;
        }
        let Some(text) = action.command_text() else {
            return;
        };
        if leading_env_assignment(text).is_some() {
            ctx.report(
                "inline-env-var",
                action.key_span,
                "Use the `environment:` keyword instead of setting variables inline in `command`",
            );
        }
    }
}

// ---------------------------------------------------------------------------

/// `no-changed-when` — command tasks must declare what "changed" means.
pub struct NoChangedWhenRule;

impl Rule for NoChangedWhenRule {
    fn id(&self) -> &'static str {
        "no-changed-when"
    }

    fn description(&self) -> &'static str {
        "Commands should not change things if nothing needs doing"
    }

    fn profile(&self) -> Option<Profile> {
        Some(Profile::Shared)
    }

    fn tags(&self) -> &'static [&'static str] {
        &["command-shell", "idempotency"]
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        // Handlers only run when notified, which is a change by definition.
        if task.is_handler {
            return;
        }
        let Some(action) = &task.action else { return };
        if !is_command_like(action.short_module()) {
            return;
        }
        if task.get("changed_when").is_some() {
            return;
        }
        // `creates`/`removes` already make the task idempotent.
        if action.has_param("creates") || action.has_param("removes") {
            return;
        }
        ctx.report(
            "no-changed-when",
            action.key_span,
            "Commands should not change things if nothing needs doing; \
             declare `changed_when` (or `creates`/`removes`)",
        );
    }
}

// ---------------------------------------------------------------------------

/// `risky-shell-pipe` — pipes hide failures unless pipefail is set.
pub struct RiskyShellPipeRule;

impl Rule for RiskyShellPipeRule {
    fn id(&self) -> &'static str {
        "risky-shell-pipe"
    }

    fn description(&self) -> &'static str {
        "Shells that use pipes should set the pipefail option"
    }

    fn profile(&self) -> Option<Profile> {
        Some(Profile::Safety)
    }

    fn tags(&self) -> &'static [&'static str] {
        &["command-shell", "risk"]
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        let Some(action) = &task.action else { return };
        if action.short_module() != "shell" {
            return;
        }
        let Some(text) = action.command_text() else {
            return;
        };
        if contains_single_pipe(text) && !has_pipefail_option(text) {
            ctx.report(
                "risky-shell-pipe",
                action.key_span,
                "Shells that use pipes should set the pipefail option \
                 (e.g. `set -o pipefail` first)",
            );
        }
    }
}

/// True when the text contains a `|` that is a shell pipe rather than
/// half of a logical `||` or a Jinja filter pipe. A `|` inside `{{ }}` is
/// Jinja filter syntax (e.g. `{{ x | join(',') }}`); it is resolved away
/// by templating before the shell ever sees the command, so it carries
/// none of the "silent pipeline failure" risk this rule is about.
fn contains_single_pipe(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut in_expr = false;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'{' && bytes.get(i + 1) == Some(&b'{') {
            in_expr = true;
            i += 2;
            continue;
        }
        if bytes[i] == b'}' && bytes.get(i + 1) == Some(&b'}') {
            in_expr = false;
            i += 2;
            continue;
        }
        if bytes[i] == b'|' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'|' {
                i += 2;
                continue;
            }
            if !in_expr {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// True when some line actually sets the pipefail shell option, mirroring
/// ansible-lint's own detection (`set.*[+-][A-Za-z]*o\s*pipefail` per
/// line): a `set` statement containing a `-`/`+` flag group that ends in
/// `o` immediately before the word `pipefail`. A bare substring match on
/// "pipefail" is not enough — scripts that write `set -e pipefail` (a
/// common typo for `set -eo pipefail`) do not actually enable it, and
/// both linters should still flag the unprotected pipe.
fn has_pipefail_option(text: &str) -> bool {
    text.lines()
        .any(|line| line.trim_start().starts_with("set") && line_sets_pipefail(line))
}

fn line_sets_pipefail(line: &str) -> bool {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'+' || bytes[i] == b'-' {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_alphabetic() {
                j += 1;
            }
            if j > i + 1 && bytes[j - 1] == b'o' {
                let mut k = j;
                while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                    k += 1;
                }
                if line[k..].starts_with("pipefail") {
                    return true;
                }
            }
        }
        i += 1;
    }
    false
}

#[cfg(test)]
mod tests {
    use crate::rules::testutil::{has_rule, lint_tasks};

    #[test]
    fn shell_without_shell_features_is_flagged() {
        let bad = lint_tasks("- name: T\n  ansible.builtin.shell: echo hi\n");
        assert!(has_rule(&bad, "command-instead-of-shell"));
        let ok = lint_tasks("- name: T\n  ansible.builtin.shell: echo hi | wc -l\n");
        assert!(!has_rule(&ok, "command-instead-of-shell"));
    }

    #[test]
    fn known_command_suggests_module() {
        let bad =
            lint_tasks("- name: T\n  ansible.builtin.command: /usr/bin/curl -o /tmp/x http://e\n");
        assert!(has_rule(&bad, "command-instead-of-module"));
        // Read-only subcommands stay quiet.
        let ok =
            lint_tasks("- name: T\n  ansible.builtin.command: git log -1\n  changed_when: false\n");
        assert!(!has_rule(&ok, "command-instead-of-module"));
    }

    /// The table is ansible-lint's, not a superset of it — verified
    /// against the real thing, which reports `git status` and `mktemp`
    /// here and stays silent on the other three.
    #[test]
    fn the_command_table_tracks_upstream_exactly() {
        let flagged = |cmd: &str| {
            let src =
                format!("- name: T\n  ansible.builtin.command: {cmd}\n  changed_when: false\n");
            has_rule(&lint_tasks(&src), "command-instead-of-module")
        };
        // `status` is not among upstream's git exemptions; `log` is.
        assert!(flagged("git status"));
        assert!(flagged("mktemp -d"));
        assert!(!flagged("git log -1"));
        // Commands upstream's table simply does not carry.
        assert!(!flagged("iptables -A INPUT -p tcp -j ACCEPT"));
        assert!(!flagged("apt install -y htop"));
        assert!(!flagged("firewall-cmd --reload"));
        // ...and the exemptions upstream does carry.
        assert!(!flagged("yum clean all"));
        assert!(flagged("yum install -y htop"));
    }

    #[test]
    fn inline_env_var_detected() {
        let bad = lint_tasks("- name: T\n  ansible.builtin.command: FOO=bar run-thing\n");
        assert!(has_rule(&bad, "inline-env-var"));
        let ok = lint_tasks("- name: T\n  ansible.builtin.command: run-thing --opt=x\n");
        assert!(!has_rule(&ok, "inline-env-var"));
    }

    #[test]
    fn changed_when_or_creates_silences_no_changed_when() {
        let bad = lint_tasks("- name: T\n  ansible.builtin.command: make install\n");
        assert!(has_rule(&bad, "no-changed-when"));
        let ok1 = lint_tasks(
            "- name: T\n  ansible.builtin.command: make install\n  changed_when: false\n",
        );
        assert!(!has_rule(&ok1, "no-changed-when"));
        let ok2 = lint_tasks(
            "- name: T\n  ansible.builtin.command:\n    cmd: make install\n    creates: /usr/bin/thing\n",
        );
        assert!(!has_rule(&ok2, "no-changed-when"));
    }

    #[test]
    fn handlers_are_exempt_from_no_changed_when() {
        let results = crate::rules::testutil::lint(
            "roles/test/handlers/main.yml",
            "- name: Reload thing\n  ansible.builtin.command: reload-thing\n",
        );
        assert!(!has_rule(&results, "no-changed-when"));
    }

    #[test]
    fn pipe_without_pipefail_is_flagged() {
        let bad = lint_tasks(
            "- name: T\n  ansible.builtin.shell: cat x | grep y\n  changed_when: false\n",
        );
        assert!(has_rule(&bad, "risky-shell-pipe"));
        let ok = lint_tasks(
            "- name: T\n  ansible.builtin.shell: set -o pipefail && cat x | grep y\n  changed_when: false\n",
        );
        assert!(!has_rule(&ok, "risky-shell-pipe"));
        // `||` is not a pipe.
        let ok2 = lint_tasks(
            "- name: T\n  ansible.builtin.shell: run-thing || true\n  changed_when: false\n",
        );
        assert!(!has_rule(&ok2, "risky-shell-pipe"));
    }

    #[test]
    fn pipefail_typo_does_not_exempt_the_pipe() {
        // `set -e pipefail` is a common typo for `set -eo pipefail`: it
        // does not actually enable the shell option (bash treats
        // "pipefail" as a bare positional parameter), so the pipe is
        // still unprotected. A bare substring match on "pipefail" would
        // wrongly exempt this, diverging from ansible-lint's own regex
        // (which requires a `-`/`+` flag group ending in `o`).
        let bad = lint_tasks(
            "- name: T\n  ansible.builtin.shell: |\n    set -e pipefail\n    cat x | grep y\n  changed_when: false\n",
        );
        assert!(has_rule(&bad, "risky-shell-pipe"));
        let ok = lint_tasks(
            "- name: T\n  ansible.builtin.shell: |\n    set -eo pipefail\n    cat x | grep y\n  changed_when: false\n",
        );
        assert!(!has_rule(&ok, "risky-shell-pipe"));
    }

    #[test]
    fn jinja_filter_pipe_is_not_a_shell_pipe() {
        // The `|` inside `{{ }}` is a Jinja filter, resolved away by
        // templating before the shell runs; it must not trip the rule.
        let ok = lint_tasks(
            "- name: T\n  ansible.builtin.shell: find {{ users | list | join(' ') }} -name x\n  changed_when: false\n",
        );
        assert!(!has_rule(&ok, "risky-shell-pipe"));
        // A real shell pipe alongside an unrelated Jinja filter pipe must
        // still be flagged.
        let bad = lint_tasks(
            "- name: T\n  ansible.builtin.shell: echo {{ x | default('y') }} | grep y\n  changed_when: false\n",
        );
        assert!(has_rule(&bad, "risky-shell-pipe"));
    }

    #[test]
    fn free_form_with_params_is_flagged() {
        let bad = lint_tasks("- name: T\n  ansible.builtin.command: echo hi creates=/tmp/x\n");
        assert!(has_rule(&bad, "no-free-form"));
        // dd-style `=` arguments are fine.
        let ok = lint_tasks(
            "- name: T\n  ansible.builtin.command: dd if=/dev/zero of=/tmp/x\n  changed_when: false\n",
        );
        assert!(!has_rule(&ok, "no-free-form"));
        // Free-form on a non-command module is flagged.
        let bad2 = lint_tasks("- name: T\n  ansible.builtin.user: name=foo state=present\n");
        assert!(has_rule(&bad2, "no-free-form"));
    }
}
