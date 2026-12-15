//! `galaxy` — a collection's `galaxy.yml` must carry what Ansible Galaxy
//! needs to publish it.
//!
//! Everything here is about the *manifest*, not about Ansible code, and
//! most of it only bites at publication time — which is the point.
//! Finding out that a collection has no license or an unpublishable tag
//! at the moment `ansible-galaxy publish` rejects it is expensive; the
//! same finding in CI is free.
//!
//! Two of these checks — `[no-changelog]` and `[no-runtime]` — are
//! statements about the files *around* `galaxy.yml`, so they need a
//! [`Workspace`](crate::ansible::Workspace) and stay silent without one
//! (in the language server, for instance, or when linting a buffer in a
//! test). Reporting a missing file that may well exist would be worse
//! than not reporting it at all.

use crate::ansible::{FileKind, LintFile};
use crate::config::Profile;
use crate::rules::{Ctx, Rule};
use crate::upstream::Upstream;
use crate::yaml::{Node, Span};

/// Tags Ansible Automation Hub certifies against. A collection carrying
/// none of them cannot be categorized, so Galaxy asks for at least one.
const REQUIRED_TAGS: &[&str] = &[
    "application",
    "cloud",
    "database",
    "eda",
    "infrastructure",
    "linux",
    "monitoring",
    "networking",
    "security",
    "storage",
    "tools",
    "windows",
];

/// Galaxy's own limits on the `tags` list.
const MAX_TAG_LENGTH: usize = 64;
const MAX_TAG_COUNT: usize = 20;

/// Where a changelog may live, in the order ansible-galaxy looks.
const CHANGELOG_PATHS: &[&str] = &[
    "changelogs/changelog.yaml",
    "changelogs/changelog.yml",
    "CHANGELOG.rst",
    "CHANGELOG.md",
];

pub struct GalaxyRule;

impl Rule for GalaxyRule {
    fn id(&self) -> &'static str {
        "galaxy"
    }

    fn description(&self) -> &'static str {
        "Confirm that a collection's metadata is valid"
    }

    fn profile(&self) -> Option<Profile> {
        Some(Profile::Basic)
    }

    fn tags(&self) -> &'static [&'static str] {
        &["metadata"]
    }

    fn check_document(&self, file: &LintFile, ctx: &mut Ctx) {
        if file.kind != FileKind::Galaxy {
            return;
        }
        let Some(root) = file.root.filter(|root| root.as_map().is_some()) else {
            return;
        };
        // Findings about a key that is *absent* have no token to point
        // at, so they anchor at the top of the manifest.
        let manifest = Span::point(root.span.start);

        // What came with 24.x: `changelogs/changelog.yml` as a changelog,
        // `eda` as a tag, the tag format, length and count checks, and
        // `version-incorrect` made the opt-in `galaxy-version-incorrect`.
        let v6 = file.upstream < Upstream::V24;
        check_dependencies(root, ctx);

        let changelogs: Vec<&str> = CHANGELOG_PATHS
            .iter()
            .copied()
            .filter(|path| !v6 || *path != "changelogs/changelog.yml")
            .collect();
        if file.workspace.is_known() && !changelogs.iter().any(|path| file.workspace.has_file(path))
        {
            ctx.report(
                "galaxy[no-changelog]",
                manifest,
                format!("No changelog found; add one of {}", changelogs.join(", ")),
            );
        }

        check_tags(root, manifest, v6, ctx);

        if !root.has("version") {
            ctx.report(
                "galaxy[version-missing]",
                manifest,
                "`galaxy.yml` should have a `version` key",
            );
            // Without a version this is not a publishable collection at
            // all, so the remaining publication checks would just be
            // noise on top of the one thing that has to be fixed first.
            return;
        }

        // 6.x wanted a collection at 1.0.0 or later; 24.x made that the
        // opt-in `galaxy-version-incorrect`, which alint does not have.
        if v6 {
            if let Some(version) = root.get("version").filter(|v| is_before_1_0_0(v)) {
                ctx.report(
                    "galaxy[version-incorrect]",
                    version.span,
                    "The collection's version should be 1.0.0 or later",
                );
            }
        }

        if file.workspace.is_known() && !file.workspace.has_file("meta/runtime.yml") {
            ctx.report(
                "galaxy[no-runtime]",
                manifest,
                "`meta/runtime.yml` not found; a collection must declare `requires_ansible`",
            );
        }
        // Both came with 25.x, when the schema stopped requiring
        // `repository` itself.
        if file.upstream < Upstream::V25 {
            return;
        }
        if !root.has("repository") {
            ctx.report(
                "galaxy[no-repository]",
                manifest,
                "`galaxy.yml` should have a `repository` key for publication to Galaxy",
            );
        }
        if !root.has("license") && !root.has("license_file") {
            ctx.report(
                "galaxy[no-license]",
                manifest,
                "`galaxy.yml` should have a `license` or `license_file` key for publication to Galaxy",
            );
        }
    }
}

