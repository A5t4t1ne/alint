//! `# noqa` inline suppression comments.
//!
//! Convention (matching ansible-lint/flake8): a trailing `# noqa` on a
//! line suppresses every finding anchored to that line; `# noqa:
//! rule,rule2` suppresses only the named rules, matched the same way
//! `skip_list` entries are (full id, base id, or a rule tag — see
//! [`crate::config::id_matches`]).
//!
//! A directive's *reach* is not always just its own line, though: a
//! task- or play-scoped finding is checked against every line of the
//! enclosing task/play, not only the finding's own anchor line —
//! matching ansible-lint's own model, which unions every `# noqa`
//! comment found anywhere inside a task's YAML node and applies it to
//! the whole task. See [`crate::rules::Ctx::enter_scope`] and
//! [`is_suppressed`].
//!
//! Detection of the directive itself is purely textual, scanning raw
//! lines rather than the parsed tree — the same tradeoff ansible-lint
//! itself makes. This means a `#` inside a quoted scalar is not
//! distinguished from a real comment. That is an accepted imprecision:
//! noqa comments are a convention placed at the end of a real source
//! line, not fabricated inside string content, so it is not a practical
//! problem.

use std::collections::HashMap;

use crate::config::id_matches;
use crate::upstream::Upstream;
use crate::yaml::Span;

/// Rule ids ansible-lint has retired, and what each is called now
/// (upstream's `RENAMED_TAGS`): the numeric ids of old releases and a
/// handful of renamed rules. A `# noqa` or `skip_list` written with one
/// still means the rule it was renamed to.
pub const RENAMED_TAGS: &[(&str, &str)] = &[
    ("102", "no-jinja-when"),
    ("104", "deprecated-bare-vars"),
    ("105", "deprecated-module"),
    ("106", "role-name"),
    ("202", "risky-octal"),
    ("203", "no-tabs"),
    ("205", "playbook-extension"),
    ("206", "jinja[spacing]"),
    ("207", "jinja[invalid]"),
    ("208", "risky-file-permissions"),
    ("301", "no-changed-when"),
    ("302", "deprecated-command-syntax"),
    ("303", "command-instead-of-module"),
    ("304", "inline-env-var"),
    ("305", "command-instead-of-shell"),
    ("306", "risky-shell-pipe"),
    ("401", "latest[git]"),
    ("402", "latest[hg]"),
    ("403", "package-latest"),
    ("404", "no-relative-paths"),
    ("501", "partial-become"),
    ("502", "name[missing]"),
    ("503", "no-handler"),
    ("504", "deprecated-local-action"),
    ("505", "missing-import"),
    ("601", "literal-compare"),
    ("602", "empty-string-compare"),
    ("702", "meta-no-tags"),
    ("703", "meta-incorrect"),
    ("704", "meta-video-links"),
    ("911", "syntax-check"),
    ("deprecated-command-syntax", "no-free-form"),
    ("fqcn-builtins", "fqcn[action-core]"),
    ("git-latest", "latest[git]"),
    ("hg-latest", "latest[hg]"),
    ("no-jinja-nesting", "jinja[invalid]"),
    ("no-loop-var-prefix", "loop-var-prefix"),
    ("unnamed-task", "name[missing]"),
    ("var-spacing", "jinja[spacing]"),
];

/// The current name of a rule id that may be a retired one.
pub fn current_tag(tag: &str) -> Option<&'static str> {
    RENAMED_TAGS
        .iter()
        .find(|(old, _)| *old == tag)
        .map(|(_, new)| *new)
}

/// Retired ids used in `# noqa` comments: `(line, old, new)`.
pub fn outdated_tags(content: &str) -> Vec<(u32, String, &'static str)> {
    let mut found = Vec::new();
    for (idx, line) in content.lines().enumerate() {
        if let Some((_, Directive::Rules(_))) = find_directive(line) {
            for id in raw_ids(line) {
                if let Some(new) = current_tag(id) {
                    found.push((idx as u32 + 1, id.to_string(), new));
                }
            }
        }
    }
    found
}

/// The rule ids of a line's directive, as written.
fn raw_ids(line: &str) -> Vec<&str> {
    let Some(start) = line.find("# noqa").or_else(|| line.find("#noqa")) else {
        return Vec::new();
    };
    let after = &line[start..];
    let after = &after[after.find("noqa").map_or(0, |i| i + 4)..];
    after
        .trim_start()
        .trim_start_matches(':')
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .collect()
}

#[derive(Debug, Clone)]
pub enum Directive {
    /// Suppress every finding on the line.
    All,
    /// Suppress only findings matching one of these rule patterns.
    Rules(Vec<String>),
}

/// Line number (1-based) -> the directive found on that line.
pub type NoqaMap = HashMap<u32, Directive>;

pub fn parse(content: &str) -> NoqaMap {
    parse_as(content, Upstream::Latest)
}

