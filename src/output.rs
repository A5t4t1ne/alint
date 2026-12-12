//! Output formats: human-readable (default), `pep8`, `json` and `sarif`.
//!
//! Formatters write into any `io::Write`, so tests can render into a
//! buffer and main can stream to stdout without intermediate strings.

use std::borrow::Cow;
use std::io::{self, Write};

use crate::runner::Summary;
use crate::violation::{Severity, Violation};

/// Neutralize control characters in text echoed to the terminal.
/// Violation messages and paths embed strings from the linted files
/// (variable names, module names, file names); without this, a malicious
/// repository could inject ANSI escape sequences into the user's
/// terminal (title changes, OSC clipboard writes, output spoofing).
/// JSON/SARIF output is unaffected — serde escapes control characters.
fn sanitize(text: &str) -> Cow<'_, str> {
    if text.chars().any(char::is_control) {
        Cow::Owned(
            text.chars()
                .map(|c| if c.is_control() { '\u{FFFD}' } else { c })
                .collect(),
        )
    } else {
        Cow::Borrowed(text)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Pretty,
    Pep8,
    Json,
    Sarif,
}

/// ANSI styling, disabled when not writing to a terminal (or on request).
#[derive(Clone, Copy)]
pub struct Colors {
    enabled: bool,
}

impl Colors {
    pub fn new(enabled: bool) -> Self {
        Colors { enabled }
    }

    fn paint(&self, code: &'static str) -> &'static str {
        if self.enabled {
            code
        } else {
            ""
        }
    }

    fn red(&self) -> &'static str {
        self.paint("\x1b[31m")
    }

    fn yellow(&self) -> &'static str {
        self.paint("\x1b[33m")
    }

    fn bold(&self) -> &'static str {
        self.paint("\x1b[1m")
    }

    fn dim(&self) -> &'static str {
        self.paint("\x1b[2m")
    }

    fn reset(&self) -> &'static str {
        self.paint("\x1b[0m")
    }
}

pub fn write_report(
    w: &mut impl Write,
    format: Format,
    summary: &Summary,
    colors: Colors,
    quiet: bool,
) -> io::Result<()> {
    match format {
        Format::Pretty => write_pretty(w, summary, colors, quiet),
        Format::Pep8 => write_pep8(w, &summary.violations),
        Format::Json => write_json(w, &summary.violations),
        Format::Sarif => write_sarif(w, &summary.violations),
    }
}

fn write_pretty(
    w: &mut impl Write,
    summary: &Summary,
    colors: Colors,
    quiet: bool,
) -> io::Result<()> {
    let mut current_file: Option<&str> = None;
    for violation in &summary.violations {
        if current_file != Some(&violation.path) {
            if current_file.is_some() {
                writeln!(w)?;
            }
            writeln!(
                w,
                "{}{}{}",
                colors.bold(),
                sanitize(&violation.path),
                colors.reset()
            )?;
            current_file = Some(&violation.path);
        }
        let severity_color = match violation.severity {
            Severity::Error => colors.red(),
            Severity::Warning => colors.yellow(),
        };
        let location = format!(
            "{}:{}",
            violation.span.start.line,
            violation.span.start.col + 1
        );
        writeln!(
            w,
            "  {}{location:<8}{} {severity_color}{:<8}{} {}{:<28}{} {}",
            colors.dim(),
            colors.reset(),
            violation.severity.label(),
            colors.reset(),
            colors.bold(),
            violation.rule,
            colors.reset(),
            sanitize(&violation.message)
        )?;
    }

    if !quiet {
        if !summary.violations.is_empty() {
            writeln!(w)?;
        }
        let outcome = if summary.errors > 0 {
            format!("{}Failed{}", colors.red(), colors.reset())
        } else {
            format!("{}Passed{}", colors.bold(), colors.reset())
        };
        // A run matching an older ansible-lint says so: when the release
        // was picked up from what is installed, the findings would
        // otherwise differ from the latest's without a word why.
        let matching = match summary.upstream {
            crate::upstream::Upstream::Latest => String::new(),
            older => format!(", matching ansible-lint {}", older.label()),
        };
        writeln!(
            w,
            "{outcome}: {} error(s), {} warning(s) in {} file(s) scanned ({:.0?}){matching}",
            summary.errors, summary.warnings, summary.files_scanned, summary.duration
        )?;
    }
    Ok(())
}

