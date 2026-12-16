//! End-to-end autofix tests.
//!
//! Autofix is the only feature that writes to a user's files, so these
//! lean on properties rather than examples: whatever the input, fixing
//! must converge, must not invent new findings, and must be idempotent.

use std::process::Command;

use alint::config::Config;
use alint::fix::{fix_source, unified_diff};
use alint::rules::{active_rules, REGISTRY};
use alint::runner::lint_source;
use alint::yaml::parse_str;

const PATH: &str = "roles/web/tasks/main.yml";

fn fix(src: &str) -> Option<String> {
    fix_at(PATH, src)
}

fn fix_at(path: &str, src: &str) -> Option<String> {
    let config = Config::default();
    fix_source(path, src, &config, REGISTRY).map(|fixed| fixed.content)
}

/// Fixing `src` leaves exactly `expected`, and nothing at all when they
/// are the same.
fn assert_fixed(path: &str, src: &str, expected: &str) {
    assert_eq!(
        fix_at(path, src).as_deref().unwrap_or(src),
        expected,
        "fixing:\n{src}"
    );
}

fn rules_hit(src: &str) -> Vec<String> {
    let config = Config::default();
    lint_source(PATH, src, &config, REGISTRY)
        .into_iter()
        .map(|v| v.rule.to_string())
        .collect()
}

/// Inputs exercised by the property tests below. Deliberately messy, and
/// deliberately including things no fix should touch.
const DIRTY: &[&str] = &[
    "---\n- name: Install\n  apt:\n    name: nginx\n",
    "- name: Ping\n  ping:\n",
    "---\n- name: Trailing   \n  ansible.builtin.ping:   \n",
    "---\n- name: No newline\n  ansible.builtin.ping:",
    "---\n- name: Legacy\n  ansible.legacy.copy:\n    src: a\n    dest: /b\n    mode: '0644'\n",
    // Nothing here is fixable: names and permissions need human choices.
    "---\n- ansible.builtin.file:\n    path: /x\n",
    // Action form: the module name is in the value, not the key.
    "---\n- name: Action form\n  action:\n    module: copy\n    dest: /b\n",
    "---\n- name: Local action\n  local_action: command echo hi\n  changed_when: false\n",
    // Multi-document.
    "---\n- name: One\n  apt:\n    name: a\n---\n- name: Two\n  yum:\n    name: b\n",
    // Unicode, so column arithmetic is exercised against multi-byte text.
    "---\n- name: Café 🎉\n  apt:\n    name: nginx\n",
    // Blank lines at the end, at the start, and a file that is nothing
    // else — the last one has no line to anchor a deletion against.
    "---\n- name: Blank tail\n  ansible.builtin.ping:\n\n\n",
    "\n\n---\n- name: Blank head\n  ansible.builtin.ping:\n",
    "\n\n\n",
    // Comments, truthy spellings, lowercase names and needless shells,
    // with the cases each must leave alone.
    "---\n- name: install  #why\n  ansible.builtin.ping:\n#yamllint disable-line\n",
    "---\n- name: T\n  ansible.builtin.apt:\n    update_cache: yes\n  become: True\n",
    "---\n- name: 'it''s'\n  ansible.builtin.ping:\n- name: \"\\u0061b\"\n  ansible.builtin.ping:\n",
    "---\n- name: T\n  shell: uptime\n  changed_when: false\n- name: U\n  shell: cd ~\n  changed_when: false\n",
    // Not valid YAML: must be left completely alone.
    "---\n- name: Broken\n  foo: [unclosed\n",
    "",
];

#[test]
fn fixing_is_idempotent() {
    for src in DIRTY {
        let Some(once) = fix(src) else { continue };
        let twice = fix(&once).unwrap_or_else(|| once.clone());
        assert_eq!(
            once, twice,
            "fixing twice differed from fixing once for:\n{src}"
        );
    }
}

