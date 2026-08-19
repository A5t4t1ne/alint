//! `yaml[*]` — text-level YAML hygiene, a focused subset of what
//! ansible-lint delegates to yamllint: key duplicates, non-canonical
//! truthy spellings, implicit/explicit octal values and unresolved
//! aliases (all caught during parsing — see [`crate::yaml::loader`]),
//! trailing spaces, missing document start, missing final newline and
//! overlong lines. Each of these (besides key-duplicates/truthy, which
//! are always on) is individually configurable via a project's
//! `.yamllint` — see [`crate::config::YamllintConfig`].

use crate::ansible::LintFile;
use crate::fix::Fix;
use crate::rules::{Ctx, Rule};
use crate::yaml::{OctalKind, Pos, Span};

pub struct YamlRule;

impl Rule for YamlRule {
    fn id(&self) -> &'static str {
        "yaml"
    }

    fn description(&self) -> &'static str {
        "Violations reported by the YAML checker"
    }

    fn tags(&self) -> &'static [&'static str] {
        &["formatting", "yaml"]
    }

    fn check_file(&self, file: &LintFile, ctx: &mut Ctx) {
        let yamllint = file.yamllint;
        for warning in file.load_warnings {
            let allowed = match warning.octal_kind {
                Some(OctalKind::Implicit) => yamllint.forbid_implicit_octal,
                Some(OctalKind::Explicit) => yamllint.forbid_explicit_octal,
                None => true,
            };
            if allowed {
                ctx.report(warning.rule, warning.span, warning.message.clone());
            }
        }

        let mut line_no: u32 = 0;
        let mut saw_document_start = false;
        let mut saw_content = false;
        let mut last_line_width: u32 = 0;
        for line in file.content.lines() {
            line_no += 1;
            last_line_width = line.chars().count() as u32;
            if yamllint.trailing_spaces {
                let trimmed_end = line.trim_end();
                if trimmed_end.len() < line.len() {
                    let start = trimmed_end.chars().count() as u32;
                    ctx.report_fix(
                        "yaml[trailing-spaces]",
                        line_span(line_no, start),
                        "Trailing spaces",
                        Some(Fix::replace(
                            "Remove trailing spaces",
                            Pos {
                                line: line_no,
                                col: start,
                            },
                            Pos {
                                line: line_no,
                                col: last_line_width,
                            },
                            &line[trimmed_end.len()..],
                            "",
                        )),
                    );
                }
            }
            if !saw_content {
                let trimmed = line.trim();
                if trimmed == "---" {
                    saw_document_start = true;
                    saw_content = true;
                } else if !trimmed.is_empty() && !trimmed.starts_with('#') {
                    saw_content = true;
                }
            }
            if let Some(max_line_length) = yamllint.line_length {
                let width = line.chars().count();
                if width > max_line_length {
                    ctx.report(
                        "yaml[line-length]",
                        line_span(line_no, max_line_length as u32),
                        format!("Line too long ({width} > {max_line_length} characters)"),
                    );
                }
            }
        }

        if yamllint.document_start && saw_content && !saw_document_start {
            ctx.report_fix(
                "yaml[document-start]",
                line_span(1, 0),
                "Missing document start \"---\"",
                Some(Fix::insert(
                    "Add document start",
                    Pos { line: 1, col: 0 },
                    "---\n",
                )),
            );
        }
        if yamllint.new_line_at_end_of_file
            && !file.content.is_empty()
            && !file.content.ends_with('\n')
        {
            ctx.report_fix(
                "yaml[new-line-at-end-of-file]",
                line_span(line_no.max(1), 0),
                "No new line character at the end of file",
                // Appended past the last character rather than at the
                // reported column, which points at the start of the line
                // for readability.
                Some(Fix::insert(
                    "Add a final newline",
                    Pos {
                        line: line_no.max(1),
                        col: last_line_width,
                    },
                    "\n",
                )),
            );
        }
    }
}

fn line_span(line: u32, col: u32) -> Span {
    Span::point(Pos { line, col })
}

