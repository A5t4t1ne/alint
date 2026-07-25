//! `yaml[*]` — text-level YAML hygiene, a focused subset of what
//! ansible-lint delegates to yamllint: key duplicates, non-canonical
//! truthy spellings and unresolved aliases (all caught during parsing —
//! see [`crate::yaml::loader`]), trailing spaces, missing document start,
//! missing final newline and overlong lines.

use crate::ansible::LintFile;
use crate::rules::{Ctx, Rule};
use crate::yaml::{Pos, Span};

/// Matches ansible-lint's yamllint configuration (which raises yamllint's
/// default of 80).
const MAX_LINE_LENGTH: usize = 160;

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
        for warning in file.load_warnings {
            ctx.report(warning.rule, warning.span, warning.message.clone());
        }

        let mut line_no: u32 = 0;
        let mut saw_document_start = false;
        let mut saw_content = false;
        for line in file.content.lines() {
            line_no += 1;
            let trimmed_end = line.trim_end();
            if trimmed_end.len() < line.len() {
                ctx.report(
                    "yaml[trailing-spaces]",
                    line_span(line_no, trimmed_end.chars().count() as u32),
                    "Trailing spaces",
                );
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
            let width = line.chars().count();
            if width > MAX_LINE_LENGTH {
                ctx.report(
                    "yaml[line-length]",
                    line_span(line_no, MAX_LINE_LENGTH as u32),
                    format!("Line too long ({width} > {MAX_LINE_LENGTH} characters)"),
                );
            }
        }

        if saw_content && !saw_document_start {
            ctx.report(
                "yaml[document-start]",
                line_span(1, 0),
                "Missing document start \"---\"",
            );
        }
        if !file.content.is_empty() && !file.content.ends_with('\n') {
            ctx.report(
                "yaml[new-line-at-end-of-file]",
                line_span(line_no.max(1), 0),
                "No new line character at the end of file",
            );
        }
    }
}

fn line_span(line: u32, col: u32) -> Span {
    Span::point(Pos { line, col })
}

#[cfg(test)]
mod tests {
    use crate::rules::testutil::{has_rule, lint};

    #[test]
    fn text_level_findings() {
        let src = "- name: T   \n  ansible.builtin.ping:";
        let results = lint("roles/r/tasks/main.yml", src);
        assert!(has_rule(&results, "yaml[trailing-spaces]"));
        assert!(has_rule(&results, "yaml[new-line-at-end-of-file]"));
        assert!(has_rule(&results, "yaml[document-start]"));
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
}