#[test]
fn fixing_never_breaks_a_file_that_parsed() {
    for src in DIRTY {
        if parse_str(src).is_err() {
            continue;
        }
        let Some(fixed) = fix(src) else { continue };
        assert!(
            parse_str(&fixed).is_ok(),
            "fix produced unparseable YAML for:\n{src}\n---\n{fixed}"
        );
    }
}

#[test]
fn fixing_never_introduces_a_new_rule() {
    for src in DIRTY {
        let Some(fixed) = fix(src) else { continue };
        let before = rules_hit(src);
        for rule in rules_hit(&fixed) {
            assert!(
                before.contains(&rule),
                "fixing introduced {rule} that was not there before:\n{src}\n---\n{fixed}"
            );
        }
    }
}

#[test]
fn unparseable_input_is_left_completely_untouched() {
    // This has trailing spaces, so a text-level fix *is* available — but
    // alint refuses to rewrite a file it could not parse at all, rather
    // than shuffling whitespace under someone chasing a syntax error.
    let broken = "---\n- name: Broken   \n  foo: [unclosed\n";
    assert!(parse_str(broken).is_err(), "test needs invalid YAML");
    assert!(fix(broken).is_none());
}

// ---- individual fixes --------------------------------------------------

#[test]
fn fqcn_rewrites_short_builtin_names() {
    let fixed = fix("---\n- name: Install\n  apt:\n    name: nginx\n").unwrap();
    assert_eq!(
        fixed,
        "---\n- name: Install\n  ansible.builtin.apt:\n    name: nginx\n"
    );
    assert!(!rules_hit(&fixed).contains(&"fqcn[action-core]".to_string()));
}

/// `ansible.legacy.copy` is one of the two spellings upstream accepts
/// (it lets a `library/` module shadow the builtin), so it is not a
/// finding and there is nothing to rewrite.
#[test]
fn fqcn_leaves_the_legacy_prefix_alone() {
    assert!(
        fix("---\n- name: Copy\n  ansible.legacy.copy:\n    dest: /b\n    mode: \"0644\"\n")
            .is_none()
    );
}

#[test]
fn fqcn_leaves_the_action_form_alone() {
    // `key_span` points at the `action` keyword here, not the module, so
    // a naive rewrite would produce `ansible.builtin.copy:` in place of
    // `action:` and destroy the task.
    let src = "---\n- name: Action form\n  action:\n    module: copy\n    dest: /b\n";
    let fixed = fix(src).unwrap_or_else(|| src.to_string());
    assert!(
        fixed.contains("action:"),
        "the action keyword was rewritten: {fixed}"
    );
    assert!(fixed.contains("module: copy"), "{fixed}");

    let src = "---\n- name: Local\n  local_action: command echo hi\n  changed_when: false\n";
    let fixed = fix(src).unwrap_or_else(|| src.to_string());
    assert!(fixed.contains("local_action:"), "{fixed}");
}

#[test]
fn trailing_spaces_are_removed_without_touching_content() {
    let fixed = fix("---\n- name: T   \n  ansible.builtin.ping:  \n").unwrap();
    assert_eq!(fixed, "---\n- name: T\n  ansible.builtin.ping:\n");
}

#[test]
fn surplus_blank_lines_are_removed() {
    let fixed = fix("---\n- name: T\n  ansible.builtin.ping:\n\n\n").unwrap();
    assert_eq!(fixed, "---\n- name: T\n  ansible.builtin.ping:\n");
}

#[test]
fn blank_lines_within_the_limit_are_left_alone() {
    // Two blank lines in the body are allowed, so this file has nothing
    // to fix and must come back untouched.
    let src = "---\na: 1\n\n\nb: 2\n";
    assert!(fix(src).is_none(), "something was rewritten unbidden");
}

#[test]
fn a_missing_final_newline_is_added() {
    let fixed = fix("---\n- name: T\n  ansible.builtin.ping:").unwrap();
    assert!(fixed.ends_with("ping:\n"), "{fixed:?}");
}