fn write_pep8(w: &mut impl Write, violations: &[Violation]) -> io::Result<()> {
    for v in violations {
        writeln!(
            w,
            "{}:{}:{}: {} {}",
            sanitize(&v.path),
            v.span.start.line,
            v.span.start.col + 1,
            v.rule,
            sanitize(&v.message)
        )?;
    }
    Ok(())
}

fn write_json(w: &mut impl Write, violations: &[Violation]) -> io::Result<()> {
    let items: Vec<serde_json::Value> = violations
        .iter()
        .map(|v| {
            serde_json::json!({
                "file": &*v.path,
                "line": v.span.start.line,
                "column": v.span.start.col + 1,
                "rule": v.rule,
                "severity": v.severity.label(),
                "message": v.message,
            })
        })
        .collect();
    serde_json::to_writer_pretty(&mut *w, &items).map_err(io::Error::other)?;
    writeln!(w)
}

fn write_sarif(w: &mut impl Write, violations: &[Violation]) -> io::Result<()> {
    // One reportingDescriptor per distinct rule id, as SARIF expects.
    let mut rule_ids: Vec<&str> = violations.iter().map(|v| v.rule).collect();
    rule_ids.sort_unstable();
    rule_ids.dedup();

    let rules: Vec<serde_json::Value> = rule_ids
        .iter()
        .map(|id| serde_json::json!({ "id": id }))
        .collect();
    let results: Vec<serde_json::Value> = violations
        .iter()
        .map(|v| {
            serde_json::json!({
                "ruleId": v.rule,
                "level": match v.severity {
                    Severity::Error => "error",
                    Severity::Warning => "warning",
                },
                "message": { "text": v.message },
                "locations": [{
                    "physicalLocation": {
                        "artifactLocation": { "uri": &*v.path },
                        "region": {
                            "startLine": v.span.start.line,
                            "startColumn": v.span.start.col + 1,
                        }
                    }
                }],
            })
        })
        .collect();

    let sarif = serde_json::json!({
        "$schema": "https://raw.githubusercontent.com/oasis-tcs/sarif-spec/master/Schemata/sarif-schema-2.1.0.json",
        "version": "2.1.0",
        "runs": [{
            "tool": {
                "driver": {
                    "name": "alint",
                    "version": env!("CARGO_PKG_VERSION"),
                    "informationUri": "https://github.com/",
                    "rules": rules,
                }
            },
            "results": results,
        }],
    });
    serde_json::to_writer_pretty(&mut *w, &sarif).map_err(io::Error::other)?;
    writeln!(w)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::yaml::{Pos, Span};
    use std::sync::Arc;
    use std::time::Duration;

    fn sample_summary() -> Summary {
        let path: Arc<str> = Arc::from("site.yml");
        Summary {
            violations: vec![Violation {
                rule: "name[missing]",
                severity: Severity::Error,
                message: "All tasks should be named".to_string(),
                path,
                span: Span::point(Pos { line: 3, col: 4 }),
                fix: None,
            }],
            files_scanned: 1,
            duration: Duration::from_millis(5),
            errors: 1,
            warnings: 0,
            upstream: crate::upstream::Upstream::Latest,
        }
    }

    #[test]
    fn control_characters_cannot_reach_the_terminal() {
        let mut summary = sample_summary();
        summary.violations[0].message =
            "Variable names should match (found `\x1b]0;pwned\x07`)".to_string();
        let mut buf = Vec::new();
        write_pretty(&mut buf, &summary, Colors::new(false), false).unwrap();
        let text = String::from_utf8(buf).unwrap();
        assert!(!text.contains('\x1b'));
        assert!(!text.contains('\x07'));
        assert!(text.contains('\u{FFFD}'));
    }

    #[test]
    fn pep8_format_is_stable() {
        let mut buf = Vec::new();
        write_pep8(&mut buf, &sample_summary().violations).unwrap();
        assert_eq!(
            String::from_utf8(buf).unwrap(),
            "site.yml:3:5: name[missing] All tasks should be named\n"
        );
    }

    #[test]
    fn json_and_sarif_are_valid_json() {
        let summary = sample_summary();
        for format in [Format::Json, Format::Sarif] {
            let mut buf = Vec::new();
            write_report(&mut buf, format, &summary, Colors::new(false), false).unwrap();
            let parsed: serde_json::Value = serde_json::from_slice(&buf).unwrap();
            assert!(parsed.is_array() || parsed.is_object());
        }
    }
}
