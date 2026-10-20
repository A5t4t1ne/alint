//! `meta-no-tags` — a role's Galaxy tags (`galaxy_info.galaxy_tags`, and
//! the older `categories`, which itself is reported) must be a list of
//! lowercase alphanumeric strings.

use super::schema::json::J;
use crate::ansible::{FileKind, LintFile};
use crate::config::Profile;
use crate::rules::{Ctx, Rule};
use crate::yaml::Node;

pub struct MetaNoTagsRule;

const ID: &str = "meta-no-tags";

impl Rule for MetaNoTagsRule {
    fn id(&self) -> &'static str {
        ID
    }

    fn description(&self) -> &'static str {
        "Tags must contain lowercase letters and digits only"
    }

    fn profile(&self) -> Option<Profile> {
        Some(Profile::Shared)
    }

    fn tags(&self) -> &'static [&'static str] {
        &["metadata"]
    }

    fn check_document(&self, file: &LintFile, ctx: &mut Ctx) {
        if file.kind != FileKind::Meta {
            return;
        }
        let Some(galaxy_info) = file.root.and_then(|root| root.get("galaxy_info")) else {
            return;
        };
        // Upstream skips an empty or false `galaxy_info`.
        if !galaxy_info.py_truthy() {
            return;
        }
        let mut tags: Vec<&Node> = Vec::new();
        if let Some((key, value)) = galaxy_info.entry("galaxy_tags") {
            match value.as_seq() {
                Some(items) => tags.extend(items),
                None => ctx.report(ID, key.span, "Expected 'galaxy_tags' to be a list"),
            }
        }
        if let Some((key, value)) = galaxy_info.entry("categories") {
            ctx.report(ID, key.span, "Use 'galaxy_tags' rather than 'categories'");
            match value.as_seq() {
                Some(items) => tags.extend(items),
                None => ctx.report(ID, key.span, "Expected 'categories' to be a list"),
            }
        }
        for tag in tags {
            match tag.as_str() {
                Some(text) if is_valid_tag(text) => {}
                Some(text) => ctx.report(
                    ID,
                    tag.span,
                    format!(
                        "Tags must contain lowercase letters and digits only., invalid: '{text}'"
                    ),
                ),
                // Python's `str()` of the value, which for anything but a
                // string is its `repr()`.
                None => {
                    let shown = J::from_node(tag).map_or_else(String::new, |value| value.repr());
                    ctx.report(ID, tag.span, format!("Tags must be strings: '{shown}'"));
                }
            }
        }
    }
}

fn is_valid_tag(tag: &str) -> bool {
    !tag.is_empty()
        && tag
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use crate::rules::testutil::lint;

    fn found(src: &str) -> Vec<u32> {
        let mut lines: Vec<u32> = lint("roles/r/meta/main.yml", src)
            .into_iter()
            .filter(|(id, _)| id == "meta-no-tags")
            .map(|(_, line)| line)
            .collect();
        lines.sort_unstable();
        lines
    }

    #[test]
    fn tags_must_be_a_list_of_lowercase_alphanumerics() {
        let src = "---\ngalaxy_info:\n  galaxy_tags: [false, database, \"my s q l\", MYTAG]\n  categories: networking\n";
        // `false`, `my s q l` and `MYTAG`; then `categories` itself and
        // its not being a list.
        assert_eq!(found(src), [3, 3, 3, 4, 4]);
        assert!(found("---\ngalaxy_info:\n  galaxy_tags: [web, db2]\n").is_empty());
        assert_eq!(found("---\ngalaxy_info:\n  galaxy_tags: web\n"), [3]);
        assert!(found("---\ngalaxy_info: {}\n").is_empty());
    }
}
