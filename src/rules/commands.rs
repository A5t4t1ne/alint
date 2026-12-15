//! Rules around `command`/`shell`/`script`/`raw` usage.
//!
//! All of these share the same task anatomy, so they live together:
//! `no-free-form`, `command-instead-of-shell`, `command-instead-of-module`,
//! `inline-env-var`, `no-changed-when`, `risky-shell-pipe`.

use std::borrow::Cow;

use crate::ansible::{Action, Task};
use crate::config::Profile;
use crate::rules::{Ctx, Rule};
use crate::upstream::Upstream;
use crate::yaml::Node;

/// Modules that run a command whose effect Ansible cannot see, so the
/// task has to say what "changed" means.
///
/// `script` is deliberately absent: it runs a command too, but
/// ansible-lint's `no-changed-when` lists exactly `command`, `shell` and
/// `raw`, and a default run that reports `script` tasks is a run that
/// no longer lines up with it (every `ansible.builtin.script:` in
/// kolla-ansible's `destroy` role was an alint-only finding).
fn is_command_like(short: &str) -> bool {
    matches!(short, "command" | "shell" | "raw")
}

/// Characters whose presence in a command line means shell processing is
/// genuinely required — upstream's set, character for character.
///
/// That includes a newline: a multi-line script is something `command`
/// cannot run, so a `shell: |` block is never a finding. Because a block
/// scalar keeps its final line break (`|`, `>` — only `|-`/`>-` strip
/// it), that also covers a one-line `cmd: >` whose body happens to fit
/// on one line; upstream behaves the same way, verified against it.
fn needs_shell(text: &str, upstream: Upstream) -> bool {
    // `!` (`! grep -q x file`) joined the set in 24.12.
    let chars = if upstream < Upstream::V24 {
        "&|<>;$\n*[]{}?`"
    } else {
        "&|<>;$\n*[]{}?`!"
    };
    text.chars().any(|c| chars.contains(c))
}

/// Replace every Jinja expression, statement and comment with an opaque
/// placeholder, the way ansible-lint's `unjinja` does before its shell
/// rules look at a command line.
///
/// A `|` inside `{{ x | default('') }}` or `{% if x | length %}` is a
/// Jinja filter, resolved away before the shell ever runs, so it must not
/// read as a pipe; nor may a `{`/`}` of the delimiters themselves read as
/// shell brace expansion. The placeholders (`JINJA_EXPRESSION`, ...)
/// contain nothing either rule looks for.
///
/// Mirrors upstream's three non-greedy regexes (`{{.+?}}`, `{%.+?%}`,
/// `{#.+?#}`, applied in that order): each needs at least one character
/// between its delimiters, and an opener with no closer after it is left
/// as literal text.
fn unjinja(text: &str) -> Cow<'_, str> {
    if !text.contains('{') {
        return Cow::Borrowed(text);
    }
    let mut out = text.to_string();
    for (open, close, placeholder) in [
        ("{{", "}}", "JINJA_EXPRESSION"),
        ("{%", "%}", "JINJA_STATEMENT"),
        ("{#", "#}", "JINJA_COMMENT"),
    ] {
        out = replace_delimited(&out, open, close, placeholder);
    }
    Cow::Owned(out)
}

fn replace_delimited(text: &str, open: &str, close: &str, placeholder: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(open) {
        let body = &rest[start + open.len()..];
        // `.+?`: at least one character of body before the closer.
        let Some(first) = body.chars().next() else {
            break;
        };
        let Some(end) = body[first.len_utf8()..].find(close) else {
            break;
        };
        out.push_str(&rest[..start]);
        out.push_str(placeholder);
        rest = &body[first.len_utf8() + end + close.len()..];
    }
    out.push_str(rest);
    out
}

