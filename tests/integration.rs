//! End-to-end tests over the demo project: full pipeline from file
//! content to filtered violations, exactly as the binary drives it.

use std::path::PathBuf;

use alint::config::{Config, Profile};
use alint::discovery::discover;
use alint::rules::{active_rules, REGISTRY};
use alint::runner::{lint_files, lint_source};

fn demo_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("demo")
}

fn lint_demo(config: &Config) -> alint::runner::Summary {
    let rules = active_rules(config.profile, |id, tags| {
        config.is_enabled_extra(id, id, tags)
    });
    let candidates = discover(&[demo_dir()], &config.exclude_paths);
    assert_eq!(candidates.len(), 3, "expected exactly the three demo files");
    lint_files(candidates, config, &rules)
}

#[test]
fn demo_project_produces_expected_findings() {
    let summary = lint_demo(&Config::default());
    let rules_hit: Vec<&str> = summary.violations.iter().map(|v| v.rule).collect();

    // The seeded playbook must trip each of these.
    for expected in [
        "name[play]",
        "name[missing]",
        "name[casing]",
        "name[template]",
        "fqcn[action-core]",
        "package-latest",
        "partial-become",
        "risky-shell-pipe",
        "jinja[spacing]",
        "var-naming[pattern]",
        "command-instead-of-module",
        "ignore-errors",
        "risky-file-permissions",
        "no-relative-paths",
        "literal-compare",
        "deprecated-local-action",
        "latest[git]",
        "key-order[task]",
        "no-changed-when",
    ] {
        assert!(
            rules_hit.contains(&expected),
            "expected a {expected} finding; got {rules_hit:?}"
        );
    }

    // The clean playbook must contribute nothing.
    assert!(
        summary
            .violations
            .iter()
            .all(|v| !v.path.ends_with("clean-playbook.yml")),
        "clean-playbook.yml should have no findings"
    );

    // Violations must be sorted by (path, line, col).
    let keys: Vec<_> = summary.violations.iter().map(|v| v.sort_key()).collect();
    let mut sorted = keys.clone();
    sorted.sort();
    assert_eq!(keys, sorted);
}

#[test]
fn min_profile_runs_no_stable_rules() {
    let config = Config {
        profile: Some(Profile::Min),
        ..Config::default()
    };
    let summary = lint_demo(&config);
    assert!(
        summary.violations.is_empty(),
        "min profile should be quiet on parseable files, got {:?}",
        summary
            .violations
            .iter()
            .map(|v| v.rule)
            .collect::<Vec<_>>()
    );
}

#[test]
fn basic_profile_excludes_safety_rules() {
    let config = Config {
        profile: Some(Profile::Basic),
        ..Config::default()
    };
    let summary = lint_demo(&config);
    let rules_hit: Vec<&str> = summary.violations.iter().map(|v| v.rule).collect();
    assert!(rules_hit.contains(&"name[missing]"));
    assert!(
        !rules_hit.iter().any(|r| r.starts_with("latest")),
        "safety-profile rules must not run under basic"
    );
}

#[test]
fn exclude_paths_prunes_files() {
    let config = Config {
        exclude_paths: vec!["demo/roles".into()],
        ..Config::default()
    };
    // Discover manually: candidate count differs from lint_demo's assert.
    let rules = active_rules(config.profile, |_, _| false);
    let candidates = discover(&[PathBuf::from("demo")], &config.exclude_paths);
    // Depending on CWD the rel path may not start with demo/; only check
    // when it does (cargo test runs from the manifest dir, so it does).
    if std::env::current_dir()
        .map(|d| d.join("demo").is_dir())
        .unwrap_or(false)
    {
        assert_eq!(candidates.len(), 2);
    }
    let _ = lint_files(candidates, &config, &rules);
}

#[test]
fn severity_mapping_respects_warn_list_end_to_end() {
    let config = Config {
        warn_list: vec!["experimental".into(), "fqcn".into()],
        ..Config::default()
    };
    let out = lint_source(
        "roles/r/tasks/main.yml",
        "---\n- name: T\n  ping:\n",
        &config,
        REGISTRY,
    );
    assert!(out
        .iter()
        .filter(|v| v.rule.starts_with("fqcn"))
        .all(|v| v.severity == alint::violation::Severity::Warning));
}

// ---- checks that need a real directory ---------------------------------

/// `galaxy[no-changelog]` and `galaxy[no-runtime]` are statements about a
/// collection's *layout*, so they are the only findings in alint that
/// depend on files other than the one being linted. That makes them the
/// only ones worth driving through a real directory.
#[test]
fn collection_layout_checks_read_the_directory() {
    let dir = std::env::temp_dir().join(format!("alint-galaxy-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = "---\nnamespace: acme\nname: infra\nversion: 1.0.0\nrepository: https://example.com/acme/infra\nlicense: MIT\ntags:\n  - linux\n";
    std::fs::write(dir.join("galaxy.yml"), manifest).unwrap();

    let config = Config::default();
    let rules = active_rules(None, |_, _| false);
    let hit = |summary: &alint::runner::Summary, id: &str| {
        summary.violations.iter().any(|v| v.rule == id)
    };

    let candidates = discover(std::slice::from_ref(&dir), &[]);
    let bare = lint_files(candidates, &config, &rules);
    assert!(hit(&bare, "galaxy[no-changelog]"), "{:?}", rules_of(&bare));
    assert!(hit(&bare, "galaxy[no-runtime]"), "{:?}", rules_of(&bare));

    // Same manifest, complete collection: both findings go away.
    std::fs::create_dir_all(dir.join("meta")).unwrap();
    std::fs::write(
        dir.join("meta/runtime.yml"),
        "---\nrequires_ansible: \">=2.19.0\"\n",
    )
    .unwrap();
    std::fs::write(dir.join("CHANGELOG.md"), "# Changelog\n").unwrap();
    let complete = lint_files(discover(std::slice::from_ref(&dir), &[]), &config, &rules);
    assert!(
        !complete
            .violations
            .iter()
            .any(|v| v.rule.starts_with("galaxy")),
        "{:?}",
        rules_of(&complete)
    );

    // And without a directory to consult, they stay silent rather than
    // claiming a file is missing that may well be there.
    let buffer = lint_source("galaxy.yml", manifest, &config, REGISTRY);
    assert!(!buffer.iter().any(|v| v.rule.starts_with("galaxy")));

    std::fs::remove_dir_all(&dir).ok();
}

fn rules_of(summary: &alint::runner::Summary) -> Vec<&str> {
    summary.violations.iter().map(|v| v.rule).collect()
}
