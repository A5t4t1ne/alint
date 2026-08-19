//! The lint result type shared by the runner and all output formats.

use std::sync::Arc;

use crate::fix::Fix;
use crate::yaml::Span;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    /// Reported but does not affect the exit code.
    Warning,
    /// Fails the run (exit code 2).
    Error,
}

impl Severity {
    pub fn label(self) -> &'static str {
        match self {
            Severity::Warning => "warning",
            Severity::Error => "error",
        }
    }
}

#[derive(Debug)]
pub struct Violation {
    /// Full rule id, e.g. `name[missing]`. Always a static string: every
    /// id is known at compile time, so violations never allocate for it.
    pub rule: &'static str,
    pub severity: Severity,
    pub message: String,
    /// File path shared between all violations of one file.
    pub path: Arc<str>,
    pub span: Span,
    /// Set when the rule could describe an unambiguous repair; consumed
    /// by `--fix` and offered by the language server as a code action.
    pub fix: Option<Fix>,
}

impl Violation {
    /// Sort key giving deterministic output: by file, then position, then rule.
    pub fn sort_key(&self) -> (&str, u32, u32, &str) {
        (
            &self.path,
            self.span.start.line,
            self.span.start.col,
            self.rule,
        )
    }
}