/// A dependency whose version range is blank pins nothing, which is
/// almost always a half-finished edit rather than a deliberate "any
/// version will do" (that is spelled `"*"`).
fn check_dependencies(root: &Node, ctx: &mut Ctx) {
    let Some(entries) = root.get("dependencies").and_then(Node::as_map) else {
        return;
    };
    for (name, version) in entries {
        let blank = match &version.value {
            crate::yaml::Value::Str(text) => text.trim().is_empty(),
            _ => version.is_null(),
        };
        if blank {
            ctx.report(
                "galaxy[invalid-dependency-version]",
                version.span,
                format!(
                    "Dependency `{}` has an empty version range",
                    name.as_str().unwrap_or("?")
                ),
            );
        }
    }
}

/// Whether a `version` is below 1.0.0 the way ansible-lint 6.x compared
/// versions: its dot-separated parts against `1`, `0`, `0`, as strings,
/// so `0.10.0` is below and `10.0.0` is not.
pub(crate) fn is_before_1_0_0(version: &Node) -> bool {
    let text = match &version.value {
        crate::yaml::Value::Str(text) => text.clone(),
        crate::yaml::Value::Int(i) => i.to_string(),
        crate::yaml::Value::Float(f) => f.to_string(),
        _ => return false,
    };
    let parts: Vec<&str> = text.split('.').collect();
    parts < vec!["1", "0", "0"]
}

fn check_tags(root: &Node, manifest: Span, v6: bool, ctx: &mut Ctx) {
    let entry = root.entry("tags");
    let tags: &[Node] = entry
        .map(|(_, value)| value)
        .and_then(Node::as_seq)
        .unwrap_or(&[]);
    // Point at the `tags:` key when there is one; a collection with no
    // tags at all has only the manifest to blame.
    let tags_span = entry.map_or(manifest, |(key, _)| key.span);

    // `eda` joined the list in 24.x.
    let required: Vec<&str> = REQUIRED_TAGS
        .iter()
        .copied()
        .filter(|tag| !v6 || *tag != "eda")
        .collect();
    if !tags
        .iter()
        .filter_map(Node::as_str)
        .any(|tag| required.contains(&tag))
    {
        ctx.report(
            "galaxy[tags]",
            tags_span,
            format!(
                "Collections should carry at least one categorizing tag: {}",
                required.join(", ")
            ),
        );
    }
    // The format, length and count checks came with 24.x too.
    if v6 {
        return;
    }

    for tag in tags {
        let Some(text) = tag.as_str() else { continue };
        if !is_valid_tag(text) {
            ctx.report(
                "galaxy[tags-format]",
                tag.span,
                format!(
                    "Tags must be lowercase alphanumerics and single underscores, starting with a letter (found `{text}`)"
                ),
            );
        }
        if text.chars().count() > MAX_TAG_LENGTH {
            ctx.report(
                "galaxy[tags-length]",
                tag.span,
                format!("Tags must not exceed {MAX_TAG_LENGTH} characters (found `{text}`)"),
            );
        }
    }

    if tags.len() > MAX_TAG_COUNT {
        ctx.report(
            "galaxy[tags-count]",
            tags_span,
            format!(
                "A collection must not carry more than {MAX_TAG_COUNT} tags (found {})",
                tags.len()
            ),
        );
    }
}

