//! `yaml[*]` — text-level YAML hygiene, a focused subset of what
//! ansible-lint delegates to yamllint: key duplicates, non-canonical
//! truthy spellings, implicit/explicit octal values and unresolved
//! aliases (all caught during parsing — see [`crate::yaml::loader`]),
//! trailing spaces, missing document start, missing final newline,
//! overlong lines and runs of blank lines. Each of these (besides
//! key-duplicates/truthy, which are always on) is individually
//! configurable via a project's `.yamllint` — see
//! [`crate::config::YamllintConfig`].

use crate::ansible::LintFile;
use crate::config::EmptyLines;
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
        // A run of blank lines is only judged once it ends, because
        // whether the limit is `max`, `max_start` or `max_end` depends on
        // where the run stops.
        let mut blank_run: Option<BlankRun> = None;
        let mut width_before_run: u32 = 0;
        for line in file.content.lines() {
            line_no += 1;
            let previous_width = last_line_width;
            last_line_width = line.chars().count() as u32;
            if let Some(limits) = yamllint.empty_lines {
                if line.is_empty() {
                    match &mut blank_run {
                        Some(run) => run.end = line_no,
                        None => {
                            width_before_run = previous_width;
                            blank_run = Some(BlankRun {
                                start: line_no,
                                end: line_no,
                            });
                        }
                    }
                } else if let Some(run) = blank_run.take() {
                    report_blank_run(&run, limits, width_before_run, false, ctx);
                }
            }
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

        // A run still open at this point reaches the end of the file.
        if let (Some(limits), Some(run)) = (yamllint.empty_lines, blank_run) {
            report_blank_run(
                &run,
                limits,
                width_before_run,
                file.content.ends_with('\n'),
                ctx,
            );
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

/// A maximal run of consecutive blank lines, both bounds inclusive and
/// 1-based.
struct BlankRun {
    start: u32,
    end: u32,
}

/// Judge one finished run of blank lines against the configured limits.
///
/// Mirrors yamllint's `empty-lines`: the run is reported at its *last*
/// line, and a run touching the top or the bottom of the file is measured
/// against `max_start`/`max_end` instead of `max` — with the bottom
/// winning when a file is nothing but blank lines. `at_end_of_file` says
/// the run reaches the final line *and* that line is newline-terminated,
/// which is what makes those blank lines trailing rather than the file's
/// last (unterminated) line.
fn report_blank_run(
    run: &BlankRun,
    limits: EmptyLines,
    width_before_run: u32,
    at_end_of_file: bool,
    ctx: &mut Ctx,
) {
    let count = (run.end - run.start + 1) as usize;
    let mut max = limits.max;
    if run.start == 1 {
        // A file that is a single newline is not "a blank line at the
        // top"; yamllint exempts it and so do we.
        if at_end_of_file && run.end == 1 {
            return;
        }
        max = limits.max_start;
    }
    if at_end_of_file {
        max = limits.max_end;
    }
    if count <= max {
        return;
    }

    ctx.report_fix(
        "yaml[empty-lines]",
        line_span(run.end, 0),
        format!("Too many blank lines ({count} > {max})"),
        blank_run_fix(run, count - max, width_before_run),
    );
}

/// Delete `surplus` of the run's blank lines.
///
/// The edit is expressed as the newlines between the end of the last line
/// *before* the run and the start of a line still inside it, so the range
/// always names lines that exist — deleting "from the start of the run"
/// would need the line after a trailing run, which by definition is not
/// there. A run starting at line 1 has no preceding line and falls back
/// to deleting from the top.
fn blank_run_fix(run: &BlankRun, surplus: usize, width_before_run: u32) -> Option<Fix> {
    let surplus = u32::try_from(surplus).ok()?;
    let (start, end) = if run.start >= 2 {
        (
            Pos {
                line: run.start - 1,
                col: width_before_run,
            },
            Pos {
                line: run.start - 1 + surplus,
                col: 0,
            },
        )
    } else {
        // Deleting from the very top needs a line to stop at, which only
        // exists while at least one blank line survives.
        if surplus > run.end - run.start {
            return None;
        }
        (
            Pos { line: 1, col: 0 },
            Pos {
                line: 1 + surplus,
                col: 0,
            },
        )
    };
    Some(Fix::replace(
        "Remove the extra blank lines",
        start,
        end,
        "\n".repeat(surplus as usize),
        "",
    ))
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
    fn blank_lines_are_measured_where_the_run_ends() {
        // yamllint reports a run of blank lines once, at its last line,
        // and against the limit for where the run sits: none at either
        // end of the file, two in the body.
        let trailing = lint("roles/r/tasks/main.yml", "---\na: 1\n\n\n");
        assert_eq!(
            trailing
                .iter()
                .filter(|(id, _)| id == "yaml[empty-lines]")
                .map(|(_, line)| *line)
                .collect::<Vec<_>>(),
            vec![4],
        );

        let leading = lint("roles/r/tasks/main.yml", "\n\n---\na: 1\n");
        assert!(has_rule(&leading, "yaml[empty-lines]"));

        // Two blank lines in the body are allowed; three are not.
        let two = lint("roles/r/tasks/main.yml", "---\na: 1\n\n\nb: 2\n");
        assert!(!has_rule(&two, "yaml[empty-lines]"));
        let three = lint("roles/r/tasks/main.yml", "---\na: 1\n\n\n\nb: 2\n");
        assert!(has_rule(&three, "yaml[empty-lines]"));
    }

    #[test]
    fn a_file_that_is_one_newline_is_not_a_blank_line() {
        // yamllint exempts it explicitly: the newline is the terminator
        // of an empty file, not a blank line in one.
        assert!(!has_rule(
            &lint("roles/r/tasks/main.yml", "\n"),
            "yaml[empty-lines]"
        ));
        assert!(!has_rule(
            &lint("roles/r/tasks/main.yml", ""),
            "yaml[empty-lines]"
        ));
    }

    #[test]
    fn blank_lines_can_be_reconfigured_and_disabled() {
        let mut config = Config::default();
        config.yamllint.empty_lines = None;
        let src = "---\na: 1\n\n\n\n\nb: 2\n";
        assert!(!has_rule(
            &lint_with_config("roles/r/tasks/main.yml", src, &config),
            "yaml[empty-lines]"
        ));

        config.yamllint.empty_lines = Some(crate::config::EmptyLines {
            max: 4,
            max_start: 0,
            max_end: 0,
        });
        assert!(!has_rule(
            &lint_with_config("roles/r/tasks/main.yml", src, &config),
            "yaml[empty-lines]"
        ));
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