/// [`parse`] the way the given ansible-lint release reads directives.
pub fn parse_as(content: &str, upstream: Upstream) -> NoqaMap {
    let mut map = NoqaMap::new();
    let lines: Vec<&str> = content.lines().collect();
    for (idx, line) in lines.iter().enumerate() {
        if let Some((_, directive)) = find_directive(line) {
            map.insert(idx as u32 + 1, directive);
        }
    }
    // A `# noqa` alone on its line (indentation aside) also covers the
    // next non-empty line — upstream's `_continue_skip_next_lines`, which
    // is how a comment above a multi-line value silences it. 6.x had no
    // such thing: there, the comment reaches only the node it is
    // attached to, which for a comment between two tasks is the first.
    if upstream == Upstream::V6 {
        return map;
    }
    let own_line: Vec<(usize, Directive)> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.trim_start().starts_with('#'))
        .filter_map(|(idx, line)| {
            let (hash, directive) = find_directive(line)?;
            (line[..hash].trim().is_empty() && line[hash + 1..].trim_start().len() >= 4)
                .then_some((idx, directive))
        })
        .collect();
    for (idx, directive) in own_line {
        let Some(next) = (idx + 1..lines.len()).find(|&i| !lines[i].trim().is_empty()) else {
            continue;
        };
        let line = next as u32 + 1;
        let merged = match (map.remove(&line), directive) {
            (None, directive) => directive,
            (Some(Directive::All), _) | (_, Directive::All) => Directive::All,
            (Some(Directive::Rules(mut ids)), Directive::Rules(more)) => {
                ids.extend(more);
                Directive::Rules(ids)
            }
        };
        map.insert(line, merged);
    }
    map
}

/// Whether a finding is suppressed by a directive anywhere within
/// `scope` (inclusive of both ends).
///
/// A single line — `scope.start.line == scope.end.line` — is the
/// original per-line convention: a `# noqa` suppresses only findings
/// anchored to that exact line. A wider scope is how a task-scoped
/// finding is checked: ansible-lint collects every `# noqa` comment
/// anywhere inside a task's YAML node and applies the union to the
/// whole task, so a directive on the `name:` line reaches a finding
/// several lines later in the same task — see [`crate::rules::Ctx::
/// enter_scope`] for where that range comes from.
pub fn is_suppressed(map: &NoqaMap, scope: Span, full_id: &str, base_id: &str) -> bool {
    (scope.start.line..=scope.end.line).any(|line| match map.get(&line) {
        None => false,
        Some(Directive::All) => true,
        Some(Directive::Rules(patterns)) => patterns
            .iter()
            .any(|pattern| id_matches(pattern, full_id, base_id, &[])),
    })
}