/// Galaxy's tag grammar: `^(?!.*__)[a-z][0-9a-z_]*$`. The double
/// underscore is excluded anywhere in the tag, not just at the start —
/// it is reserved for Galaxy's own internal names.
fn is_valid_tag(tag: &str) -> bool {
    !tag.contains("__")
        && tag.starts_with(|c: char| c.is_ascii_lowercase())
        && tag
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::testutil::{has_rule, lint};

    const PATH: &str = "galaxy.yml";

    /// 6.x compared versions part by part, as strings.
    #[test]
    fn versions_below_1_0_0_as_ansible_lint_6_compared_them() {
        let below = |version: &str| {
            let parsed = crate::yaml::parse_str(&format!("v: {version}\n")).unwrap();
            is_before_1_0_0(parsed.docs[0].get("v").unwrap())
        };
        assert!(below("0.9.0"));
        assert!(below("0.10.0"));
        assert!(!below("1.0.0"));
        assert!(!below("1.0.1"));
        assert!(!below("10.0.0"));
        assert!(!below("9.0.0"));
    }

    /// A manifest with nothing wrong in it *as a document* — the
    /// filesystem-dependent checks cannot fire through `lint`, which is
    /// exactly the degradation this rule documents.
    const COMPLETE: &str = "---\nnamespace: acme\nname: infra\nversion: 1.0.0\nrepository: https://example.com/acme/infra\nlicense:\n  - MIT\ntags:\n  - linux\n";

    #[test]
    fn a_complete_manifest_is_clean() {
        let results = lint(PATH, COMPLETE);
        assert!(
            !results.iter().any(|(id, _)| id.starts_with("galaxy")),
            "{results:?}"
        );
    }

    #[test]
    fn missing_publication_keys_are_reported() {
        let results = lint(
            PATH,
            "---\nnamespace: acme\nname: infra\nversion: 1.0.0\ntags:\n  - linux\n",
        );
        assert!(has_rule(&results, "galaxy[no-license]"));
        assert!(has_rule(&results, "galaxy[no-repository]"));
    }

    #[test]
    fn a_missing_version_stops_the_publication_checks() {
        let results = lint(
            PATH,
            "---\nnamespace: acme\nname: infra\ntags:\n  - linux\n",
        );
        assert!(has_rule(&results, "galaxy[version-missing]"));
        // Reporting every other publication gap on top would bury it.
        assert!(!has_rule(&results, "galaxy[no-license]"));
        assert!(!has_rule(&results, "galaxy[no-repository]"));
    }

    #[test]
    fn tag_spelling_is_checked() {
        let results = lint(
            PATH,
            "---\nnamespace: acme\nname: infra\nversion: 1.0.0\nrepository: r\nlicense: MIT\ntags:\n  - user-management\n  - linux\n",
        );
        assert!(has_rule(&results, "galaxy[tags-format]"));
        // One valid categorizing tag is enough.
        assert!(!has_rule(&results, "galaxy[tags]"));
    }

    #[test]
    fn tag_rules_match_galaxys_grammar() {
        for valid in ["linux", "user_management", "web2", "a"] {
            assert!(is_valid_tag(valid), "{valid} should be valid");
        }
        for invalid in ["user-management", "User", "2fast", "a__b", "", "_x"] {
            assert!(!is_valid_tag(invalid), "{invalid} should be invalid");
        }
    }

    #[test]
    fn an_uncategorized_collection_is_reported() {
        let results = lint(
            PATH,
            "---\nnamespace: acme\nname: infra\nversion: 1.0.0\nrepository: r\nlicense: MIT\ntags:\n  - internal\n",
        );
        assert!(has_rule(&results, "galaxy[tags]"));
    }

    #[test]
    fn a_blank_dependency_range_is_reported() {
        let results = lint(
            PATH,
            "---\nnamespace: acme\nname: infra\nversion: 1.0.0\nrepository: r\nlicense: MIT\ntags:\n  - linux\ndependencies:\n  acme.other: \"\"\n",
        );
        assert!(has_rule(&results, "galaxy[invalid-dependency-version]"));
    }

    #[test]
    fn only_galaxy_manifests_are_checked() {
        let results = lint("meta/main.yml", "---\nnamespace: acme\n");
        assert!(!results.iter().any(|(id, _)| id.starts_with("galaxy")));
    }
}
