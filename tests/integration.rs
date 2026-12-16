//! End-to-end tests over the demo project: full pipeline from file
//! content to filtered violations, exactly as the binary drives it.
//!
//! A test that lints files calls [`alint::env::isolate`] first (the
//! helpers below do), so that the `ANSIBLE_*` variables, roles and
//! config of the machine running it cannot change what it finds.

use std::path::PathBuf;

use alint::config::{Config, Profile};
use alint::discovery::discover;
use alint::rules::{active_rules, REGISTRY};
use alint::runner::{lint_files, lint_source};

fn demo_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("demo")
}

fn lint_demo(config: &Config) -> alint::runner::Summary {
    alint::env::isolate();
    let rules = active_rules(config.profile, config.extra_checks, |id, tags| {
        config.is_enabled_extra(id, id, tags)
    });
    let candidates = discover(&[demo_dir()], &config.exclude_paths, false);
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
        "partial-become[task]",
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
    alint::env::isolate();
    let config = Config {
        exclude_paths: vec!["demo/roles".into()],
        ..Config::default()
    };
    // Discover manually: candidate count differs from lint_demo's assert.
    let rules = active_rules(config.profile, false, |_, _| false);
    let candidates = discover(&[PathBuf::from("demo")], &config.exclude_paths, false);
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
    alint::env::isolate();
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
    alint::env::isolate();
    let dir = std::env::temp_dir().join(format!("alint-galaxy-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = "---\nnamespace: acme\nname: infra\nversion: 1.0.0\nrepository: https://example.com/acme/infra\nlicense: MIT\ntags:\n  - linux\n";
    std::fs::write(dir.join("galaxy.yml"), manifest).unwrap();

    let config = Config::default();
    let rules = active_rules(None, false, |_, _| false);
    let hit = |summary: &alint::runner::Summary, id: &str| {
        summary.violations.iter().any(|v| v.rule == id)
    };

    let candidates = discover(std::slice::from_ref(&dir), &[], false);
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
    let complete = lint_files(
        discover(std::slice::from_ref(&dir), &[], false),
        &config,
        &rules,
    );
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

// ---- parity of the *default* run with ansible-lint ----------------------

/// The default command line must not report anything ansible-lint cannot
/// report under any configuration, because the whole value of the tool is
/// that its output can be diffed against the reference implementation.
/// `keyword` is the one rule here with no upstream counterpart, so it is
/// opt-in; this pins that down against a careless profile assignment.
#[test]
fn the_only_upstream_less_rule_is_opt_in() {
    alint::env::isolate();
    let default_config = Config::default().merge_cli(None, &[], &[], &[]);
    let default_rules = active_rules(
        default_config.profile,
        default_config.extra_checks,
        |id, tags| default_config.is_enabled_extra(id, id, tags),
    );
    assert!(
        !default_rules.iter().any(|rule| rule.id() == "keyword"),
        "`keyword` has no ansible-lint equivalent and must stay opt-in"
    );

    // `--extra` turns on the opt-in rules that check Ansible's own rules.
    let extras = Config {
        extra_checks: true,
        ..Config::default()
    }
    .merge_cli(None, &[], &[], &[]);
    let extra_rules = active_rules(extras.profile, extras.extra_checks, |id, tags| {
        extras.is_enabled_extra(id, id, tags)
    });
    assert!(extra_rules.iter().any(|rule| rule.id() == "keyword"));
    // Project policies are not among them: `--extra` must not start
    // demanding builtins-only or a comparison style nobody chose.
    for policy in ["only-builtins", "empty-string-compare"] {
        assert!(
            !extra_rules.iter().any(|rule| rule.id() == policy),
            "`{policy}` is a project choice; only enable_list may turn it on"
        );
    }
    let chosen = Config {
        extra_checks: true,
        ..Config::default()
    }
    .merge_cli(None, &[], &[], &["only-builtins".to_string()]);
    let chosen_rules = active_rules(chosen.profile, chosen.extra_checks, |id, tags| {
        chosen.is_enabled_extra(id, id, tags)
    });
    assert!(chosen_rules.iter().any(|rule| rule.id() == "only-builtins"));

    // ...and so does asking for it by name.
    let enabled = Config::default().merge_cli(None, &[], &[], &["keyword".to_string()]);
    let enabled_rules = active_rules(enabled.profile, enabled.extra_checks, |id, tags| {
        enabled.is_enabled_extra(id, id, tags)
    });
    assert!(enabled_rules.iter().any(|rule| rule.id() == "keyword"));

    let src = "- name: T\n  ansible.builtin.ping:\n  become: absolutely\n";
    let path = "roles/r/tasks/main.yml";
    assert!(lint_source(path, src, &default_config, &default_rules).is_empty());
    assert!(lint_source(path, src, &enabled, &enabled_rules)
        .iter()
        .any(|v| v.rule == "keyword[type]"));
}

/// Rules upstream tags `opt-in` stay out of a default run too, even
/// though ansible-lint has them: its default run would never report them.
#[test]
fn upstream_opt_in_rules_are_opt_in() {
    alint::env::isolate();
    let default_config = Config::default().merge_cli(None, &[], &[], &[]);
    let default_rules = active_rules(
        default_config.profile,
        default_config.extra_checks,
        |id, tags| default_config.is_enabled_extra(id, id, tags),
    );
    let src = "- name: T\n  ansible.builtin.ping:\n  when: x == \"\"\n";
    let path = "roles/r/tasks/main.yml";
    assert!(lint_source(path, src, &default_config, &default_rules).is_empty());

    let enabled =
        Config::default().merge_cli(None, &[], &[], &["empty-string-compare".to_string()]);
    let enabled_rules = active_rules(enabled.profile, enabled.extra_checks, |id, tags| {
        enabled.is_enabled_extra(id, id, tags)
    });
    assert!(lint_source(path, src, &enabled, &enabled_rules)
        .iter()
        .any(|v| v.rule == "empty-string-compare"));
}

/// `config` with builtin module specs read from the hand-written fixture
/// standing in for ansible-core (`tests/fixtures/ansible_core`), so these
/// tests do not depend on what the machine running them has installed.
fn with_fixture_core(config: Config) -> Config {
    alint::env::isolate();
    let core =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ansible_core/ansible");
    Config {
        collections: Some(std::sync::Arc::new(
            alint::ansible::collections::Collections::in_roots(Vec::new(), Some(core)),
        )),
        ..config
    }
}

/// `args` is `experimental` upstream, which puts it in the default
/// `warn_list` — so the same findings appear, but a run carrying only
/// those still passes. Getting this wrong is the difference between
/// "same findings" and "fails everyone's CI".
#[test]
fn argument_findings_are_warnings_under_the_default_config() {
    let config = with_fixture_core(Config::default()).merge_cli(None, &[], &[], &[]);
    let rules = active_rules(config.profile, config.extra_checks, |id, tags| {
        config.is_enabled_extra(id, id, tags)
    });
    let out = lint_source(
        "roles/r/tasks/main.yml",
        "- name: T\n  ansible.builtin.apt:\n    name: nginx\n    asdf: true\n",
        &config,
        &rules,
    );
    let finding = out
        .iter()
        .find(|v| v.rule == "args[unknown]")
        .expect("expected the unknown-parameter finding");
    assert_eq!(finding.severity, alint::violation::Severity::Warning);

    // A project that sets its own `warn_list` drops upstream's default
    // and gets errors instead — again, exactly as ansible-lint does.
    let strict = with_fixture_core(Config::default()).merge_cli(
        None,
        &[],
        &["yaml[line-length]".to_string()],
        &[],
    );
    let out = lint_source(
        "roles/r/tasks/main.yml",
        "- name: T\n  ansible.builtin.apt:\n    name: nginx\n    asdf: true\n",
        &strict,
        &rules,
    );
    let finding = out.iter().find(|v| v.rule == "args[unknown]").unwrap();
    assert_eq!(finding.severity, alint::violation::Severity::Error);
}

/// `role-not-found` (under `--extra`) looks for a role where Ansible
/// would: beside the file and above it, in an installed collection, and
/// among what a `requirements.yml` installs.
#[test]
fn roles_ansible_would_not_find_are_reported_under_extra() {
    alint::env::isolate();
    let dir = std::env::temp_dir().join(format!("alint-role-not-found-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    let write = |rel: &str, content: &str| {
        let path = dir.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    };
    let task = "---\n- name: T\n  ansible.builtin.debug:\n    msg: hi\n";
    write("roles/base/tasks/main.yml", task);
    write("roles/app/tasks/main.yml", task);
    write(
        "roles/app/meta/main.yml",
        "---\ndependencies:\n  - base\n  - gone_dep\n  - from_galaxy\n",
    );
    write(
        "roles/app/meta/requirements.yml",
        "---\n- src: https://example.com/x/from_galaxy.git\n",
    );
    write(
        "site.yml",
        "---\n- name: P\n  hosts: all\n  roles:\n    - app\n    - role: gone_play\n    - acme.tools.nope\n    - other.coll.role\n  \
         tasks:\n    - name: I\n      ansible.builtin.import_role:\n        name: gone_import\n    \
         - name: J\n      ansible.builtin.include_role:\n        name: \"{{ which }}\"\n",
    );

    let core =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ansible_core/ansible");
    let roots = vec![PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/collections")];
    let lint = |extra: bool| {
        let config = Config {
            extra_checks: extra,
            collections: Some(std::sync::Arc::new(
                alint::ansible::collections::Collections::in_roots(
                    roots.clone(),
                    Some(core.clone()),
                ),
            )),
            ..Config::default()
        }
        .merge_cli(None, &[], &[], &[]);
        let rules = active_rules(config.profile, config.extra_checks, |id, tags| {
            config.is_enabled_extra(id, id, tags)
        });
        let mut found: Vec<(String, u32)> = lint_files(
            discover(std::slice::from_ref(&dir), &[], false),
            &config,
            &rules,
        )
        .violations
        .into_iter()
        .filter(|v| v.rule == "role-not-found")
        .map(|v| {
            let rel = v.path.rsplit_once("alint-role-not-found-").unwrap().1;
            (
                rel.split_once('/').unwrap().1.to_string(),
                v.span.start.line,
            )
        })
        .collect();
        found.sort();
        found
    };
    let at = |path: &str, line: u32| (path.to_string(), line);
    assert_eq!(
        lint(true),
        vec![
            at("roles/app/meta/main.yml", 4),
            at("site.yml", 6),
            at("site.yml", 7),
            at("site.yml", 8),
            at("site.yml", 12),
        ]
    );
    assert!(lint(false).is_empty());
    std::fs::remove_dir_all(&dir).ok();
}
