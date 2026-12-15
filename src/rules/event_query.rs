//! `event-query` (26.x) — AAP's indirect node counting file,
//! `extensions/audit/event_query.yml`: each key a module's FQCN, each
//! entry a `query` (jq) whose output has `name`, `canonical_facts` with
//! at least one non-null field, and `facts` with a `device_type` from the
//! normalized taxonomy. The query is read as upstream reads it: tokens,
//! not jq.

use crate::ansible::LintFile;
use crate::config::Profile;
use crate::rules::{Ctx, Rule};
use crate::upstream::Upstream;
use crate::yaml::Value;

pub struct EventQueryRule;

const DEVICE_TYPES: &[&str] = &[
    "virtual_machine",
    "bare_metal",
    "container",
    "switch",
    "router",
    "firewall",
    "load_balancer",
    "access_point",
    "cloud_instance",
    "cloud_service",
    "serverless_function",
    "storage_array",
    "storage_node",
    "controller",
    "appliance",
    "management_server",
    "esxi_host",
    "vcenter_appliance",
    "cluster",
    "resource_pool",
    "datastore",
    "folder",
    "organizational_unit",
    "resource",
    "endpoint",
    "sensor",
];

impl Rule for EventQueryRule {
    fn id(&self) -> &'static str {
        "event-query"
    }

    fn description(&self) -> &'static str {
        "Performs static pattern checks on extensions/audit/event_query.yml for AAP indirect node counting"
    }

    // In no upstream profile: it runs only when none is selected.
    fn profile(&self) -> Option<Profile> {
        Some(Profile::Production)
    }

    fn tags(&self) -> &'static [&'static str] {
        &["metadata", "aap"]
    }

    fn check_document(&self, file: &LintFile, ctx: &mut Ctx) {
        if file.upstream < Upstream::Latest || !is_event_query_file(file.rel_path) {
            return;
        }
        let Some(entries) = file.root.and_then(|root| root.as_map()) else {
            return;
        };
        for (key, entry) in entries {
            let span = key.span;
            let Some(module) = key.as_str() else {
                let shown = crate::rules::schema::json::J::from_node(key)
                    .map_or_else(String::new, |v| v.repr());
                ctx.report(
                    "event-query[module-key-format]",
                    span,
                    format!("Module key '{shown}' is not a valid FQCN. Expected format: namespace.collection.module_name"),
                );
                continue;
            };
            if module.starts_with("__") {
                continue;
            }
            if !is_fqcn(module) {
                ctx.report(
                    "event-query[module-key-format]",
                    span,
                    format!("Module key '{module}' is not a valid FQCN. Expected format: namespace.collection.module_name"),
                );
            }
            if entry.as_map().is_none() {
                ctx.report(
                    "event-query[invalid-entry]",
                    span,
                    format!("Module '{module}' entry must be a mapping."),
                );
                continue;
            }
            let query = entry.get("query");
            if missing_query(query) {
                ctx.report(
                    "event-query[missing-query]",
                    span,
                    format!("Module '{module}' is missing required 'query' field."),
                );
                continue;
            }
            let Some(text) = query.and_then(|q| q.as_str()) else {
                ctx.report(
                    "event-query[invalid-query-type]",
                    span,
                    format!("Module '{module}' query must be a string."),
                );
                continue;
            };
            for field in ["name", "canonical_facts", "facts"] {
                if !has_field(text, field) {
                    ctx.report(
                        "event-query[query-missing-field]",
                        span,
                        format!(
                            "Module '{module}' query output is missing required field '{field}'."
                        ),
                    );
                }
            }
            match braced_block(text, "canonical_facts") {
                Some(content) => {
                    if object_fields(&content).iter().all(|(_, value)| value == "null") {
                        ctx.report(
                            "event-query[canonical-facts-empty]",
                            span,
                            format!("Module '{module}' canonical_facts must define at least one non-null unique identifier."),
                        );
                    }
                }
                None if has_field(text, "canonical_facts") => ctx.report(
                    "event-query[canonical-facts-empty]",
                    span,
                    format!("Module '{module}' canonical_facts must be an object with at least one unique identifier field."),
                ),
                None => {}
            }
            let facts = braced_block(text, "facts")
                .map(|content| object_fields(&content))
                .unwrap_or_default();
            match facts.iter().find(|(name, _)| name == "device_type") {
                None => ctx.report(
                    "event-query[device-type-missing]",
                    span,
                    format!("Module '{module}' query output should include 'device_type' in the facts section."),
                ),
                Some((_, value))
                    if !DEVICE_TYPES.iter().any(|t| *value == format!("\"{t}\"")) =>
                {
                    ctx.report(
                        "event-query[device-type]",
                        span,
                        format!(
                            "Module '{module}' uses device_type '{value}' which must be a quoted literal from the normalized taxonomy. Valid types include: virtual_machine, bare_metal, container, switch, router, firewall, cloud_instance, esxi_host, vcenter_appliance, cluster, resource, endpoint. See event_query.md for the full list."
                        ),
                    );
                }
                Some(_) => {}
            }
        }
    }
}

