//! `# noqa` inline suppression comments.
//!
//! Convention (matching ansible-lint/flake8): a trailing `# noqa` on a
//! line suppresses every finding anchored to that line; `# noqa:
//! rule,rule2` suppresses only the named rules, matched the same way
//! `skip_list` entries are (full id, base id, or a rule tag — see
//! [`crate::config::id_matches`]).
//!
//! Detection is purely textual, scanning raw lines rather than the parsed
//! tree — the same tradeoff ansible-lint itself makes. This means a `#`
//! inside a quoted scalar is not distinguished from a real comment. That
//! is an accepted imprecision: noqa comments are a convention placed at
//! the end of a real source line, not fabricated inside string content,
//! so it is not a practical problem.

use std::collections::HashMap;

use crate::config::id_matches;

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
    let mut map = NoqaMap::new();
    for (idx, line) in content.lines().enumerate() {
        if let Some((_, directive)) = find_directive(line) {
            map.insert(idx as u32 + 1, directive);
        }
    }
    map
}

/// Whether a finding at `line` is suppressed by a directive on that line.
pub fn is_suppressed(map: &NoqaMap, line: u32, full_id: &str, base_id: &str) -> bool {
    match map.get(&line) {
        None => false,
        Some(Directive::All) => true,
        Some(Directive::Rules(patterns)) => patterns
            .iter()
            .any(|pattern| id_matches(pattern, full_id, base_id, &[])),
    }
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
                let after = after.trim_start();
                let directive = match after.strip_prefix(':') {
                    Some(rule_part) => {
                        let ids: Vec<String> = rule_part
                            .split(',')
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .collect();
                        if ids.is_empty() {
                            Directive::All
                        } else {
                            Directive::Rules(ids)
                        }
                    }
                    None => Directive::All,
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

    #[test]
    fn is_suppressed_matches_full_and_base_ids() {
        let map = parse("x: 1  # noqa: fqcn\n");
        assert!(is_suppressed(&map, 1, "fqcn[action-core]", "fqcn"));
        assert!(!is_suppressed(&map, 1, "name[missing]", "name"));
        assert!(!is_suppressed(&map, 2, "fqcn[action-core]", "fqcn"));
    }
}