/// The command line the shell rules judge — [`command_line`] with Jinja
/// masked out.
fn shell_command_line<'a>(action: &'a Action<'_>) -> Option<Cow<'a, str>> {
    Some(match command_line(action)? {
        Cow::Borrowed(text) => unjinja(text),
        Cow::Owned(text) => Cow::Owned(unjinja(&text).into_owned()),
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

/// The inclusion actions, whose free-form argument is a file name rather
/// than a smuggled parameter list. ansible-lint exempts exactly these.
const INCLUSION_ACTIONS: &[&str] = &[
    "include",
    "include_tasks",
    "import_playbook",
    "import_tasks",
];

/// Modules whose free-form argument *is* the interface — a command line.
/// For these, only a module parameter riding along inside the string is
/// a finding.
fn takes_a_command_line(short: &str) -> bool {
    matches!(short, "command" | "shell" | "win_command" | "win_shell")
}

/// Module parameters that people embed as `key=value` in free-form
/// command strings, mirroring ansible-lint's `cmd_shell_re`. Restricting
/// the check to these avoids flagging commands that legitimately contain
/// `=` (`dd if=... of=...`).
const INLINE_PARAM_KEYS: &[&str] = &[
    "chdir",
    "creates",
    "executable",
    "removes",
    "stdin",
    "stdin_add_newline",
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
        let short = action.short_module();
        // `include_tasks: setup.yml` names a file. There is no dict form
        // to prefer, so there is nothing to report.
        if INCLUSION_ACTIONS.contains(&short) {
            return;
        }

        // `raw` has no argument spec at all, so its two failure modes are
        // their own variants upstream.
        if short == "raw" {
            match action.free_form {
                Some(text) if text.contains("executable=") => ctx.report(
                    "no-free-form[raw]",
                    action.key_span,
                    "Avoid embedding `executable=` in a `raw` call; use an explicit `args:` mapping",
                ),
                Some(_) => {}
                None => ctx.report(
                    "no-free-form[raw-non-string]",
                    action.key_span,
                    "`raw` takes a command string; a non-string value is neither documented nor supported",
                ),
            }
            return;
        }

        let Some(text) = action.free_form else {
            return;
        };

        if takes_a_command_line(short) {
            // A command line is what these modules are for; only a
            // module parameter hidden inside one is a mistake. Before
            // 24.6 it was looked for at the start of the line only
            // (`re.match`), so `echo hi chdir=/tmp` passed.
            let is_param = |token: &str| {
                token
                    .split_once('=')
                    .is_some_and(|(key, _)| INLINE_PARAM_KEYS.contains(&key))
            };
            let embedded = if ctx.file.upstream < Upstream::V24 {
                text.split_whitespace().next().is_some_and(is_param)
            } else {
                text.split_whitespace().any(is_param)
            };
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
            return;
        }

        // Anywhere else, `=` is what makes the string an argument list
        // rather than a single documented value — and an argument list
        // belongs in a mapping. ansible-lint draws the line in exactly
        // this place; `--extra` moves it to cover the value form too
        // (`debug: hello`), which is still worth writing as a mapping
        // but is not something upstream will ever report.
        if !text.contains('=') && !ctx.file.extra_checks {
            return;
        }
        ctx.report(
            "no-free-form",
            action.key_span,
            format!("Avoid using free-form syntax when calling `{short}`"),
        );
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
        let Some(text) = shell_command_line(action) else {
            return;
        };
        if !needs_shell(&text, ctx.file.upstream) {
            ctx.report_fix(
                "command-instead-of-shell",
                action.key_span,
                "Use shell only when shell functionality is required",
                shell_to_command_fix(task, action),
            );
        }
    }
}

/// The arguments `shell` and `command` share. Anything else passed to
/// `shell` would be an unsupported parameter once it is `command`.
const SHARED_ARGS: &[&str] = &[
    "chdir",
    "cmd",
    "creates",
    "removes",
    "stdin",
    "stdin_add_newline",
    "strip_empty_lines",
];

/// What sh runs itself rather than as a program: reserved words and
/// builtins, which `command` cannot run at all (`cd /tmp` is "No such
/// file"), and the builtins whose program of the same name behaves
/// differently (`pwd` follows symlinks the builtin does not, `kill`
/// takes no `%1` job). `echo` is handled apart: see `runs_the_same`.
const SHELL_BUILTINS: &[&str] = &[
    ".", ":", "alias", "bg", "break", "case", "cd", "command", "continue", "do", "done", "elif",
    "else", "esac", "eval", "exec", "exit", "export", "fc", "fg", "fi", "for", "function",
    "getopts", "hash", "if", "jobs", "kill", "let", "local", "pwd", "read", "readonly", "return",
    "select", "set", "shift", "source", "then", "time", "times", "trap", "type", "typeset",
    "ulimit", "umask", "unalias", "unset", "until", "wait", "while",
];

/// Whether `command` runs this command line the way sh does.
///
/// The rule's character set is upstream's, and it lets through commands
/// a shell treats differently from `command`'s plain word split: `~`
/// expansion, a `#` comment, a backslash escape, a subshell's
/// parentheses, a `VAR=value` prefix, a builtin like `cd` or `export`,
/// and a template, whose value could hold any of them. dash's `echo`
/// prints `-e` where `/bin/echo` takes it for an option, so an `echo`
/// with options is left alone as well.
fn runs_the_same(text: &str) -> bool {
    let mut words = text.split_whitespace();
    let Some(first) = words.next() else {
        return false;
    };
    !text.contains(['~', '#', '\\', '(', ')', '{', '}', '!', '$', '`'])
        && leading_env_assignment(text).is_none()
        && !SHELL_BUILTINS.contains(&first)
        && !(first == "echo" && words.any(|word| word.starts_with('-')))
}

/// Rename `shell` to `command`, where that runs the very same thing
/// ([`runs_the_same`]). Other findings are still reported, but with no
/// fix; so is the `action:` form, where the module name is inside a
/// value, and a task passing a parameter `command` does not take.
fn shell_to_command_fix(task: &Task, action: &Action) -> Option<crate::fix::Fix> {
    if task.get("action").is_some() || task.get("local_action").is_some() || task.has_runtime_args()
    {
        return None;
    }
    let target = format!("{}command", action.module.strip_suffix("shell")?);
    if action
        .params()
        .and_then(Node::as_map)
        .is_some_and(|params| {
            params
                .iter()
                .any(|(key, _)| !key.as_str().is_some_and(|key| SHARED_ARGS.contains(&key)))
        })
    {
        return None;
    }
    let text = match action.arg("cmd") {
        Some(cmd) => cmd.as_str()?,
        None => action.raw_params()?,
    };
    runs_the_same(text).then(|| {
        crate::fix::Fix::replace_token(
            format!("Use `{target}`"),
            action.key_span.start,
            action.module,
            target.clone(),
        )
    })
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

/// Commands with an equally unambiguous module that ansible-lint's table
/// simply does not list. Reported under `--extra` only — the advice is
/// good, but a default run that gives it is a run whose output no longer
/// lines up with the reference implementation's.
const EXTRA_COMMAND_TO_MODULE: &[(&str, &str)] = &[
    ("apt", "ansible.builtin.apt"),
    ("crontab", "ansible.builtin.cron"),
    ("dnf", "ansible.builtin.dnf"),
    ("easy_install", "ansible.builtin.pip"),
    ("firewall-cmd", "ansible.posix.firewalld"),
    ("hostname", "ansible.builtin.hostname"),
    ("iptables", "ansible.builtin.iptables"),
    ("pip", "ansible.builtin.pip"),
    ("sysctl", "ansible.posix.sysctl"),
];

/// Read-only invocations of the commands above, on the same reasoning as
/// [`READ_ONLY_SUBCOMMANDS`]: `iptables -L` only prints the rules, and
/// the module has no listing mode to suggest in its place.
const EXTRA_READ_ONLY_SUBCOMMANDS: &[(&str, &[&str])] = &[(
    "iptables",
    &["-L", "--list", "-S", "--list-rules", "-C", "--check"],
)];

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

/// [`READ_ONLY_SUBCOMMANDS`] as ansible-lint 6.x had it, before `git
/// clean`, `yum history`/`info` and five `systemctl` subcommands joined.
const V6_READ_ONLY_SUBCOMMANDS: &[(&str, &[&str])] = &[
    ("git", &["branch", "lfs", "log", "rev-parse"]),
    (
        "systemctl",
        &[
            "--version",
            "kill",
            "set-default",
            "set-property",
            "show-environment",
            "status",
        ],
    ),
    ("yum", &["clean"]),
    ("rpm", &["--nodeps"]),
];

/// [`READ_ONLY_SUBCOMMANDS`] as ansible-lint 24.x had it, before `git
/// clean` and `systemctl set-environment`/`unset-environment` joined.
const V24_READ_ONLY_SUBCOMMANDS: &[(&str, &[&str])] = &[
    ("git", &["branch", "lfs", "log", "rev-parse"]),
    (
        "systemctl",
        &[
            "--version",
            "get-default",
            "kill",
            "reset-failed",
            "set-default",
            "set-property",
            "show-environment",
            "status",
        ],
    ),
    ("yum", &["clean", "history", "info"]),
    ("rpm", &["--nodeps"]),
];

/// Whether a value reads as false the way ansible-lint's
/// `convert_to_boolean` reads it: anything but a true-ish word is false.
fn is_falsy(node: &Node) -> bool {
    match &node.value {
        crate::yaml::Value::Bool(b) => !b,
        crate::yaml::Value::Int(i) => *i == 0,
        crate::yaml::Value::Str(text) => !matches!(
            text.to_ascii_lowercase().as_str(),
            "yes" | "on" | "1" | "true" | "y" | "t"
        ),
        _ => false,
    }
}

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
        // Until 24.6 the `warn: false` that ansible-core 2.14 removed from
        // `command` and `shell` was still honoured.
        if ctx.file.upstream < Upstream::V24 && action.arg("warn").is_some_and(is_falsy) {
            return;
        }
        let extras = ctx.file.extra_checks;
        let table = COMMAND_TO_MODULE
            .iter()
            .chain(EXTRA_COMMAND_TO_MODULE.iter().filter(|_| extras));
        let Some((_, suggestion)) = table.into_iter().find(|(cmd, _)| *cmd == program) else {
            return;
        };
        // Skip read-only subcommands.
        let mut words = text.split_whitespace().skip_while(|t| {
            leading_env_assignment(t).is_some() || t.rsplit('/').next() != Some(program)
        });
        words.next(); // the program itself
        if let Some(sub) = words.next() {
            let read_only_subcommands = match ctx.file.upstream {
                Upstream::V6 => V6_READ_ONLY_SUBCOMMANDS,
                Upstream::V24 => V24_READ_ONLY_SUBCOMMANDS,
                Upstream::V25 | Upstream::Latest => READ_ONLY_SUBCOMMANDS,
            };
            let read_only = read_only_subcommands
                .iter()
                .chain(EXTRA_READ_ONLY_SUBCOMMANDS.iter().filter(|_| extras))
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
        // Upstream's test, as written: the first word of the command
        // line holds an `=` (`FOO=bar prog`), or the task passes the
        // module something it does not take — which, for a command, is
        // usually an environment variable written as a parameter.
        let Some(first) = command_line(action)
            .and_then(|line| line.split_whitespace().next().map(str::to_string))
        else {
            return;
        };
        let expected = match ctx.file.upstream {
            Upstream::V6 => V6_COMMAND_PARAMS,
            Upstream::V24 => V24_COMMAND_PARAMS,
            Upstream::V25 | Upstream::Latest => COMMAND_PARAMS,
        };
        let unexpected = action
            .params()
            .and_then(Node::as_map)
            .unwrap_or(&[])
            .iter()
            .filter_map(|(key, _)| key.as_str())
            .any(|key| !expected.contains(&key));
        if unexpected || first.contains('=') {
            ctx.report(
                "inline-env-var",
                action.key_span,
                "Use the `environment:` keyword instead of setting variables inline in `command`",
            );
        }
    }
}

/// The parameters `command` takes (upstream's `expected_args`).
const COMMAND_PARAMS: &[&str] = &[
    "argv",
    "chdir",
    "creates",
    "executable",
    "expand_argument_vars",
    "removes",
    "stdin",
    "stdin_add_newline",
    "strip_empty_ends",
    "cmd",
];

/// [`COMMAND_PARAMS`] as ansible-lint 24.x had it: `warn` gone (24.6),
/// `argv` and `expand_argument_vars` not there yet (25.x).
const V24_COMMAND_PARAMS: &[&str] = &[
    "chdir",
    "creates",
    "executable",
    "removes",
    "stdin",
    "stdin_add_newline",
    "strip_empty_ends",
    "cmd",
];

/// [`COMMAND_PARAMS`] as ansible-lint 6.x had it: with the `warn` that
/// ansible-core 2.14 removed, without `argv` and `expand_argument_vars`.
const V6_COMMAND_PARAMS: &[&str] = &[
    "chdir",
    "creates",
    "executable",
    "removes",
    "stdin",
    "stdin_add_newline",
    "strip_empty_ends",
    "warn",
    "cmd",
];

/// The command line as upstream's `get_cmd_args` reads it: `cmd` — a
/// list joined with spaces — or else the free-form command.
fn command_line<'a>(action: &'a Action<'_>) -> Option<Cow<'a, str>> {
    match action.arg("cmd") {
        Some(cmd) => match &cmd.value {
            crate::yaml::Value::Str(text) => Some(Cow::Borrowed(text.as_str())),
            crate::yaml::Value::Seq(items) => Some(Cow::Owned(
                items
                    .iter()
                    .filter_map(Node::as_str)
                    .collect::<Vec<_>>()
                    .join(" "),
            )),
            _ => None,
        },
        None => action.raw_params().map(Cow::Borrowed),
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
        // Handlers are *not* exempt. Being notified says the thing that
        // notified you changed, not that running a command changed
        // anything — and ansible-lint reports handlers here too.
        let Some(action) = &task.action else { return };
        if !is_command_like(action.short_module()) {
            return;
        }
        if task.get("changed_when").is_some() {
            return;
        }
        // `creates`/`removes` already make the task idempotent — however
        // they are written: as module arguments, inline in the command
        // line (`creates=/x echo hi`), or in the task's own `args:`.
        if action.has_param("creates") || action.has_param("removes") {
            return;
        }
        // Fire-and-forget: nothing is waiting on the result, so there is
        // no change to report either way. Before 26.4 these were
        // reported too.
        if ctx.file.upstream == Upstream::Latest
            && task.get("async").is_some()
            && task.get("poll").and_then(Node::as_int) == Some(0)
        {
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
        // A task that ignores errors has already opted out of caring
        // whether the pipeline's exit status was honest, which is the
        // only thing pipefail changes. ansible-lint skips these.
        if task.get("ignore_errors").is_some_and(Node::py_truthy) {
            return;
        }
        // PowerShell has no `pipefail` to set.
        if action
            .arg("executable")
            .and_then(Node::as_str)
            .is_some_and(|shell| shell.contains("pwsh"))
        {
            return;
        }
        let Some(text) = shell_command_line(action) else {
            return;
        };
        if contains_single_pipe(&text) && !has_pipefail_option(&text) {
            ctx.report(
                "risky-shell-pipe",
                action.key_span,
                "Shells that use pipes should set the pipefail option \
                 (e.g. `set -o pipefail` first)",
            );
        }
    }
}

/// True when the (already [`unjinja`]-ed) text contains a `|` that is a
/// shell pipe rather than part of a logical `||`: upstream's
/// `(?<!\|)\|(?!\|)`, a `|` with no `|` on either side. Jinja filter
/// pipes — in `{{ }}` and `{% %}` alike — are gone by this point.
fn contains_single_pipe(text: &str) -> bool {
    let bytes = text.as_bytes();
    (0..bytes.len()).any(|i| {
        bytes[i] == b'|' && (i == 0 || bytes[i - 1] != b'|') && bytes.get(i + 1) != Some(&b'|')
    })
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
    use crate::rules::testutil::{has_rule, lint_as_v6, lint_tasks};

    /// Each of the command rules as ansible-lint 6.x had it, against the
    /// same task linted as the latest sees it.
    #[test]
    fn command_rules_as_ansible_lint_6_had_them() {
        let both = |src: &str, id: &str| {
            let v6 = has_rule(&lint_as_v6("roles/r/tasks/main.yml", src), id);
            let latest = has_rule(&lint_tasks(src), id);
            (v6, latest)
        };
        // `!` was no shell word.
        let negated =
            "- name: T\n  ansible.builtin.shell: \"! grep -q x /f\"\n  changed_when: false\n";
        assert_eq!(both(negated, "command-instead-of-shell"), (true, false));
        // `warn: false` silenced command-instead-of-module, and `warn`
        // was a parameter inline-env-var expected.
        let warn = "- name: T\n  ansible.builtin.command:\n    cmd: git pull\n    warn: false\n  changed_when: false\n";
        assert_eq!(both(warn, "command-instead-of-module"), (false, true));
        assert_eq!(both(warn, "inline-env-var"), (false, true));
        // `git clean` was not exempt yet.
        let clean = "- name: T\n  ansible.builtin.command: git clean -fd\n  changed_when: false\n";
        assert_eq!(both(clean, "command-instead-of-module"), (true, false));
        // A parameter in the free-form line counted only at its start.
        let late =
            "- name: T\n  ansible.builtin.command: echo hi chdir=/tmp\n  changed_when: false\n";
        assert_eq!(both(late, "no-free-form"), (false, true));
        let early =
            "- name: T\n  ansible.builtin.command: chdir=/tmp echo hi\n  changed_when: false\n";
        assert_eq!(both(early, "no-free-form"), (true, true));
        // Fire-and-forget still owed a `changed_when`.
        let async_task = "- name: T\n  ansible.builtin.command: /bin/job\n  async: 60\n  poll: 0\n";
        assert_eq!(both(async_task, "no-changed-when"), (true, false));
    }

    /// PowerShell has no `pipefail`; upstream exempts a `pwsh` shell.
    #[test]
    fn powershell_pipes_are_left_alone() {
        let src = "- name: T\n  ansible.builtin.shell:\n    executable: /bin/pwsh\n    cmd: Get-Thing | Out-Null\n  changed_when: false\n";
        assert!(!has_rule(&lint_tasks(src), "risky-shell-pipe"));
    }

    /// Upstream's test: the first word of the command holds an `=`, or
    /// `command` is passed something it does not take. `creates=` and
    /// friends inline are parameters, not environment variables.
    #[test]
    fn inline_env_var_follows_upstream() {
        let flagged = |src: &str| has_rule(&lint_tasks(src), "inline-env-var");
        assert!(flagged(
            "- name: T\n  ansible.builtin.command: FOO=bar prog\n  changed_when: false\n"
        ));
        assert!(!flagged(
            "- name: T\n  ansible.builtin.command: creates=/x echo hi\n"
        ));
        assert!(!flagged(
            "- name: T\n  ansible.builtin.command: echo hi chdir=/tmp\n  changed_when: false\n"
        ));
        assert!(!flagged("- name: T\n  ansible.builtin.command:\n    cmd: echo hi\n    chdir: /tmp\n  changed_when: false\n"));
        assert!(flagged("- name: T\n  ansible.builtin.command:\n    cmd: echo hi\n    FOO: bar\n  changed_when: false\n"));
        assert!(flagged(
            "- name: T\n  ansible.builtin.command:\n    cmd: [A=1, prog]\n  changed_when: false\n"
        ));
    }

    #[test]
    fn inline_parameters_count_for_no_changed_when() {
        let flagged = |src: &str| has_rule(&lint_tasks(src), "no-changed-when");
        assert!(!flagged(
            "- name: T\n  ansible.builtin.command: creates=/x echo hi\n"
        ));
        assert!(!flagged(
            "- name: T\n  ansible.builtin.command: echo hi\n  args:\n    removes: /x\n"
        ));
        assert!(flagged(
            "- name: T\n  ansible.builtin.command: echo creates\n"
        ));
    }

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

    /// Free-form is only a finding when the string carries parameters —
    /// `=` is what makes it an argument list rather than a value. That
    /// is exactly where ansible-lint draws the line.
    #[test]
    fn free_form_needs_parameters_to_be_a_finding() {
        let flagged = |src: &str| has_rule(&lint_tasks(src), "no-free-form");

        // A bare value is not an argument list.
        assert!(!flagged("- name: T\n  ansible.builtin.debug: hello\n"));
        assert!(flagged("- name: T\n  ansible.builtin.debug: msg=hello\n"));

        // The inclusion actions name a file, and have no dict form to
        // prefer, so they are never reported.
        assert!(!flagged(
            "- name: T\n  ansible.builtin.include_tasks: setup.yml\n"
        ));
        assert!(!flagged(
            "- name: T\n  ansible.builtin.import_tasks: setup.yml\n"
        ));

        // A command line is what command/shell are for; only a module
        // parameter smuggled into one is a mistake.
        assert!(!flagged(
            "- name: T\n  ansible.builtin.command: make target=all\n  changed_when: false\n"
        ));
        assert!(flagged(
            "- name: T\n  ansible.builtin.command: make chdir=/tmp\n  changed_when: false\n"
        ));
    }

    /// The stricter reading — that the dict form is preferable even when
    /// nothing rides along — is still available, just not by default.
    #[test]
    fn extras_also_flag_the_value_form() {
        let src = "- name: T\n  ansible.builtin.debug: hello\n";
        assert!(!has_rule(&lint_tasks(src), "no-free-form"));
        assert!(has_rule(
            &crate::rules::testutil::lint_tasks_with_extras(src),
            "no-free-form"
        ));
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

        // The commands upstream omits are not lost, just asked for.
        let with_extras = |cmd: &str| {
            let src =
                format!("- name: T\n  ansible.builtin.command: {cmd}\n  changed_when: false\n");
            has_rule(
                &crate::rules::testutil::lint_tasks_with_extras(&src),
                "command-instead-of-module",
            )
        };
        assert!(with_extras("firewall-cmd --reload"));
        assert!(with_extras("apt install -y htop"));
        assert!(!with_extras("iptables -L INPUT"));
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

    /// Being notified says the *notifier* changed something, not that
    /// this command did — so a handler owes a `changed_when` like any
    /// other command. Verified against ansible-lint, which reports it.
    #[test]
    fn handlers_are_not_exempt_from_no_changed_when() {
        let results = crate::rules::testutil::lint(
            "roles/test/handlers/main.yml",
            "- name: Reload thing\n  ansible.builtin.command: reload-thing\n",
        );
        assert!(has_rule(&results, "no-changed-when"));
    }

    /// `creates:` makes a command idempotent whether it is written as a
    /// module argument or in the task's own `args:` mapping.
    #[test]
    fn creates_in_the_args_mapping_counts() {
        let results = lint_tasks(
            "- name: T\n  ansible.builtin.command: ssh-keygen -f /tmp/k\n  args:\n    creates: /tmp/k\n",
        );
        assert!(!has_rule(&results, "no-changed-when"));

        // Fire-and-forget has no result to call changed either way.
        let fire_and_forget = lint_tasks(
            "- name: T\n  ansible.builtin.command: long-thing\n  async: 300\n  poll: 0\n",
        );
        assert!(!has_rule(&fire_and_forget, "no-changed-when"));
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
        // Nor does a filter inside a statement or a comment.
        let ok = lint_tasks(
            "- name: T\n  ansible.builtin.shell: \"run {% if x | length > 0 %}-v{% endif %} {# a | b #}\"\n  changed_when: true\n",
        );
        assert!(!has_rule(&ok, "risky-shell-pipe"));
    }

    /// Each case below is what ansible-lint itself does with the same
    /// task (checked against it, not assumed).
    #[test]
    fn command_instead_of_shell_matches_upstream_case_by_case() {
        let flagged = |body: &str| {
            let src = format!("- name: T\n  ansible.builtin.shell:{body}\n  changed_when: false\n");
            has_rule(&lint_tasks(&src), "command-instead-of-shell")
        };
        // A newline is shell usage: multi-line scripts, and block scalars
        // that keep their final line break.
        assert!(!flagged(" |\n    echo a\n    echo b"));
        assert!(!flagged(" |\n    echo a"));
        assert!(!flagged("\n    cmd: >\n      echo a\n      b"));
        // ...but a stripped block scalar has none.
        assert!(flagged("\n    cmd: >-\n      echo a\n      b"));
        // Globs, brace expansion, history expansion.
        assert!(!flagged(" echo [a]"));
        assert!(!flagged(" echo {a,b}"));
        assert!(!flagged(" echo !a"));
        assert!(!flagged(" echo $HOME"));
        // Jinja is masked first, so its `|` and braces are not shell.
        assert!(flagged(" echo {{ x | default('y') }}"));
        assert!(flagged(" \"echo {% if x | length > 0 %}a{% endif %}\""));
        assert!(flagged(" \"echo a {# c | d #}\""));
        // A list-valued `cmd` is joined like upstream's `get_cmd_args`.
        assert!(flagged("\n    cmd:\n      - echo\n      - a"));
    }

    #[test]
    fn script_is_not_subject_to_no_changed_when() {
        let results = lint_tasks("- name: T\n  ansible.builtin.script: foo.sh\n");
        assert!(!has_rule(&results, "no-changed-when"));
        let results = lint_tasks("- name: T\n  ansible.builtin.raw: foo\n");
        assert!(has_rule(&results, "no-changed-when"));
    }

    #[test]
    fn unjinja_masks_all_three_delimiters() {
        use super::unjinja;
        assert_eq!(unjinja("a {{ b }} c"), "a JINJA_EXPRESSION c");
        assert_eq!(
            unjinja("{% if x %}y{% endif %}"),
            "JINJA_STATEMENTyJINJA_STATEMENT"
        );
        assert_eq!(unjinja("{# c #}"), "JINJA_COMMENT");
        // `.+?` needs at least one character, and an unclosed opener is
        // plain text.
        assert_eq!(unjinja("{{}}"), "{{}}");
        assert_eq!(unjinja("{{}}}"), "JINJA_EXPRESSION");
        assert_eq!(unjinja("a {{ b"), "a {{ b");
        assert_eq!(unjinja("{{ é }}"), "JINJA_EXPRESSION");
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
