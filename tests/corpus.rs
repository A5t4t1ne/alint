//! The edge-case corpus (`tests/corpus`): every finding alint makes on
//! it, checked against `tests/corpus/expected.txt`.
//!
//! The corpus is linted the way the binary lints a project — its own
//! `.ansible-lint`, a directory walk, every rule the default profile
//! runs — but against the test fixtures (`tests/fixtures`) instead of
//! whatever ansible is installed, so the result is the same on every
//! machine. How alint compares with ansible-lint on the same corpus is
//! `scripts/corpus-compare.py`'s job.
//!
//! It is linted five ways: as the latest ansible-lint would see it
//! (`expected.txt`), as 25.x and 24.x would (`expected-25.12.2.txt`,
//! `expected-24.12.2.txt`), as 6.x would (`expected-6.22.2.txt`),
//! and as 6.x would with the files that fail its syntax check excluded
//! (`-c .ansible-lint-clean`, `expected-6.22.2-clean.txt`) — 6.x reports
//! nothing but those failures while one exists anywhere in the project,
//! which alint does not copy, so the clean corpus is where the two can be
//! compared rule by rule.
//!
//! After a deliberate change, regenerate the expectations and review them:
//!
//! ```text
//! ALINT_BLESS=1 cargo test --test corpus
//! git diff tests/corpus/expected*.txt
//! ```

use std::path::PathBuf;
use std::sync::Arc;

use alint::ansible::collections::Collections;
use alint::config::{discover_yamllint, load_config, load_yamllint};
use alint::discovery::discover_in;
use alint::rules::active_rules;
use alint::runner::lint_files;
use alint::upstream::Upstream;

const CORPUS: &str = "tests/corpus";

fn findings(upstream: Upstream, config_name: &str) -> String {
    // Not the ANSIBLE_* variables, roles or config of the machine running
    // the test: see `alint::env`.
    alint::env::isolate();
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let corpus = manifest.join(CORPUS);
    let mut config = load_config(&corpus.join(config_name)).expect("the corpus config loads");
    config.upstream = upstream;
    if let Some(path) = discover_yamllint(&corpus) {
        config.yamllint = load_yamllint(&path).expect("the corpus .yamllint loads");
    }
    let fixtures = manifest.join("tests/fixtures");
    // No JSON schemas: the fixture ones are stand-ins too small to say
    // anything about real files, and the validator has its own tests.
    config.collections = Some(Arc::new(Collections::in_roots(
        vec![fixtures.join("collections")],
        Some(fixtures.join("ansible_core/ansible")),
    )));
    let rules = active_rules(config.profile, config.extra_checks, |id, tags| {
        config.is_enabled_extra(id, id, tags)
    });
    // Relative paths, so that the output does not depend on where the
    // checkout is.
    let candidates = discover_in(
        &corpus,
        &[PathBuf::from(CORPUS)],
        &config.exclude_paths,
        false,
    );
    let summary = lint_files(candidates, &config, &rules);
    let prefix = format!("{CORPUS}/");
    let mut out = String::new();
    for v in &summary.violations {
        let path = v.path.strip_prefix(&prefix).unwrap_or(&v.path);
        out.push_str(&format!(
            "{path}:{}:{}: {} {}\n",
            v.span.start.line,
            v.span.start.col + 1,
            v.rule,
            v.message
        ));
    }
    out
}

#[test]
fn the_corpus_produces_the_expected_findings() {
    check(Upstream::Latest, ".ansible-lint", "expected.txt");
}

#[test]
fn the_corpus_as_ansible_lint_24_sees_it() {
    check(Upstream::V24, ".ansible-lint", "expected-24.12.2.txt");
}

#[test]
fn the_corpus_as_ansible_lint_25_sees_it() {
    check(Upstream::V25, ".ansible-lint", "expected-25.12.2.txt");
}

#[test]
fn the_corpus_as_ansible_lint_6_sees_it() {
    check(Upstream::V6, ".ansible-lint", "expected-6.22.2.txt");
}

#[test]
fn the_corpus_without_syntax_errors_as_ansible_lint_6_sees_it() {
    check(
        Upstream::V6,
        ".ansible-lint-clean",
        "expected-6.22.2-clean.txt",
    );
}

fn check(upstream: Upstream, config_name: &str, expected_name: &str) {
    let actual = findings(upstream, config_name);
    let expected_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(CORPUS)
        .join(expected_name);
    if std::env::var_os("ALINT_BLESS").is_some() {
        std::fs::write(&expected_path, &actual).expect("expected.txt is writable");
        return;
    }
    let expected = std::fs::read_to_string(&expected_path).unwrap_or_default();
    if actual != expected {
        let actual_lines: Vec<&str> = actual.lines().collect();
        let expected_lines: Vec<&str> = expected.lines().collect();
        let mut report = String::new();
        for line in &expected_lines {
            if !actual_lines.contains(line) {
                report.push_str(&format!("- {line}\n"));
            }
        }
        for line in &actual_lines {
            if !expected_lines.contains(line) {
                report.push_str(&format!("+ {line}\n"));
            }
        }
        panic!(
            "the corpus findings in {expected_name} changed (- expected, + now); if that \
             is intended, rerun with ALINT_BLESS=1 and review the diff:\n{report}"
        );
    }
}
