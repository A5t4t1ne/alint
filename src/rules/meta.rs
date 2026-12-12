//! `meta-runtime` — a collection's `meta/runtime.yml` must ask for a
//! version of ansible-core that still exists.
//!
//! `requires_ansible` is what stops a collection being installed into an
//! interpreter it cannot work on. A stale floor (`>=2.9`) silently claims
//! support for releases that reached end of life years ago, and a
//! malformed one is worse: pip's requirement parser rejects the whole
//! specifier, so the constraint is not loosened but ignored.

use crate::ansible::{FileKind, LintFile};
use crate::config::Profile;
use crate::rules::{Ctx, Rule};

/// ansible-core branches still receiving fixes, newest last. Hard-coded
/// rather than derived, exactly as ansible-lint does it — there is no
/// offline way to ask which branches upstream still supports.
///
/// This list ages. When it does, the rule starts asking for versions
/// that are themselves out of support, which is why
/// `supported_ansible_also` exists in the config: a project can name a
/// newer branch without waiting for alint to be updated.
///
/// The trailing dot is load-bearing and matches upstream: the check is a
/// substring test, so `>=2.19` does *not* satisfy `"2.19."` while
/// `>=2.19.0` does. That reads like a bug until you notice it is also
/// the advice — a floor without a patch level is ambiguous about which
/// 2.19 it means. Removing the dot here would silently diverge from
/// ansible-lint on real collections, so it stays.
pub const SUPPORTED_ANSIBLE: &[&str] = &["2.15.", "2.16.", "2.17.", "2.18.", "2.19."];

/// ansible-lint 6.x's list, which `supported_ansible_also` could not
/// extend yet: that key came with 24.6.
const V6_SUPPORTED_ANSIBLE: &[&str] = &["2.14.", "2.15.", "2.16."];

/// ansible-lint 24.x's list; 2.18 and 2.19 joined in 25.x.
const V24_SUPPORTED_ANSIBLE: &[&str] = &["2.15.", "2.16.", "2.17."];

pub struct MetaRuntimeRule;

impl Rule for MetaRuntimeRule {
    fn id(&self) -> &'static str {
        "meta-runtime"
    }

    fn description(&self) -> &'static str {
        "requires_ansible must refer to a supported ansible-core version"
    }

    fn profile(&self) -> Option<Profile> {
        Some(Profile::Basic)
    }

    fn tags(&self) -> &'static [&'static str] {
        &["metadata"]
    }

    fn check_document(&self, file: &LintFile, ctx: &mut Ctx) {
        if file.kind != FileKind::MetaRuntime {
            return;
        }
        let Some(requires) = file.root.and_then(|root| root.entry("requires_ansible")) else {
            return;
        };
        let (key, value) = requires;
        // A non-string (or empty) value is left to the schema: this rule
        // has nothing useful to say about `requires_ansible: {}`.
        let Some(spec) = value.as_str().filter(|s| !s.is_empty()) else {
            return;
        };

        let (listed, also): (&[&str], &[String]) = match ctx.file.upstream {
            crate::upstream::Upstream::V6 => (V6_SUPPORTED_ANSIBLE, &[]),
            crate::upstream::Upstream::V24 => {
                (V24_SUPPORTED_ANSIBLE, ctx.file.supported_ansible_also)
            }
            crate::upstream::Upstream::V25 | crate::upstream::Upstream::Latest => {
                (SUPPORTED_ANSIBLE, ctx.file.supported_ansible_also)
            }
        };
        let supported = listed
            .iter()
            .copied()
            .chain(also.iter().map(String::as_str));
        if !supported.into_iter().any(|version| spec.contains(version)) {
            let wanted: Vec<String> = listed
                .iter()
                .map(|version| format!(">={version}0"))
                .collect();
            ctx.report(
                "meta-runtime[unsupported-version]",
                key.span,
                format!(
                    "`requires_ansible` must refer to a currently supported version such as: {}",
                    wanted.join(", ")
                ),
            );
        }

        if !is_valid_specifier_set(spec) {
            ctx.report(
                "meta-runtime[invalid-version]",
                value.span,
                format!("`requires_ansible` is not a valid requirement specification (`{spec}`)"),
            );
        }
    }
}