/// Upstream's "missing": no `query`, or an empty string.
fn missing_query(query: Option<&crate::yaml::Node>) -> bool {
    match query {
        None => true,
        Some(node) => matches!(&node.value, Value::Str(text) if text.is_empty()),
    }
}

/// `event_query.yml` in an `extensions/audit` directory.
fn is_event_query_file(rel_path: &str) -> bool {
    let parts: Vec<&str> = rel_path.split('/').collect();
    parts.last() == Some(&"event_query.yml")
        && parts
            .iter()
            .position(|part| *part == "extensions")
            .and_then(|at| parts.get(at + 1))
            == Some(&"audit")
}

/// `^[a-z_][a-z0-9_]*\.[a-z_][a-z0-9_]*\.[a-z_][a-z0-9_]*$`
fn is_fqcn(text: &str) -> bool {
    let parts: Vec<&str> = text.split('.').collect();
    parts.len() == 3
        && parts.iter().all(|part| {
            let mut chars = part.chars();
            chars
                .next()
                .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
                && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        })
}

/// `\b{field}\s*:` anywhere in the query.
fn has_field(text: &str, field: &str) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    text.match_indices(field).any(|(at, _)| {
        let before_ok = text[..at].chars().next_back().map_or(true, |c| !word(c));
        let after = text[at + field.len()..].trim_start();
        before_ok && after.starts_with(':')
    })
}

/// The query's tokens, comments left out: a quoted string, a comment to
/// the end of the line, one of `{}[](),:`, or a run of anything else.
fn tokens(text: &str) -> Vec<String> {
    const PUNCT: &str = "{}[](),:";
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c == '"' {
            // A string, if it is closed; else a word like any other.
            let mut j = i + 1;
            let mut closed = None;
            while j < chars.len() {
                match chars[j] {
                    '\\' => j += 2,
                    '"' => {
                        closed = Some(j);
                        break;
                    }
                    _ => j += 1,
                }
            }
            if let Some(end) = closed {
                out.push(chars[i..=end].iter().collect());
                i = end + 1;
                continue;
            }
        }
        if c == '#' {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if PUNCT.contains(c) {
            out.push(c.to_string());
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && !chars[i].is_whitespace() && !PUNCT.contains(chars[i]) {
            i += 1;
        }
        out.push(chars[start..i].iter().collect());
    }
    out
}

/// The tokens of the literal object after `keyword: {`, joined by spaces.
fn braced_block(text: &str, keyword: &str) -> Option<String> {
    let tokens = tokens(text);
    for index in 0..tokens.len().saturating_sub(2) {
        if tokens[index] != keyword || tokens[index + 1] != ":" || tokens[index + 2] != "{" {
            continue;
        }
        let mut depth = 1;
        let start = index + 3;
        for end in start..tokens.len() {
            match tokens[end].as_str() {
                "{" => depth += 1,
                "}" => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(tokens[start..end].join(" "));
                    }
                }
                _ => {}
            }
        }
    }
    None
}

/// An object's top-level `key: value` fields, values as their tokens.
fn object_fields(content: &str) -> Vec<(String, String)> {
    let mut fields: Vec<(String, String)> = Vec::new();
    let mut entry: Vec<String> = Vec::new();
    let mut depth = 0i32;
    for token in tokens(content)
        .into_iter()
        .chain(std::iter::once(",".to_string()))
    {
        if token == "," && depth == 0 {
            if entry.len() >= 3 && entry[1] == ":" {
                let key = entry[0].trim_matches('"').to_string();
                let value = entry[2..].join(" ");
                match fields.iter_mut().find(|(k, _)| *k == key) {
                    Some(existing) => existing.1 = value,
                    None => fields.push((key, value)),
                }
            }
            entry.clear();
            continue;
        }
        if matches!(token.as_str(), "{" | "[" | "(") {
            depth += 1;
        } else if matches!(token.as_str(), "}" | "]" | ")") {
            depth -= 1;
        }
        entry.push(token);
    }
    fields
}

#[cfg(test)]
mod tests {
    use crate::rules::testutil::lint;

    fn ids(src: &str) -> Vec<String> {
        lint("extensions/audit/event_query.yml", src)
            .into_iter()
            .map(|(id, _)| id)
            .filter(|id| id.starts_with("event-query"))
            .collect()
    }

    #[test]
    fn event_queries_are_checked_as_upstream_reads_them() {
        let good = "---\nacme.tools.vm:\n  query: >-\n    {name: .name, canonical_facts: {host: .host}, facts: {device_type: \"virtual_machine\"}}\n";
        assert!(ids(good).is_empty(), "{:?}", ids(good));
        let bad = "---\nAcme.vm:\n  query: >-\n    {name: .name, canonical_facts: {host: null}, facts: {device_type: .device_type}}\nacme.tools.other:\n  query: ''\nacme.tools.third: nope\n";
        assert_eq!(
            ids(bad),
            [
                "event-query[module-key-format]",
                "event-query[canonical-facts-empty]",
                "event-query[device-type]",
                "event-query[missing-query]",
                "event-query[invalid-entry]",
            ]
        );
        // Anywhere else, the file is just YAML.
        assert!(crate::rules::testutil::lint("event_query.yml", bad)
            .iter()
            .all(|(id, _)| !id.starts_with("event-query")));
    }
}