#[test]
fn document_start_is_inserted_when_the_config_asks_for_it() {
    let mut config = Config::default();
    config.yamllint.document_start = Some(true);
    let src = "- name: T\n  ansible.builtin.ping:\n";
    let fixed = fix_source(PATH, src, &config, REGISTRY).unwrap().content;
    assert_eq!(fixed, "---\n- name: T\n  ansible.builtin.ping:\n");
}

#[test]
fn several_fixes_land_in_one_run() {
    let fixed = fix("- name: Install   \n  apt:\n    name: nginx").unwrap();
    assert_eq!(
        fixed,
        "- name: Install\n  ansible.builtin.apt:\n    name: nginx\n"
    );
}

#[test]
fn unfixable_findings_are_left_for_a_human() {
    // A missing `name:` and a missing `mode:` are judgement calls, not
    // mechanical repairs; the file must come back unchanged.
    let src = "---\n- ansible.builtin.file:\n    path: /x\n";
    assert!(fix(src).is_none(), "something was rewritten unbidden");
}

#[test]
fn multi_byte_text_does_not_shift_the_rewrite() {
    let fixed = fix("---\n- name: Café 🎉\n  apt:\n    name: nginx\n").unwrap();
    assert_eq!(
        fixed,
        "---\n- name: Café 🎉\n  ansible.builtin.apt:\n    name: nginx\n"
    );
}

#[test]
fn every_document_in_a_multi_document_file_is_fixed() {
    let fixed =
        fix("---\n- name: One\n  apt:\n    name: a\n---\n- name: Two\n  yum:\n    name: b\n")
            .unwrap();
    assert!(fixed.contains("ansible.builtin.apt:"), "{fixed}");
    assert!(fixed.contains("ansible.builtin.yum:"), "{fixed}");
}

#[test]
fn diff_describes_exactly_what_fixing_would_do() {
    let src = "---\n- name: Install\n  apt:\n    name: nginx\n";
    let fixed = fix(src).unwrap();
    let diff = unified_diff(PATH, src, &fixed);
    assert!(diff.contains("-  apt:"), "{diff}");
    assert!(diff.contains("+  ansible.builtin.apt:"), "{diff}");
}

// ---- the binary --------------------------------------------------------

fn scratch(name: &str, content: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("alint-fix-{name}-{}", std::process::id()));
    let tasks = dir.join("roles/web/tasks");
    std::fs::create_dir_all(&tasks).unwrap();
    let file = tasks.join("main.yml");
    std::fs::write(&file, content).unwrap();
    dir
}