/// Whether `text` parses as a PEP 440 version specifier set, which is
/// what pip and ansible-galaxy hand `requires_ansible` to.
///
/// Deliberately lenient about the version itself. Rejecting a valid but
/// exotic version (an epoch, a local segment, a release candidate) would
/// be a false positive on a file that installs perfectly well, while the
/// mistakes that actually happen here — a bare `2.15`, prose, two
/// clauses separated by a space instead of a comma — are all caught by
/// requiring a comparison operator followed by something that starts
/// like a version.
fn is_valid_specifier_set(text: &str) -> bool {
    text.split(',').all(|clause| {
        let clause = clause.trim();
        // A trailing comma leaves an empty clause, which pip accepts.
        clause.is_empty() || is_valid_specifier(clause)
    })
}

fn is_valid_specifier(clause: &str) -> bool {
    // Longest first: `==` would otherwise shadow `===`.
    const OPERATORS: [&str; 8] = ["===", "==", "!=", "~=", "<=", ">=", "<", ">"];
    let Some(operator) = OPERATORS.iter().find(|op| clause.starts_with(**op)) else {
        return false;
    };
    let version = clause[operator.len()..].trim();
    if version.is_empty() {
        return false;
    }
    // `===` is arbitrary equality against an opaque string.
    if *operator == "===" {
        return !version.contains(char::is_whitespace);
    }
    let digits = version.strip_prefix('v').unwrap_or(version);
    digits.starts_with(|c: char| c.is_ascii_digit()) && version.chars().all(is_version_char)
}

fn is_version_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '*' | '+' | '-' | '_' | '!')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::testutil::{has_rule, lint};

    const PATH: &str = "meta/runtime.yml";

    #[test]
    fn an_end_of_life_floor_is_reported() {
        let results = lint(PATH, "---\nrequires_ansible: \">=2.9.10\"\n");
        assert!(has_rule(&results, "meta-runtime[unsupported-version]"));
        assert!(!has_rule(&results, "meta-runtime[invalid-version]"));
    }

    #[test]
    fn a_supported_floor_passes() {
        for spec in [">=2.15.0", ">=2.16.0,<2.20.0", ">= 2.19.0"] {
            let results = lint(PATH, &format!("---\nrequires_ansible: \"{spec}\"\n"));
            assert!(
                !results.iter().any(|(id, _)| id.starts_with("meta-runtime")),
                "{spec} should be accepted, got {results:?}"
            );
        }
    }

    #[test]
    fn a_malformed_specifier_is_reported() {
        // Supported version, but no operator: pip rejects the whole spec.
        let results = lint(PATH, "---\nrequires_ansible: \"2.15.0\"\n");
        assert!(has_rule(&results, "meta-runtime[invalid-version]"));
    }

    #[test]
    fn only_meta_runtime_files_are_checked() {
        let results = lint("meta/main.yml", "---\nrequires_ansible: \">=2.9\"\n");
        assert!(!results.iter().any(|(id, _)| id.starts_with("meta-runtime")));
    }

    #[test]
    fn specifier_grammar_matches_pep440() {
        for valid in [
            ">=2.9.10",
            ">=2.15",
            ">= 2.15, <2.20",
            "~=2.15.0",
            "==2.15.*",
            ">2.15,",
            "",
            "===anything",
            ">=1!2.0",
            ">=2.0.0rc1+local",
        ] {
            assert!(is_valid_specifier_set(valid), "{valid} should be valid");
        }
        for invalid in ["2.15", "x", ">=abc", ">=2.15 <2.16", ">=", "> =2.15"] {
            assert!(
                !is_valid_specifier_set(invalid),
                "{invalid} should be invalid"
            );
        }
    }
}
