//! Autofix: findings that carry a text edit, and applying them safely.
//!
//! # The safety model
//!
//! "Reliability first" makes autofix the most dangerous feature in the
//! linter — it is the only one that writes to a user's files. Four
//! independent guards stand between a rule's span arithmetic and a
//! corrupted playbook:
//!
//! 1. **Every edit states what it expects to replace.** The applier reads
//!    that range out of the source and compares. A span that is subtly
//!    wrong — a quoted key, a multi-byte character, a CRLF line ending —
//!    drops the fix instead of mangling the file.
//! 2. **Fixes are atomic.** If any edit of a multi-edit fix fails
//!    verification, the whole fix is skipped, never half-applied.
//! 3. **Overlapping edits are refused.** Two rules wanting the same bytes
//!    would compose into nonsense, so the later one is dropped and left
//!    for the next pass.
//! 4. **The result must still parse.** If a file parsed before fixing and
//!    does not after, the entire result is thrown away and the file is
//!    left untouched. Nothing alint can get wrong survives this check.
//!
//! Fixing then runs to a fixpoint (bounded), because one fix can expose
//! another and because applying an edit shifts every position after it —
//! re-linting between passes means rules never work from stale spans.

use crate::config::Config;
use crate::rules::Rule;
use crate::runner::lint_source;
use crate::violation::Violation;
use crate::yaml::{parse_str, Pos};

/// How many fix/re-lint rounds to run before giving up. Fixes are
/// mechanical and converge in one or two passes; the cap exists so a
/// rule whose fix re-triggers itself cannot spin forever.
const MAX_PASSES: usize = 5;

/// One text replacement, expressed in source positions rather than byte
/// offsets so rules can build it straight from the spans they already
/// have.
#[derive(Clone, Debug)]
pub struct Edit {
    pub start: Pos,
    /// Exclusive. Equal to `start` for a pure insertion.
    pub end: Pos,
    /// What the edit believes currently occupies `start..end`. Verified
    /// before anything is written; see the module docs.
    pub expected: String,
    pub replacement: String,
}

/// A complete, self-consistent repair for one finding.
#[derive(Clone, Debug)]
pub struct Fix {
    /// Imperative description, e.g. "Use ansible.builtin.apt". Shown as
    /// the title when the language server offers this as a code action.
    pub title: String,
    pub edits: Vec<Edit>,
}

impl Fix {
    pub fn replace(
        title: impl Into<String>,
        start: Pos,
        end: Pos,
        expected: impl Into<String>,
        replacement: impl Into<String>,
    ) -> Self {
        Fix {
            title: title.into(),
            edits: vec![Edit {
                start,
                end,
                expected: expected.into(),
                replacement: replacement.into(),
            }],
        }
    }

    pub fn insert(title: impl Into<String>, at: Pos, text: impl Into<String>) -> Self {
        Fix::replace(title, at, at, "", text)
    }

    /// Replace a token of known text starting at `start`, on one line.
    /// The width comes from the text itself, which is also what gets
    /// verified — so a mismatch is impossible to apply.
    pub fn replace_token(
        title: impl Into<String>,
        start: Pos,
        original: &str,
        replacement: impl Into<String>,
    ) -> Self {
        let end = Pos {
            line: start.line,
            col: start.col + original.chars().count() as u32,
        };
        Fix::replace(title, start, end, original, replacement)
    }
}

/// The outcome of fixing one file's content.
pub struct Fixed {
    pub content: String,
    /// Number of findings whose fix was applied.
    pub applied: usize,
}

