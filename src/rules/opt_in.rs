//! ansible-lint's opt-in rules that are policies rather than errors,
//! reproduced as upstream checks them: `no-same-owner`, `no-prompting`,
//! `no-log-password` and `galaxy-version-incorrect`. Like upstream, they
//! run only when `enable_list` names them (not under `--extra`).

use crate::ansible::{FileKind, LintFile, Play, Task};
use crate::config::Profile;
use crate::rules::{Ctx, Rule};
use crate::upstream::Upstream;
use crate::yaml::Node;

/// The module as ansible-lint's `__ansible_module__` names it: only an
/// `ansible.builtin.` prefix is dropped.
fn module_name<'a>(task: &Task<'a>) -> Option<&'a str> {
    let module = task.action.as_ref()?.module;
    Some(module.strip_prefix("ansible.builtin.").unwrap_or(module))
}

// ---------------------------------------------------------------------------

/// `no-same-owner` — files copied between hosts keeping an owner and
/// group that may not exist on the other side.
pub struct NoSameOwnerRule;

impl Rule for NoSameOwnerRule {
    fn id(&self) -> &'static str {
        "no-same-owner"
    }

    fn description(&self) -> &'static str {
        "Do not preserve the owner and group when transferring files across hosts"
    }

    fn profile(&self) -> Option<Profile> {
        None
    }

    fn tags(&self) -> &'static [&'static str] {
        &["opt-in"]
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        let (Some(module), Some(action)) = (module_name(task), task.action.as_ref()) else {
            return;
        };
        let arg = |name: &str| action.arg(name);
        let extra_opts = |flag: &str| {
            arg("extra_opts")
                .and_then(Node::as_seq)
                .is_some_and(|opts| opts.iter().any(|opt| opt.as_str() == Some(flag)))
        };
        let found = match module {
            // Unless delegated, `archive` (on by default) keeps both.
            "synchronize" | "ansible.posix.synchronize" => {
                let archive = arg("archive").map_or(true, Node::py_truthy);
                task.get("delegate_to").is_none()
                    && (arg("owner").map_or(archive, Node::py_truthy)
                        || arg("group").map_or(archive, Node::py_truthy))
            }
            "unarchive" => {
                let local = task.get("delegate_to").and_then(Node::as_str) == Some("localhost")
                    || !arg("remote_src").is_some_and(Node::py_truthy);
                let src = arg("src").and_then(Node::as_str);
                local
                    && src.is_some_and(|src| {
                        (src.ends_with("zip") && extra_opts("-X"))
                            || (is_tar(src) && !extra_opts("--no-same-owner"))
                    })
            }
            _ => false,
        };
        if found {
            ctx.report(
                "no-same-owner",
                action.key_span,
                "Do not preserve the owner and group when transferring files across hosts.",
            );
        }
    }
}

/// `^.*\.tar(\.(gz|bz2|xz))?$`
fn is_tar(src: &str) -> bool {
    [".tar", ".tar.gz", ".tar.bz2", ".tar.xz"]
        .iter()
        .any(|ext| src.ends_with(ext))
}

// ---------------------------------------------------------------------------

/// `no-prompting` — `vars_prompt`, or a `pause` waiting for a keypress,
/// which a run nobody watches cannot answer.
pub struct NoPromptingRule;

impl Rule for NoPromptingRule {
    fn id(&self) -> &'static str {
        "no-prompting"
    }

    fn description(&self) -> &'static str {
        "Disallow the use of vars_prompt or ansible.builtin.pause to better accommodate unattended playbook runs and use in CI pipelines"
    }

    fn profile(&self) -> Option<Profile> {
        None
    }

    fn tags(&self) -> &'static [&'static str] {
        &["opt-in"]
    }

    fn check_play(&self, play: &Play, ctx: &mut Ctx) {
        if let Some(first) = play
            .get("vars_prompt")
            .and_then(Node::as_seq)
            .and_then(<[Node]>::first)
        {
            ctx.report("no-prompting", first.span, "Play uses vars_prompt");
        }
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        let Some(action) = &task.action else { return };
        if !matches!(action.module, "pause" | "ansible.builtin.pause") {
            return;
        }
        let timed = ["minutes", "seconds"]
            .iter()
            .any(|key| action.arg(key).is_some_and(Node::py_truthy));
        if !timed {
            ctx.report(
                "no-prompting",
                action.key_span,
                "Disallow the use of vars_prompt or ansible.builtin.pause to better accommodate unattended playbook runs and use in CI pipelines.",
            );
        }
    }
}

