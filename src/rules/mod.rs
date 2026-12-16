//! The rule framework and registry.
//!
//! Every rule is a stateless unit struct implementing [`Rule`]. The
//! registry is a `static` slice of trait objects — rules are shared
//! read-only across all worker threads with zero synchronization cost.
//!
//! A rule reports findings through [`Ctx::report`] using its full variant
//! id (e.g. `name[missing]`). Skip/warn/enable filtering happens in the
//! runner, per finding, because config patterns can target individual
//! variants.

use crate::ansible::{LintFile, Play, Task};
use crate::config::Profile;
use crate::fix::Fix;
use crate::yaml::Span;

mod args;
mod coerce;
mod commands;
mod deprecated_bare_vars;
mod deprecated_module;
mod event_query;
mod fqcn;
mod galaxy;
mod jinja;
mod jinja_format;
mod keyword;
mod meta;
mod meta_no_tags;
mod misc;
mod name;
mod opt_in;
mod permissions;
pub(crate) mod role_name;
mod role_not_found;
mod schema;
mod structure;
mod syntax_check;
mod upstream_basics;
mod vars;
mod yaml_indentation;
mod yaml_rules;
mod yaml_tokens;

/// A finding as produced by a rule, before config filtering assigns a
/// severity and file path.
pub struct Finding {
    pub id: &'static str,
    pub message: String,
    pub span: Span,
    /// The range a `# noqa` comment must fall within to suppress this
    /// finding — the enclosing task's or play's full extent when there
    /// is one, or just `span` itself otherwise. See [`Ctx::enter_scope`].
    pub noqa_scope: Span,
    /// One more line whose `# noqa` applies: a play's first line, for a
    /// finding about the play anchored further down.
    pub noqa_line: Option<u32>,
    /// A mechanical repair, when the rule can describe one that is
    /// unambiguously correct. Most rules cannot: knowing a task should be
    /// named says nothing about what to name it.
    pub fix: Option<Fix>,
}

/// Collector passed to rules while checking one file.
pub struct Ctx<'a> {
    pub file: &'a LintFile<'a>,
    findings: Vec<Finding>,
    /// The task or play currently being checked, if any — see
    /// [`Ctx::enter_scope`].
    scope: Option<Span>,
    /// See [`Finding::noqa_line`] and [`Ctx::enter_play`].
    line: Option<u32>,
    /// See [`Ctx::flag_file`].
    flagged: bool,
}

impl<'a> Ctx<'a> {
    pub fn new(file: &'a LintFile<'a>) -> Self {
        Ctx {
            file,
            findings: Vec::new(),
            scope: None,
            line: None,
            flagged: false,
        }
    }

    /// Set the task/play whose findings are about to be collected, so
    /// they inherit its full line range for noqa purposes rather than
    /// just the finding's own anchor line. The runner calls this
    /// immediately before each `check_task`/`check_play` invocation and
    /// clears it again with `None` afterward.
    ///
    /// This is what makes a `# noqa` on a task's `name:` line suppress a
    /// finding several lines later inside the same task, matching
    /// ansible-lint's own model: it collects every noqa comment anywhere
    /// within a task's YAML node and applies the union to the whole task
    /// (`_get_rule_skips_from_yaml` in `skip_utils.py`), not just to
    /// whichever line a finding happens to be anchored at. Line-anchored
    /// matching alone made alint report real, upstream-silenced findings
    /// as unexplained extras — noticed via `# noqa: no-changed-when` on
    /// a task's name line, several lines above the command it silenced.
    pub fn enter_scope(&mut self, span: Option<Span>) {
        self.scope = span;
        self.line = None;
    }

    /// The play about to be checked. Its findings answer to a `# noqa` on
    /// their own line or on the play's first line — the line upstream
    /// reports play findings at — but not to one anywhere in the play: a
    /// play holds tasks, and a directive on one of them is not about the
    /// play.
    pub fn enter_play(&mut self, first_line: u32) {
        self.scope = None;
        self.line = Some(first_line);
    }

    pub fn report(&mut self, id: &'static str, span: Span, message: impl Into<String>) {
        self.findings.push(Finding {
            id,
            message: message.into(),
            noqa_scope: self.scope.unwrap_or_else(|| Span::point(span.start)),
            noqa_line: self.line,
            span,
            fix: None,
        });
    }

    /// Report a finding together with a mechanical repair for it.
    ///
    /// `fix` is an `Option` because whether a repair is safe is often a
    /// property of the individual finding rather than of the rule: `fqcn`
    /// can rewrite `apt:` to `ansible.builtin.apt:`, but the same rule
    /// firing on an `action:` mapping has no token to rewrite.
    pub fn report_fix(
        &mut self,
        id: &'static str,
        span: Span,
        message: impl Into<String>,
        fix: Option<Fix>,
    ) {
        self.findings.push(Finding {
            id,
            message: message.into(),
            noqa_scope: self.scope.unwrap_or_else(|| Span::point(span.start)),
            noqa_line: self.line,
            span,
            fix,
        });
    }