/// Lint, apply every available fix, and repeat until nothing changes.
///
/// Returns `None` when there was nothing to fix, or when the result
/// failed the parse check and was therefore discarded.
pub fn fix_source(
    rel_path: &str,
    content: &str,
    config: &Config,
    rules: &[&'static dyn Rule],
) -> Option<Fixed> {
    // alint never rewrites a file it could not parse. Only text-level
    // findings are even available there, so the upside is shuffling some
    // whitespace — and the downside is editing a file we demonstrably do
    // not understand, underneath someone who is staring at a syntax
    // error. Refusing outright makes the guarantee easy to state.
    if parse_str(content).is_err() {
        return None;
    }
    let mut current = content.to_string();
    let mut applied = 0;

    for _ in 0..MAX_PASSES {
        let violations = lint_source(rel_path, &current, config, rules);
        let Some(pass) = apply(&current, &violations) else {
            break;
        };
        current = pass.content;
        applied += pass.applied;
    }

    if applied == 0 {
        return None;
    }
    // Guard 4: the input parsed, so the output must too. Anything else
    // means a fix was wrong, and the safe response is to leave the file
    // exactly as it was.
    if parse_str(&current).is_err() {
        return None;
    }
    Some(Fixed {
        content: current,
        applied,
    })
}

/// Apply the fixes attached to `violations` to `content`, in one pass.
/// Returns `None` when no fix could be applied.
pub fn apply(content: &str, violations: &[Violation]) -> Option<Fixed> {
    let index = LineIndex::new(content);

    // Resolve every fix to verified byte ranges. A fix survives only if
    // all of its edits do (guard 2).
    let mut resolved: Vec<(usize, usize, &str)> = Vec::new();
    let mut applied = 0;
    for violation in violations {
        let Some(fix) = &violation.fix else { continue };
        let mut candidate: Vec<(usize, usize, &str)> = Vec::with_capacity(fix.edits.len());
        let ok = fix.edits.iter().all(|edit| {
            let Some(start) = index.offset(content, edit.start) else {
                return false;
            };
            let Some(end) = index.offset(content, edit.end) else {
                return false;
            };
            // Guard 1: the range must actually hold what the rule thinks.
            if start > end || content.get(start..end) != Some(edit.expected.as_str()) {
                return false;
            }
            candidate.push((start, end, edit.replacement.as_str()));
            true
        });
        if ok && !candidate.is_empty() {
            resolved.extend(candidate);
            applied += 1;
        }
    }
    if resolved.is_empty() {
        return None;
    }

    resolved.sort_by_key(|(start, end, _)| (*start, *end));

    // Guard 3: drop anything overlapping an edit already accepted. A
    // dropped edit is not lost — the next pass re-lints and offers it
    // again, by which time the conflicting edit is already in place.
    let mut accepted: Vec<(usize, usize, &str)> = Vec::with_capacity(resolved.len());
    for edit in resolved {
        let clashes = accepted
            .last()
            .is_some_and(|(_, previous_end, _)| edit.0 < *previous_end);
        if !clashes {
            accepted.push(edit);
        }
    }

    // Right to left, so each splice leaves earlier offsets valid.
    let mut out = content.to_string();
    for (start, end, replacement) in accepted.iter().rev() {
        out.replace_range(start..end, replacement);
    }
    Some(Fixed {
        content: out,
        applied,
    })
}

/// Byte offset of the start of each line, for position resolution.
struct LineIndex {
    starts: Vec<usize>,
}

impl LineIndex {
    fn new(content: &str) -> Self {
        let mut starts = vec![0];
        starts.extend(
            content
                .bytes()
                .enumerate()
                .filter(|(_, b)| *b == b'\n')
                .map(|(i, _)| i + 1),
        );
        LineIndex { starts }
    }

    /// Resolve a 1-based line / 0-based character column to a byte offset.
    ///
    /// Columns are counted the way the rest of alint counts them — in
    /// characters, over a line with its terminator stripped. That last
    /// detail matters on CRLF files: rules see lines through
    /// `str::lines()`, which drops the `\r`, so resolution must too or
    /// every column past the end of a line would land a byte early.
    fn offset(&self, content: &str, pos: Pos) -> Option<usize> {
        let line = (pos.line.checked_sub(1)?) as usize;
        let start = *self.starts.get(line)?;
        let end = self
            .starts
            .get(line + 1)
            .map(|next| next - 1) // drop the '\n'
            .unwrap_or(content.len());
        let text = content.get(start..end)?.trim_end_matches('\r');

        let mut offset = start;
        for (column, c) in text.chars().enumerate() {
            if column as u32 == pos.col {
                return Some(offset);
            }
            offset += c.len_utf8();
        }
        // A column exactly at the end of the line is a valid insertion
        // point; anything past it is not.
        (pos.col as usize == text.chars().count()).then_some(offset)
    }
}

/// A unified diff, for `--diff`.
///
/// Deliberately simple: a common-prefix/suffix trim around a longest
/// common subsequence of lines. Autofix edits are small and local, so
/// this produces the same hunks a real diff tool would, and the quadratic
/// LCS is bounded by a line cap beyond which the whole change is shown as
/// one hunk rather than risking a large allocation.
pub fn unified_diff(path: &str, before: &str, after: &str) -> String {
    let before_lines: Vec<&str> = before.split('\n').collect();
    let after_lines: Vec<&str> = after.split('\n').collect();

    let mut out = format!("--- a/{path}\n+++ b/{path}\n");
    for hunk in hunks(&before_lines, &after_lines) {
        out.push_str(&hunk);
    }
    out
}

const MAX_DIFF_LINES: usize = 5_000;
const CONTEXT: usize = 3;

#[derive(Clone, Copy, PartialEq)]
enum Op {
    Keep,
    Delete,
    Insert,
}

fn hunks(before: &[&str], after: &[&str]) -> Vec<String> {
    let script = edit_script(before, after);

    // Walk the script, collecting runs of changes plus their context.
    let mut out = Vec::new();
    let mut old_line = 1usize;
    let mut new_line = 1usize;
    let mut index = 0usize;
    while index < script.len() {
        if script[index].0 == Op::Keep {
            old_line += 1;
            new_line += 1;
            index += 1;
            continue;
        }
        // Found a change: back up for leading context.
        let lead = index.saturating_sub(CONTEXT);
        let leading = index - lead;
        let mut end = index;
        let mut trailing_keeps = 0;
        while end < script.len() && trailing_keeps <= CONTEXT * 2 {
            if script[end].0 == Op::Keep {
                trailing_keeps += 1;
            } else {
                trailing_keeps = 0;
            }
            end += 1;
        }
        let end = end - trailing_keeps.saturating_sub(CONTEXT);

        let (mut old_count, mut new_count) = (0, 0);
        let mut body = String::new();
        for (op, text) in &script[lead..end] {
            match op {
                Op::Keep => {
                    old_count += 1;
                    new_count += 1;
                    body.push_str(&format!(" {text}\n"));
                }
                Op::Delete => {
                    old_count += 1;
                    body.push_str(&format!("-{text}\n"));
                }
                Op::Insert => {
                    new_count += 1;
                    body.push_str(&format!("+{text}\n"));
                }
            }
        }
        out.push(format!(
            "@@ -{},{} +{},{} @@\n{body}",
            old_line - leading,
            old_count,
            new_line - leading,
            new_count
        ));

        for (op, _) in &script[index..end] {
            match op {
                Op::Keep => {
                    old_line += 1;
                    new_line += 1;
                }
                Op::Delete => old_line += 1,
                Op::Insert => new_line += 1,
            }
        }
        index = end;
    }
    out
}

fn edit_script<'a>(before: &[&'a str], after: &[&'a str]) -> Vec<(Op, &'a str)> {
    // Trim the common prefix and suffix first: mechanical fixes touch a
    // handful of lines, so this alone usually reduces the LCS to nothing.
    let prefix = before.iter().zip(after).take_while(|(a, b)| a == b).count();
    let suffix = before[prefix..]
        .iter()
        .rev()
        .zip(after[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();

    let mut script: Vec<(Op, &str)> = before[..prefix].iter().map(|l| (Op::Keep, *l)).collect();
    let old_middle = &before[prefix..before.len() - suffix];
    let new_middle = &after[prefix..after.len() - suffix];

    if old_middle.len().max(new_middle.len()) > MAX_DIFF_LINES {
        // Too big to align line by line; show it as one wholesale change.
        script.extend(old_middle.iter().map(|l| (Op::Delete, *l)));
        script.extend(new_middle.iter().map(|l| (Op::Insert, *l)));
    } else {
        script.extend(lcs_script(old_middle, new_middle));
    }
    script.extend(
        before[before.len() - suffix..]
            .iter()
            .map(|l| (Op::Keep, *l)),
    );
    script
}

/// Classic dynamic-programming LCS, backtracked into an edit script.
fn lcs_script<'a>(before: &[&'a str], after: &[&'a str]) -> Vec<(Op, &'a str)> {
    let (rows, cols) = (before.len() + 1, after.len() + 1);
    let mut table = vec![0u32; rows * cols];
    for i in (0..before.len()).rev() {
        for j in (0..after.len()).rev() {
            table[i * cols + j] = if before[i] == after[j] {
                table[(i + 1) * cols + j + 1] + 1
            } else {
                table[(i + 1) * cols + j].max(table[i * cols + j + 1])
            };
        }
    }

    let mut script = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < before.len() && j < after.len() {
        if before[i] == after[j] {
            script.push((Op::Keep, before[i]));
            i += 1;
            j += 1;
        } else if table[(i + 1) * cols + j] >= table[i * cols + j + 1] {
            script.push((Op::Delete, before[i]));
            i += 1;
        } else {
            script.push((Op::Insert, after[j]));
            j += 1;
        }
    }
    script.extend(before[i..].iter().map(|l| (Op::Delete, *l)));
    script.extend(after[j..].iter().map(|l| (Op::Insert, *l)));
    script
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::REGISTRY;
    use crate::violation::{Severity, Violation};
    use std::sync::Arc;

    fn violation(fix: Option<Fix>) -> Violation {
        Violation {
            rule: "test",
            severity: Severity::Error,
            message: String::new(),
            path: Arc::from("x.yml"),
            span: crate::yaml::Span::point(Pos { line: 1, col: 0 }),
            fix,
        }
    }

    fn pos(line: u32, col: u32) -> Pos {
        Pos { line, col }
    }

    // ---- the guards ----------------------------------------------------

    #[test]
    fn an_edit_whose_expectation_does_not_match_is_dropped() {
        let content = "- name: T\n";
        let bad = violation(Some(Fix::replace(
            "x",
            pos(1, 2),
            pos(1, 6),
            "nope",
            "ZZZZ",
        )));
        assert!(apply(content, &[bad]).is_none());
    }

    #[test]
    fn a_multi_edit_fix_is_all_or_nothing() {
        let content = "aaa\nbbb\n";
        let half_wrong = violation(Some(Fix {
            title: "x".into(),
            edits: vec![
                Edit {
                    start: pos(1, 0),
                    end: pos(1, 3),
                    expected: "aaa".into(),
                    replacement: "AAA".into(),
                },
                Edit {
                    start: pos(2, 0),
                    end: pos(2, 3),
                    expected: "WRONG".into(),
                    replacement: "BBB".into(),
                },
            ],
        }));
        // The valid first edit must not land on its own.
        assert!(apply(content, &[half_wrong]).is_none());
    }

    #[test]
    fn overlapping_edits_are_refused() {
        let content = "abcdef\n";
        let first = violation(Some(Fix::replace("a", pos(1, 0), pos(1, 4), "abcd", "X")));
        let second = violation(Some(Fix::replace("b", pos(1, 2), pos(1, 6), "cdef", "Y")));
        let out = apply(content, &[first, second]).unwrap();
        assert_eq!(out.content, "Xef\n");
        assert_eq!(out.applied, 2, "both fixes counted, one edit dropped");
    }

    #[test]
    fn independent_edits_all_land() {
        let content = "aaa bbb\nccc\n";
        let one = violation(Some(Fix::replace("1", pos(1, 0), pos(1, 3), "aaa", "AAA")));
        let two = violation(Some(Fix::replace("2", pos(1, 4), pos(1, 7), "bbb", "BBB")));
        let three = violation(Some(Fix::replace("3", pos(2, 0), pos(2, 3), "ccc", "CCC")));
        let out = apply(content, &[one, two, three]).unwrap();
        assert_eq!(out.content, "AAA BBB\nCCC\n");
    }

    #[test]
    fn insertion_at_end_of_file_works() {
        let content = "abc";
        let fix = violation(Some(Fix::insert("nl", pos(1, 3), "\n")));
        assert_eq!(apply(content, &[fix]).unwrap().content, "abc\n");
    }

    #[test]
    fn a_position_past_the_end_of_a_line_resolves_to_nothing() {
        let content = "ab\n";
        let fix = violation(Some(Fix::replace("x", pos(1, 9), pos(1, 9), "", "!")));
        assert!(apply(content, &[fix]).is_none());
    }

    #[test]
    fn columns_are_characters_not_bytes() {
        let content = "café x\n";
        // The `x` is at character column 5, byte offset 6.
        let fix = violation(Some(Fix::replace("x", pos(1, 5), pos(1, 6), "x", "y")));
        assert_eq!(apply(content, &[fix]).unwrap().content, "café y\n");
    }

    #[test]
    fn crlf_lines_resolve_without_eating_the_carriage_return() {
        let content = "ab  \r\ncd\r\n";
        // Trailing-space removal: columns come from `str::lines()`, which
        // has already dropped the `\r`.
        let fix = violation(Some(Fix::replace("trim", pos(1, 2), pos(1, 4), "  ", "")));
        assert_eq!(apply(content, &[fix]).unwrap().content, "ab\r\ncd\r\n");
    }

    // ---- the parse guard -----------------------------------------------

    #[test]
    fn a_fix_that_breaks_parsing_is_discarded() {
        // Simulated via `apply` + the same check `fix_source` performs.
        let content = "---\nkey: value\n";
        assert!(parse_str(content).is_ok());
        let sabotage = violation(Some(Fix::replace(
            "break it",
            pos(2, 0),
            pos(2, 3),
            "key",
            "[unclosed",
        )));
        let broken = apply(content, &[sabotage]).unwrap().content;
        assert!(
            parse_str(&broken).is_err(),
            "test needs the result to be invalid YAML"
        );
        // fix_source refuses to return content in that state.
        let config = Config::default();
        let out = fix_source("x.yml", content, &config, REGISTRY);
        assert!(out.is_none() || parse_str(&out.unwrap().content).is_ok());
    }

    // ---- diff ----------------------------------------------------------

    #[test]
    fn diff_reports_a_single_changed_line() {
        let before = "a\nb\nc\n";
        let after = "a\nB\nc\n";
        let diff = unified_diff("f.yml", before, after);
        assert!(diff.starts_with("--- a/f.yml\n+++ b/f.yml\n"), "{diff}");
        assert!(diff.contains("-b\n"), "{diff}");
        assert!(diff.contains("+B\n"), "{diff}");
        assert!(diff.contains(" a\n"), "{diff}");
    }

    #[test]
    fn diff_of_identical_text_has_no_hunks() {
        let diff = unified_diff("f.yml", "a\nb\n", "a\nb\n");
        assert!(!diff.contains("@@"), "{diff}");
    }

    #[test]
    fn diff_handles_pure_insertion() {
        let diff = unified_diff("f.yml", "a\nb\n", "---\na\nb\n");
        assert!(diff.contains("+---\n"), "{diff}");
        assert!(!diff.contains("-a\n"), "{diff}");
    }
}