// ---------------------------------------------------------------------------

/// `no-log-password` — a looped task with a password parameter and no
/// `no_log`: each item, password and all, is printed.
pub struct NoLogPasswordRule;

impl Rule for NoLogPasswordRule {
    fn id(&self) -> &'static str {
        "no-log-password"
    }

    fn description(&self) -> &'static str {
        "When passing password argument you should have no_log configured to a non False value to avoid accidental leaking of secrets"
    }

    fn profile(&self) -> Option<Profile> {
        None
    }

    fn tags(&self) -> &'static [&'static str] {
        &["opt-in", "security", "experimental"]
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        let Some(action) = &task.action else { return };
        // `user` locking a password sets none.
        let locking = action.module == "ansible.builtin.user"
            && action.arg("password_lock").is_some_and(Node::py_truthy)
            && !action.arg("password").is_some_and(Node::py_truthy);
        let has_password = !locking
            && action
                .params()
                .and_then(Node::as_map)
                .is_some_and(|params| {
                    params
                        .iter()
                        .any(|(key, _)| key.as_str().is_some_and(|k| k.contains("password")))
                });
        let looped = task.node.as_map().is_some_and(|entries| {
            entries.iter().any(|(k, _)| {
                k.as_str()
                    .is_some_and(|k| k == "loop" || k.starts_with("with_"))
            })
        });
        let no_log = task.get("no_log");
        let templated = no_log
            .and_then(Node::as_str)
            .is_some_and(|text| text.starts_with("{{") && text.ends_with("}}"));
        if has_password && looped && !templated && !no_log.is_some_and(Node::truthy) {
            ctx.report(
                "no-log-password",
                action.key_span,
                "Password should not be logged.",
            );
        }
    }
}

// ---------------------------------------------------------------------------

/// `galaxy-version-incorrect` (24.x) — a collection below 1.0.0, what
/// 6.x reported as `galaxy[version-incorrect]` by default.
pub struct GalaxyVersionIncorrectRule;

impl Rule for GalaxyVersionIncorrectRule {
    fn id(&self) -> &'static str {
        "galaxy-version-incorrect"
    }

    fn description(&self) -> &'static str {
        "Confirm via galaxy.yml file if collection version is greater than or equal to 1.0.0"
    }

    fn profile(&self) -> Option<Profile> {
        None
    }

    fn tags(&self) -> &'static [&'static str] {
        &["opt-in", "metadata"]
    }

    fn check_document(&self, file: &LintFile, ctx: &mut Ctx) {
        if file.kind != FileKind::Galaxy || file.upstream < Upstream::V24 {
            return;
        }
        let Some(root) = file.root else { return };
        let version = root.get("version");
        let below = match version {
            Some(v) if v.py_truthy() => super::galaxy::is_before_1_0_0(v),
            _ => true,
        };
        if below {
            ctx.report(
                "galaxy-version-incorrect",
                version.map_or(root.span, |v| v.span),
                "collection version should be greater than or equal to 1.0.0",
            );
        }
    }
}

// ---------------------------------------------------------------------------

/// `jinja-template-extension` (26.x) — a template's `src` not ending in
/// `.j2`.
pub struct JinjaTemplateExtensionRule;

impl Rule for JinjaTemplateExtensionRule {
    fn id(&self) -> &'static str {
        "jinja-template-extension"
    }

    fn description(&self) -> &'static str {
        "Template source files should end in .j2 to clearly distinguish them from static files and enable proper editor syntax highlighting"
    }

    fn profile(&self) -> Option<Profile> {
        None
    }

    fn tags(&self) -> &'static [&'static str] {
        &["formatting", "opt-in"]
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        if ctx.file.upstream < Upstream::Latest {
            return;
        }
        let Some(action) = &task.action else { return };
        if !matches!(
            module_name(task),
            Some("template" | "ansible.legacy.template")
        ) {
            return;
        }
        let Some(src) = action.arg("src") else { return };
        let Some(text) = src.as_str() else { return };
        if !text.is_empty() && !text.contains("{{") && !text.ends_with(".j2") {
            ctx.report(
                "jinja-template-extension",
                src.span,
                "Template source file should have a .j2 extension",
            );
        }
    }
}

