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
mod fqcn;
mod galaxy;
mod jinja;
mod keyword;
mod meta;
mod misc;
mod name;
mod permissions;
mod vars;
mod yaml_rules;

/// A finding as produced by a rule, before config filtering assigns a
/// severity and file path.
pub struct Finding {
    pub id: &'static str,
    pub message: String,
    pub span: Span,
    /// A mechanical repair, when the rule can describe one that is
    /// unambiguously correct. Most rules cannot: knowing a task should be
    /// named says nothing about what to name it.
    pub fix: Option<Fix>,
}

/// Collector passed to rules while checking one file.
pub struct Ctx<'a> {
    pub file: &'a LintFile<'a>,
    findings: Vec<Finding>,
}

impl<'a> Ctx<'a> {
    pub fn new(file: &'a LintFile<'a>) -> Self {
        Ctx {
            file,
            findings: Vec::new(),
        }
    }

    pub fn report(&mut self, id: &'static str, span: Span, message: impl Into<String>) {
        self.findings.push(Finding {
            id,
            message: message.into(),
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
            span,
            fix,
        });
    }

    /// Drain findings accumulated since the last call (the runner calls
    /// this after each rule so findings can be attributed to it).
    pub fn take_findings(&mut self) -> Vec<Finding> {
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
    /// rule, enabled only through `enable_list`.
    fn profile(&self) -> Option<Profile> {
        Some(Profile::Basic)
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
];

/// Rules active under the given profile/enable_list selection.
pub fn active_rules(
    profile: Option<Profile>,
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
            by_profile || is_enabled_extra(rule.id(), rule.tags())
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod testutil {
    //! Shared helper for rule unit tests: lint a snippet through the full
    //! per-file pipeline and return `(full_id, line)` pairs.

    use crate::config::Config;
    use crate::runner::lint_source;

    pub fn lint(path: &str, src: &str) -> Vec<(String, u32)> {
        lint_with_config(path, src, &Config::default())
    }

    pub fn lint_with_config(path: &str, src: &str, config: &Config) -> Vec<(String, u32)> {
        lint_source(path, src, config, super::REGISTRY)
            .into_iter()
            .map(|v| (v.rule.to_string(), v.span.start.line))
            .collect()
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
            ..Config::default()
        };
        lint_with_config("roles/test/tasks/main.yml", src, &config)
    }

    pub fn has_rule(results: &[(String, u32)], id: &str) -> bool {
        results.iter().any(|(rid, _)| rid == id)
    }
}