#[cfg(test)]
mod tests {
    use crate::config::Config;
    use crate::rules::testutil::{has_rule, lint, lint_with_config};

    #[test]
    fn text_level_findings() {
        let src = "- name: T   \n  ansible.builtin.ping:";
        let results = lint("roles/r/tasks/main.yml", src);
        assert!(has_rule(&results, "yaml[trailing-spaces]"));
        assert!(has_rule(&results, "yaml[new-line-at-end-of-file]"));
        // document-start is off by default, matching ansible-lint's own
        // yamllint overlay (`document-start: disable`).
        assert!(!has_rule(&results, "yaml[document-start]"));
    }

    #[test]
    fn document_start_flagged_when_enabled_via_yamllint_config() {
        let mut config = Config::default();
        config.yamllint.document_start = true;
        let src = "- name: T\n  ansible.builtin.ping:\n";
        let results = lint_with_config("roles/r/tasks/main.yml", src, &config);
        assert!(has_rule(&results, "yaml[document-start]"));

        let src_with_marker = "---\n- name: T\n  ansible.builtin.ping:\n";
        let clean = lint_with_config("roles/r/tasks/main.yml", src_with_marker, &config);
        assert!(!has_rule(&clean, "yaml[document-start]"));
    }

    #[test]
    fn clean_file_reports_nothing() {
        let src = "---\n- name: T\n  ansible.builtin.ping:\n";
        let results = lint("roles/r/tasks/main.yml", src);
        assert!(results.iter().all(|(id, _)| !id.starts_with("yaml[")));
    }

    #[test]
    fn duplicate_keys_surface_from_loader() {
        let src = "---\n- name: T\n  ansible.builtin.ping:\n  when: a\n  when: b\n";
        let results = lint("roles/r/tasks/main.yml", src);
        assert!(has_rule(&results, "yaml[key-duplicates]"));
    }

    #[test]
    fn truthy_values_surface_from_loader() {
        let src = "---\n- name: T\n  ansible.builtin.service:\n    name: x\n    enabled: yes\n";
        let results = lint("roles/r/tasks/main.yml", src);
        assert!(has_rule(&results, "yaml[truthy]"));
    }

    #[test]
    fn implicit_and_explicit_octal_values_surface_from_loader() {
        let src = "---\n- name: T\n  ansible.builtin.file:\n    path: /b\n    mode: 0755\n";
        let results = lint("roles/r/tasks/main.yml", src);
        assert!(has_rule(&results, "yaml[octal-values]"));

        let src_explicit =
            "---\n- name: T\n  ansible.builtin.file:\n    path: /b\n    mode: 0o755\n";
        let results_explicit = lint("roles/r/tasks/main.yml", src_explicit);
        assert!(has_rule(&results_explicit, "yaml[octal-values]"));

        // Quoting sidesteps the check entirely, same as risky-octal.
        let quoted = "---\n- name: T\n  ansible.builtin.file:\n    path: /b\n    mode: '0755'\n";
        let quoted_results = lint("roles/r/tasks/main.yml", quoted);
        assert!(!has_rule(&quoted_results, "yaml[octal-values]"));
    }

    #[test]
    fn octal_values_sub_checks_are_independently_configurable() {
        let mut config = Config::default();
        config.yamllint.forbid_explicit_octal = false;
        let src = "---\n- name: T\n  ansible.builtin.file:\n    path: /b\n    mode: 0o755\n";
        let results = lint_with_config("roles/r/tasks/main.yml", src, &config);
        assert!(!has_rule(&results, "yaml[octal-values]"));

        config.yamllint.forbid_implicit_octal = false;
        config.yamllint.forbid_explicit_octal = true;
        let src_implicit =
            "---\n- name: T\n  ansible.builtin.file:\n    path: /b\n    mode: 0755\n";
        let results_implicit = lint_with_config("roles/r/tasks/main.yml", src_implicit, &config);
        assert!(!has_rule(&results_implicit, "yaml[octal-values]"));
    }
}