/// `role-argument-spec` (26.x) — a role without an argument spec. It is
/// a statement about a role directory, which the runner checks (with
/// `role-name`); this only takes part in selecting it.
pub struct RoleArgumentSpecRule;

impl Rule for RoleArgumentSpecRule {
    fn id(&self) -> &'static str {
        "role-argument-spec"
    }

    fn description(&self) -> &'static str {
        "Roles should define an argument specification in meta/argument_specs.yml"
    }

    fn profile(&self) -> Option<Profile> {
        None
    }

    fn tags(&self) -> &'static [&'static str] {
        &["metadata", "opt-in"]
    }
}

#[cfg(test)]
mod tests {
    use crate::config::Config;
    use crate::rules::testutil::{default_config, has_rule, lint_with_config};

    fn enabled(id: &str) -> Config {
        Config {
            enable_list: vec![id.to_string()],
            ..default_config()
        }
    }

    fn tasks(id: &str, src: &str) -> bool {
        has_rule(
            &lint_with_config("roles/r/tasks/main.yml", src, &enabled(id)),
            id,
        )
    }

    #[test]
    fn same_owner_on_archives_and_synchronize() {
        let id = "no-same-owner";
        assert!(tasks(
            id,
            "- name: T\n  ansible.builtin.unarchive:\n    src: a.tar.gz\n    dest: /x\n"
        ));
        assert!(!tasks(
            id,
            "- name: T\n  ansible.builtin.unarchive:\n    src: a.tar.gz\n    dest: /x\n    extra_opts: [--no-same-owner]\n"
        ));
        assert!(!tasks(
            id,
            "- name: T\n  ansible.builtin.unarchive:\n    src: a.tar.gz\n    dest: /x\n    remote_src: true\n"
        ));
        assert!(tasks(
            id,
            "- name: T\n  ansible.posix.synchronize:\n    src: a\n    dest: b\n"
        ));
        assert!(!tasks(
            id,
            "- name: T\n  ansible.posix.synchronize:\n    src: a\n    dest: b\n    owner: false\n    group: false\n"
        ));
    }

    /// Opt-in: none of these runs unless `enable_list` names it.
    #[test]
    fn they_are_opt_in() {
        let active = crate::rules::active_rules(None, true, |_, _| false);
        for id in [
            "no-same-owner",
            "no-prompting",
            "no-log-password",
            "galaxy-version-incorrect",
            "jinja-template-extension",
            "role-argument-spec",
        ] {
            assert!(active.iter().all(|rule| rule.id() != id), "{id}");
        }
    }

    #[test]
    fn prompting_and_password_logging() {
        assert!(tasks(
            "no-prompting",
            "- name: T\n  ansible.builtin.pause:\n"
        ));
        assert!(!tasks(
            "no-prompting",
            "- name: T\n  ansible.builtin.pause:\n    seconds: 5\n"
        ));
        let password = "- name: T\n  ansible.builtin.user:\n    name: \"{{ item }}\"\n    password: x\n  loop: [a]\n";
        assert!(tasks("no-log-password", password));
        assert!(!tasks(
            "no-log-password",
            &format!("{password}  no_log: true\n")
        ));
        assert!(!tasks(
            "no-log-password",
            "- name: T\n  ansible.builtin.user:\n    name: x\n    password: y\n"
        ));
    }

    #[test]
    fn a_template_source_ends_in_j2() {
        let id = "jinja-template-extension";
        let template = |src: &str| {
            tasks(
                id,
                &format!("- name: T\n  ansible.builtin.template:\n    src: {src}\n    dest: /x\n    mode: '0644'\n"),
            )
        };
        assert!(template("nginx.conf"));
        assert!(!template("nginx.conf.j2"));
        assert!(!template("\"{{ name }}\""));
    }

    #[test]
    fn a_collection_below_1_0_0() {
        let id = "galaxy-version-incorrect";
        let galaxy = |version: &str| {
            has_rule(
                &lint_with_config(
                    "galaxy.yml",
                    &format!("---\nnamespace: a\nname: b\nversion: {version}\n"),
                    &enabled(id),
                ),
                id,
            )
        };
        assert!(galaxy("0.1.0"));
        assert!(!galaxy("1.2.3"));
        assert!(!galaxy("1.0.0"));
        assert!(!galaxy("10.2.0"));
    }
}