    /// Drop findings the current rule has already reported that `keep`
    /// rejects. The runner drains findings after every rule, so this only
    /// ever sees the calling rule's own — which is what lets a rule apply
    /// a suppression syntax of its own (yamllint's `# yamllint disable`)
    /// once, after reporting, instead of at every report site.
    pub fn retain_findings(&mut self, keep: impl FnMut(&Finding) -> bool) {
        self.findings.retain(keep);
    }

    /// Note something about the file for the current rule's later hooks:
    /// `check_file` runs before a rule's `check_play`/`check_task` on the
    /// same file, and rules are stateless. (`schema` uses it to skip its
    /// per-task checks on a file that failed validation, as upstream
    /// does.) Cleared when the runner moves on to the next rule.
    pub fn flag_file(&mut self) {
        self.flagged = true;
    }

    /// Whether the current rule called [`Ctx::flag_file`] on this file.
    pub fn file_flagged(&self) -> bool {
        self.flagged
    }

    /// Drain findings accumulated since the last call (the runner calls
    /// this after each rule so findings can be attributed to it).
    pub fn take_findings(&mut self) -> Vec<Finding> {
        self.flagged = false;
        std::mem::take(&mut self.findings)
    }
}

/// A lint rule. Default method bodies are no-ops so each rule implements
/// only the hooks it needs; the runner extracts plays/tasks once per file
/// and fans them out to every active rule.
pub trait Rule: Sync {
    /// Base id, e.g. `name` (variants like `name[missing]` share it).
    fn id(&self) -> &'static str;

    fn description(&self) -> &'static str;

    /// Weakest profile that includes this rule. `None` marks an opt-in
    /// rule, enabled through `enable_list` — or by `--extra`, when
    /// [`Rule::in_extras`] says so.
    fn profile(&self) -> Option<Profile> {
        Some(Profile::Basic)
    }

    /// Whether `--extra` turns this opt-in rule on.
    ///
    /// `--extra` is for checks that are good practice by Ansible's or
    /// YAML's own rules but that ansible-lint does not make — a keyword
    /// holding the wrong type, say. It is not for project *policies*:
    /// `only-builtins` ("use nothing outside ansible.builtin") or a
    /// house style like `empty-string-compare` are choices a project
    /// makes, so those stay off until its `enable_list` names them, even
    /// under `--extra` and in the editor.
    fn in_extras(&self) -> bool {
        false
    }

    fn tags(&self) -> &'static [&'static str] {
        &[]
    }

    /// Called once for the whole file, however many YAML documents it
    /// contains. Only `file.content`/`file.load_warnings` are meaningful
    /// here (`file.root`/`file.kind` reflect just the first document) —
    /// this hook is for text-level checks like [`yaml_rules`].
    fn check_file(&self, _file: &LintFile, _ctx: &mut Ctx) {}

    /// Called once per YAML document in the file, with `file.root`/
    /// `file.kind` scoped to that document. Use this for AST-based
    /// file-level checks (e.g. `var-naming` scanning a vars-file document).
    fn check_document(&self, _file: &LintFile, _ctx: &mut Ctx) {}

    fn check_play(&self, _play: &Play, _ctx: &mut Ctx) {}
    fn check_task(&self, _task: &Task, _ctx: &mut Ctx) {}
}

/// All rules, in the order they run. Order does not affect output
/// (violations are sorted by position afterwards).
pub static REGISTRY: &[&dyn Rule] = &[
    &yaml_rules::YamlRule,
    &syntax_check::SyntaxCheckRule,
    &name::NameRule,
    &fqcn::FqcnRule,
    &commands::NoFreeFormRule,
    &commands::CommandInsteadOfShellRule,
    &commands::CommandInsteadOfModuleRule,
    &commands::InlineEnvVarRule,
    &commands::NoChangedWhenRule,
    &commands::RiskyShellPipeRule,
    &permissions::RiskyFilePermissionsRule,
    &permissions::RiskyOctalRule,
    &misc::DeprecatedLocalActionRule,
    &deprecated_bare_vars::DeprecatedBareVarsRule,
    &deprecated_module::DeprecatedModuleRule,
    &misc::IgnoreErrorsRule,
    &misc::PackageLatestRule,
    &misc::LatestRule,
    &misc::PartialBecomeRule,
    &misc::NoRelativePathsRule,
    &misc::LiteralCompareRule,
    &misc::EmptyStringCompareRule,
    &misc::NoJinjaWhenRule,
    &misc::KeyOrderRule,
    &misc::NoHandlerRule,
    &misc::RunOnceRule,
    &misc::OnlyBuiltinsRule,
    &jinja::JinjaSpacingRule,
    &vars::VarNamingRule,
    &args::ArgsRule,
    &keyword::KeywordRule,
    &galaxy::GalaxyRule,
    &meta::MetaRuntimeRule,
    &meta_no_tags::MetaNoTagsRule,
    &schema::SchemaRule,
    &role_name::RoleNameRule,
    &role_not_found::RoleNotFoundRule,
    &upstream_basics::NoTabsRule,
    &upstream_basics::PlaybookExtensionRule,
    &upstream_basics::AvoidImplicitRule,
    &upstream_basics::MetaIncorrectRule,
    &upstream_basics::MetaVideoLinksRule,
    &structure::ComplexityRule,
    &structure::LoopVarPrefixRule,
    &structure::SanityRule,
    &opt_in::NoSameOwnerRule,
    &opt_in::NoPromptingRule,
    &opt_in::NoLogPasswordRule,
    &opt_in::GalaxyVersionIncorrectRule,
    &opt_in::JinjaTemplateExtensionRule,
    &opt_in::RoleArgumentSpecRule,
    &event_query::EventQueryRule,
];