#[test]
fn the_binary_rewrites_files_with_fix() {
    let dir = scratch(
        "write",
        "---\n- name: Install   \n  apt:\n    name: nginx\n",
    );
    let out = Command::new(env!("CARGO_BIN_EXE_alint"))
        .arg("--fix")
        .arg(&dir)
        .output()
        .expect("failed to run alint");

    let after = std::fs::read_to_string(dir.join("roles/web/tasks/main.yml")).unwrap();
    assert_eq!(
        after,
        "---\n- name: Install\n  ansible.builtin.apt:\n    name: nginx\n"
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("Fixed"),
        "expected a summary on stderr: {out:?}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_binary_leaves_files_alone_with_diff() {
    let original = "---\n- name: Install\n  apt:\n    name: nginx\n";
    let dir = scratch("diff", original);
    let out = Command::new(env!("CARGO_BIN_EXE_alint"))
        .args(["--diff", "-q"])
        .arg(&dir)
        .output()
        .expect("failed to run alint");

    assert_eq!(
        std::fs::read_to_string(dir.join("roles/web/tasks/main.yml")).unwrap(),
        original,
        "--diff must not write"
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("+  ansible.builtin.apt:"), "{stdout}");
    // Pending changes fail the run, so --diff works as a CI gate.
    assert_eq!(out.status.code(), Some(2));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_clean_tree_needs_no_fixing() {
    let clean =
        "---\n- name: Install nginx\n  ansible.builtin.apt:\n    name: nginx\n    state: present\n";
    let dir = scratch("clean", clean);
    let out = Command::new(env!("CARGO_BIN_EXE_alint"))
        .args(["--diff", "-q"])
        .arg(&dir)
        .output()
        .expect("failed to run alint");
    assert_eq!(
        std::fs::read_to_string(dir.join("roles/web/tasks/main.yml")).unwrap(),
        clean
    );
    assert!(String::from_utf8_lossy(&out.stdout).is_empty());
    assert_eq!(out.status.code(), Some(0));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn active_rule_selection_is_respected_when_fixing() {
    // Under `min` no stable rule runs, so there is nothing to fix even
    // though the file is full of fixable findings.
    let config = Config {
        profile: Some(alint::config::Profile::Min),
        ..Config::default()
    };
    let rules = active_rules(config.profile, false, |_, _| false);
    let src = "- name: Install   \n  apt:\n    name: nginx";
    assert!(fix_source(PATH, src, &config, &rules).is_none());
}

#[test]
fn comments_get_their_spaces() {
    assert_fixed(
        PATH,
        "---\n- name: T  #why\n  ansible.builtin.ping:\n#note\n",
        "---\n- name: T  # why\n  ansible.builtin.ping:\n# note\n",
    );
    // ansible-lint wants one space before an inline comment; a `.yamllint`
    // can ask for more.
    let mut config = Config::default();
    config.yamllint.comments = Some(alint::config::Comments {
        min_spaces_from_content: Some(2),
        ..alint::config::Comments::default()
    });
    let fixed = fix_source(
        PATH,
        "---\n- name: T # why\n  ansible.builtin.ping:\n",
        &config,
        REGISTRY,
    )
    .unwrap();
    assert_eq!(
        fixed.content,
        "---\n- name: T  # why\n  ansible.builtin.ping:\n"
    );
}

#[test]
fn a_space_that_would_make_a_directive_is_not_added() {
    // `# yamllint disable` is a directive and `#yamllint disable` is
    // not; `# vim: set ts=2` is a modeline and `#vim: set ts=2` is not.
    for comment in [
        "#yamllint disable-line rule:truthy",
        "#vim: set ts=2",
        "#vi: set",
    ] {
        let src = format!("---\n- name: T\n  ansible.builtin.ping:\n{comment}\n");
        assert_fixed(PATH, &src, &src);
    }
}

#[test]
fn truthy_spellings_become_true_and_false() {
    assert_fixed(
        PATH,
        "---\n- name: T\n  ansible.builtin.apt:\n    update_cache: yes\n    install_recommends: Off\n  become: True\n",
        "---\n- name: T\n  ansible.builtin.apt:\n    update_cache: true\n    install_recommends: false\n  become: true\n",
    );
    // An anchor before the value, and a quoted `yes`, which is a string.
    assert_fixed(
        "group_vars/all.yml",
        "---\na: &x yes\nb: 'yes'\n",
        "---\na: &x true\nb: 'yes'\n",
    );
}

#[test]
fn yes_and_no_stay_where_yaml_1_2_may_read_the_file() {
    // Outside Ansible's files `yes` may be a string to whoever reads it;
    // `True` is a boolean to every YAML parser.
    assert_fixed(
        "k8s/deploy.yml",
        "---\nenabled: yes\nstrict: True\nlax: OFF\n",
        "---\nenabled: yes\nstrict: true\nlax: OFF\n",
    );
}

#[test]
fn task_and_play_names_are_capitalized() {
    assert_fixed(
        PATH,
        "---\n- name: install nginx\n  ansible.builtin.ping:\n- name: \"quoted\"\n  ansible.builtin.ping:\n- name: 'single'\n  ansible.builtin.ping:\n- name: élan\n  ansible.builtin.ping:\n- name: >-\n    folded\n    text\n  ansible.builtin.ping:\n",
        "---\n- name: Install nginx\n  ansible.builtin.ping:\n- name: \"Quoted\"\n  ansible.builtin.ping:\n- name: 'Single'\n  ansible.builtin.ping:\n- name: Élan\n  ansible.builtin.ping:\n- name: >-\n    Folded\n    text\n  ansible.builtin.ping:\n",
    );
    assert_fixed(
        "site.yml",
        "---\n- name: deploy\n  hosts: all\n  tasks:\n    - name: ping it\n      ansible.builtin.ping:\n",
        "---\n- name: Deploy\n  hosts: all\n  tasks:\n    - name: Ping it\n      ansible.builtin.ping:\n",
    );
}

#[test]
fn a_name_prefix_is_kept_and_the_word_after_it_capitalized() {
    assert_fixed(
        "roles/web/tasks/install.yml",
        "---\n- name: install | get nginx\n  ansible.builtin.ping:\n",
        "---\n- name: install | Get nginx\n  ansible.builtin.ping:\n",
    );
}

#[test]
fn names_that_cannot_be_capitalized_safely_are_left_alone() {
    // A handler is notified by name, maybe from another file.
    let handlers = "---\n- name: restart nginx\n  ansible.builtin.ping:\n";
    assert_fixed("roles/web/handlers/main.yml", handlers, handlers);
    let play = "---\n- name: Deploy\n  hosts: all\n  handlers:\n    - name: restart nginx\n      ansible.builtin.ping:\n";
    assert_fixed("site.yml", play, play);
    // The letter is behind an escape, or has no single-character
    // capital (`ß` is `SS`).
    for name in ["\"\\u0061bc\"", "ßtraße"] {
        let src = format!("---\n- name: {name}\n  ansible.builtin.ping:\n");
        assert_fixed(PATH, &src, &src);
    }
}

#[test]
fn shell_becomes_command_when_no_shell_is_needed() {
    assert_fixed(
        PATH,
        "---\n- name: A\n  ansible.builtin.shell: systemctl --version\n  changed_when: false\n- name: B\n  ansible.builtin.shell:\n    cmd: uptime\n    chdir: /tmp\n  changed_when: false\n- name: C\n  ansible.legacy.shell: id -u\n  changed_when: false\n",
        "---\n- name: A\n  ansible.builtin.command: systemctl --version\n  changed_when: false\n- name: B\n  ansible.builtin.command:\n    cmd: uptime\n    chdir: /tmp\n  changed_when: false\n- name: C\n  ansible.legacy.command: id -u\n  changed_when: false\n",
    );
}

#[test]
fn shell_stays_where_command_would_run_something_else() {
    for command in [
        "ls ~/x",          // tilde expansion
        "cd /tmp",         // a builtin
        "export A=1",      // a builtin
        "FOO=1 env",       // an environment prefix
        "echo {{ x }}",    // a template could hold anything
        "echo \"a\\\\b\"", // a backslash escape
        "(id)",            // a subshell
        "'echo' '#x'",     // a comment to sh, not to command
        "echo -e hi",      // dash prints the `-e`
        "pwd",             // the builtin does not resolve symlinks
    ] {
        let src =
            format!("---\n- name: T\n  ansible.builtin.shell: {command}\n  changed_when: false\n");
        assert_fixed(PATH, &src, &src);
    }
    // A parameter `command` has not.
    let src = "---\n- name: T\n  ansible.builtin.shell:\n    cmd: id\n    executable: /bin/bash\n  changed_when: false\n";
    assert_fixed(PATH, src, src);
    // The `action:` form keeps the module name inside a value.
    let src = "---\n- name: T\n  action: ansible.builtin.shell id\n  changed_when: false\n";
    assert_fixed(PATH, src, src);
}