/// Find a `# noqa` (optionally `: rule,rule`) directive on one line,
/// together with the byte offset of its `#`.
///
/// The offset is what the LSP server's quick fixes edit against: adding a
/// rule to an existing directive means rewriting from that `#` to the end
/// of the line, and doing that from this function keeps one definition of
/// the syntax instead of a second, drifting copy in the server.
pub fn find_directive(line: &str) -> Option<(usize, Directive)> {
    let mut search_from = 0usize;
    loop {
        let hash_rel = line[search_from..].find('#')?;
        let hash_pos = search_from + hash_rel;
        let rest = line[hash_pos + 1..].trim_start();
        if rest.len() >= 4 && rest.as_bytes()[..4].eq_ignore_ascii_case(b"noqa") {
            let after = &rest[4..];
            // Reject `noqable`/`noqa2`: "noqa" must end at a word boundary.
            let word_boundary = after
                .chars()
                .next()
                .map_or(true, |c| !(c.is_ascii_alphanumeric() || c == '_'));
            if word_boundary {
                // The colon is optional upstream: `# noqa: rule` and
                // `# noqa rule` are the same directive — ansible-lint's
                // own parser strips leading spaces *and* colons
                // (`noqa_text.lstrip(" :")`) before splitting on
                // whitespace, indifferent to which one separates "noqa"
                // from the rule list. Requiring the colon here meant a
                // bare `# noqa yaml[line-length]` fell through to "no
                // rule list" and was read as suppressing everything —
                // caught on a real project where that form suppressed
                // an unrelated `var-naming` finding several lines away
                // once the fix below let a directive reach its whole
                // task rather than just its own line.
                let rule_part = after.trim_start().trim_start_matches(':').trim_start();
                let ids: Vec<String> = rule_part
                    .split(|c: char| c == ',' || c.is_whitespace())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|id| current_tag(id).unwrap_or(id).to_string())
                    .collect();
                let directive = if ids.is_empty() {
                    Directive::All
                } else {
                    Directive::Rules(ids)
                };
                return Some((hash_pos, directive));
            }
        }
        search_from = hash_pos + 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 6.x did not carry a `# noqa` on a line of its own to the next one.
    #[test]
    fn an_own_line_directive_reaches_the_next_line_since_24() {
        let src = "- name: A\n  command: x\n# noqa: no-changed-when\n- name: B\n";
        assert!(parse(src).contains_key(&4));
        assert!(!parse_as(src, Upstream::V6).contains_key(&4));
        assert!(parse_as(src, Upstream::V6).contains_key(&3));
    }

    #[test]
    fn blanket_and_specific_directives() {
        assert!(matches!(
            find_directive("command: rm -rf /  # noqa"),
            Some((_, Directive::All))
        ));
        assert!(matches!(
            find_directive("command: rm -rf /  # noqa: command-instead-of-module"),
            Some((_, Directive::Rules(_)))
        ));
        assert!(find_directive("command: rm -rf /").is_none());
    }

    #[test]
    fn case_insensitive_and_word_boundary() {
        assert!(find_directive("x: 1  # NOQA").is_some());
        assert!(find_directive("x: 1  # noqable").is_none());
        assert!(find_directive("x: 1  # noqa2").is_none());
    }

    #[test]
    fn rule_list_is_comma_separated_and_trimmed() {
        match find_directive("x: 1 # noqa: fqcn, name[casing]") {
            Some((_, Directive::Rules(ids))) => assert_eq!(ids, vec!["fqcn", "name[casing]"]),
            other => panic!("expected Rules directive, got {other:?}"),
        }
    }

    /// The colon is optional upstream (`skip_utils.py` strips leading
    /// spaces and colons alike before splitting), so `# noqa rule` must
    /// parse the same as `# noqa: rule` — not fall back to "suppress
    /// everything". A real `.yml` (ovirt) uses exactly this form.
    #[test]
    fn colon_is_optional_before_the_rule_list() {
        match find_directive("x: 1  # noqa yaml[line-length]") {
            Some((_, Directive::Rules(ids))) => assert_eq!(ids, vec!["yaml[line-length]"]),
            other => panic!("expected Rules directive, got {other:?}"),
        }
        // Several rules, whitespace-separated, still with no colon.
        match find_directive("x: 1  # noqa fqcn name[casing]") {
            Some((_, Directive::Rules(ids))) => assert_eq!(ids, vec!["fqcn", "name[casing]"]),
            other => panic!("expected Rules directive, got {other:?}"),
        }
        // Truly nothing after "noqa" is still a blanket directive.
        assert!(matches!(
            find_directive("x: 1  # noqa"),
            Some((_, Directive::All))
        ));
    }

    #[test]
    fn directive_offset_points_at_the_hash() {
        let line = "x: 1  # noqa: fqcn";
        let (offset, _) = find_directive(line).unwrap();
        assert_eq!(&line[offset..], "# noqa: fqcn");

        // A `#` earlier in the line must not be mistaken for the comment.
        let line = "msg: 'a # b'  # noqa";
        let (offset, _) = find_directive(line).unwrap();
        assert_eq!(&line[offset..], "# noqa");
    }

    #[test]
    fn parse_maps_by_line_number() {
        let map = parse("a: 1\nb: 2  # noqa\nc: 3\n");
        assert!(!map.contains_key(&1));
        assert!(matches!(map.get(&2), Some(Directive::All)));
        assert!(!map.contains_key(&3));
    }

    fn line(n: u32) -> Span {
        Span::point(crate::yaml::Pos { line: n, col: 0 })
    }

    #[test]
    fn is_suppressed_matches_full_and_base_ids() {
        let map = parse("x: 1  # noqa: fqcn\n");
        assert!(is_suppressed(&map, line(1), "fqcn[action-core]", "fqcn"));
        assert!(!is_suppressed(&map, line(1), "name[missing]", "name"));
        assert!(!is_suppressed(&map, line(2), "fqcn[action-core]", "fqcn"));
    }

    #[test]
    fn is_suppressed_scans_a_multi_line_scope() {
        // A directive on the task's first line reaches a finding
        // anchored several lines later, as long as both fall within the
        // scope passed in — mirroring a task-scoped finding.
        let map = parse("- name: T  # noqa: no-changed-when\n  ansible.builtin.command: x\n");
        let scope = Span {
            start: crate::yaml::Pos { line: 1, col: 0 },
            end: crate::yaml::Pos { line: 2, col: 0 },
        };
        assert!(is_suppressed(
            &map,
            scope,
            "no-changed-when",
            "no-changed-when"
        ));
        // A rule not named on that line, and not covered by `All`,
        // still fires.
        assert!(!is_suppressed(
            &map,
            scope,
            "risky-shell-pipe",
            "risky-shell-pipe"
        ));
        // Outside the scope, the same directive does not reach.
        assert!(!is_suppressed(
            &map,
            line(3),
            "no-changed-when",
            "no-changed-when"
        ));
    }
}