/// Rules active under the given profile/enable_list selection, plus the
/// opt-in rules `--extra` covers when `extra_checks` is set.
pub fn active_rules(
    profile: Option<Profile>,
    extra_checks: bool,
    is_enabled_extra: impl Fn(&str, &[&str]) -> bool,
) -> Vec<&'static dyn Rule> {
    REGISTRY
        .iter()
        .copied()
        .filter(|rule| {
            let by_profile = match (profile, rule.profile()) {
                // No profile selected: every stable rule runs.
                (None, Some(_)) => true,
                (Some(selected), Some(needed)) => needed <= selected,
                // Opt-in rules need an explicit enable.
                (_, None) => false,
            };
            by_profile
                || (extra_checks && rule.in_extras())
                || is_enabled_extra(rule.id(), rule.tags())
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod testutil {
    //! Shared helper for rule unit tests: lint a snippet through the full
    //! per-file pipeline and return `(full_id, line)` pairs.

    use std::path::PathBuf;
    use std::sync::{Arc, OnceLock};

    use crate::ansible::collections::Collections;
    use crate::config::Config;
    use crate::runner::lint_source;

    /// A stand-in for ansible-core and an installed collection:
    /// hand-written fixture modules under `tests/fixtures/ansible_core`
    /// and the one-module `acme.tools` under `tests/fixtures/collections`,
    /// declaring just what the tests rely on — so `args` and `fqcn` are
    /// tested without depending on what is installed on the machine
    /// running them.
    pub fn fixture_collections() -> Arc<Collections> {
        static FIXTURE: OnceLock<Arc<Collections>> = OnceLock::new();
        FIXTURE
            .get_or_init(|| {
                let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
                Arc::new(Collections::in_roots(
                    vec![fixtures.join("collections")],
                    Some(fixtures.join("ansible_core/ansible")),
                ))
            })
            .clone()
    }

    /// The default config, with the fixture ansible-core.
    pub fn default_config() -> Config {
        Config {
            collections: Some(fixture_collections()),
            ..Config::default()
        }
    }

    pub fn lint(path: &str, src: &str) -> Vec<(String, u32)> {
        lint_with_config(path, src, &default_config())
    }

    pub fn lint_with_config(path: &str, src: &str, config: &Config) -> Vec<(String, u32)> {
        lint_source(path, src, config, super::REGISTRY)
            .into_iter()
            .map(|v| (v.rule.to_string(), v.span.start.line))
            .collect()
    }

    /// Each finding's rule and message, for tests about the wording.
    pub fn lint_messages(path: &str, src: &str, config: &Config) -> Vec<(String, String)> {
        lint_source(path, src, config, super::REGISTRY)
            .into_iter()
            .map(|v| (v.rule.to_string(), v.message))
            .collect()
    }

    /// Lint as ansible-lint 6.x would.
    pub fn lint_as_v6(path: &str, src: &str) -> Vec<(String, u32)> {
        let config = Config {
            upstream: crate::upstream::Upstream::V6,
            ..default_config()
        };
        lint_with_config(path, src, &config)
    }

    /// Lint a snippet as a role tasks file.
    pub fn lint_tasks(src: &str) -> Vec<(String, u32)> {
        lint("roles/test/tasks/main.yml", src)
    }

    /// The same, with the checks ansible-lint has no equivalent of
    /// turned on (`--extra`).
    pub fn lint_tasks_with_extras(src: &str) -> Vec<(String, u32)> {
        let config = Config {
            extra_checks: true,
            ..default_config()
        };
        lint_with_config("roles/test/tasks/main.yml", src, &config)
    }

    pub fn has_rule(results: &[(String, u32)], id: &str) -> bool {
        results.iter().any(|(rid, _)| rid == id)
    }
}
