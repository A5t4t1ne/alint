//! Small rules ansible-lint has had since 4.x or 6.x, reproduced as it
//! checks them: `no-tabs`, `playbook-extension`, `avoid-implicit`,
//! `meta-incorrect` and `meta-video-links`.

use crate::ansible::{FileKind, LintFile, Task};
use crate::config::Profile;
use crate::rules::{Ctx, Rule};
use crate::yaml::{Node, Span, Value};

// ---------------------------------------------------------------------------

/// `no-tabs` — a tab in a task's keys or values, outside a template.
pub struct NoTabsRule;

/// Values whose key says the tab is meant: what `lineinfile` matches or
/// writes. Upstream exempts these keys whatever the module.
const TAB_KEYS: &[&str] = &["insertafter", "insertbefore", "regexp", "line"];

impl Rule for NoTabsRule {
    fn id(&self) -> &'static str {
        "no-tabs"
    }

    fn description(&self) -> &'static str {
        "Tabs can cause unexpected display issues, use spaces"
    }

    fn tags(&self) -> &'static [&'static str] {
        &["formatting"]
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        let action = task.action.as_ref();
        for (key, value) in task.node.as_map().unwrap_or(&[]) {
            let Some(name) = key.as_str() else { continue };
            // A block's tasks are tasks of their own; the module's
            // arguments are looked at as Ansible parses them, below.
            if matches!(name, "block" | "rescue" | "always" | "args")
                || action.is_some_and(|action| action.key_span == key.span)
            {
                continue;
            }
            tabs(name, key, value, ctx);
        }
        let Some(action) = action else { return };
        if let Some(params) = action.params().and_then(Node::as_map) {
            for (key, value) in params {
                if let Some(name) = key.as_str() {
                    tabs(name, key, value, ctx);
                }
            }
        }
        if let (Some(raw), Some(node)) = (action.raw_params(), task.get(action.module)) {
            if has_tab(raw) {
                ctx.report("no-tabs", node.span, "Most files should not contain tabs.");
            }
        }
    }
}

/// Every tab under `key: value`, nested keys and values included.
fn tabs(name: &str, key: &Node, value: &Node, ctx: &mut Ctx) {
    if has_tab(name) {
        ctx.report("no-tabs", key.span, "Most files should not contain tabs.");
    }
    match &value.value {
        Value::Str(text) if has_tab(text) && !TAB_KEYS.contains(&name) => {
            ctx.report("no-tabs", value.span, "Most files should not contain tabs.");
        }
        Value::Map(entries) => {
            for (k, v) in entries {
                if let Some(inner) = k.as_str() {
                    tabs(inner, k, v, ctx);
                }
            }
        }
        // A list's items are under the list's own key.
        Value::Seq(items) => {
            for item in items {
                tabs(name, key, item, ctx);
            }
        }
        _ => {}
    }
}

fn has_tab(text: &str) -> bool {
    text.contains('\t') && !(text.contains("{{") || text.contains("{%") || text.contains("{#"))
}

// ---------------------------------------------------------------------------

/// `playbook-extension` — a playbook named something other than `.yml`
/// or `.yaml`.
pub struct PlaybookExtensionRule;

impl Rule for PlaybookExtensionRule {
    fn id(&self) -> &'static str {
        "playbook-extension"
    }

    fn description(&self) -> &'static str {
        "Playbooks should have the \".yml\" or \".yaml\" extension"
    }

    fn tags(&self) -> &'static [&'static str] {
        &["formatting"]
    }

    fn check_document(&self, file: &LintFile, ctx: &mut Ctx) {
        if file.kind != FileKind::Playbook
            || file.rel_path.ends_with(".yml")
            || file.rel_path.ends_with(".yaml")
        {
            return;
        }
        ctx.report(
            "playbook-extension",
            Span::point(crate::yaml::Pos { line: 1, col: 0 }),
            "Playbooks should have the \".yml\" or \".yaml\" extension",
        );
    }
}

// ---------------------------------------------------------------------------

/// `avoid-implicit` — `copy` with `content` that is not a string: Ansible
/// writes the value's JSON, which is rarely what was meant.
pub struct AvoidImplicitRule;

impl Rule for AvoidImplicitRule {
    fn id(&self) -> &'static str {
        "avoid-implicit"
    }

    fn description(&self) -> &'static str {
        "Items which are templated should use template instead of copy with content to ensure correctness"
    }

    fn profile(&self) -> Option<Profile> {
        Some(Profile::Safety)
    }

    fn tags(&self) -> &'static [&'static str] {
        &["unpredictability"]
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        let Some(action) = &task.action else { return };
        if action.short_module() != "copy" {
            return;
        }
        if let Some(content) = action.arg("content") {
            if content.as_str().is_none() {
                ctx.report(
                    "avoid-implicit",
                    content.span,
                    "Avoid implicit behaviors: `content` is not a string, so `copy` writes its JSON; template it instead",
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------

/// `galaxy_info` of a role's `meta/main.yml`, when it has one worth
/// looking at (upstream skips an empty or false one).
fn galaxy_info<'a>(file: &LintFile<'a>) -> Option<&'a Node> {
    if file.kind != FileKind::Meta {
        return None;
    }
    file.root?
        .get("galaxy_info")
        .filter(|info| info.py_truthy())
}

/// `meta-incorrect` — `ansible-galaxy role init`'s placeholders left in.
pub struct MetaIncorrectRule;

const PLACEHOLDERS: &[(&str, &str)] = &[
    ("author", "your name"),
    ("description", "your description"),
    ("company", "your company (optional)"),
    ("license", "license (GPLv2, CC-BY, etc)"),
    ("license", "license (GPL-2.0-or-later, MIT, etc)"),
];

impl Rule for MetaIncorrectRule {
    fn id(&self) -> &'static str {
        "meta-incorrect"
    }

    fn description(&self) -> &'static str {
        "You should set appropriate values in meta/main.yml for these fields: author, company, description, license"
    }

    fn profile(&self) -> Option<Profile> {
        Some(Profile::Shared)
    }

    fn tags(&self) -> &'static [&'static str] {
        &["metadata"]
    }

    fn check_document(&self, file: &LintFile, ctx: &mut Ctx) {
        let Some(info) = galaxy_info(file) else {
            return;
        };
        for (field, placeholder) in PLACEHOLDERS {
            if let Some(value) = info.get(field).filter(|v| v.as_str() == Some(placeholder)) {
                ctx.report(
                    "meta-incorrect",
                    value.span,
                    format!("Should change default metadata: {field}"),
                );
            }
        }
    }
}

/// `meta-video-links` — `galaxy_info.video_links` entries are
/// `{url, title}` mappings with a shared link from YouTube, Vimeo or
/// Google Drive.
pub struct MetaVideoLinksRule;

impl Rule for MetaVideoLinksRule {
    fn id(&self) -> &'static str {
        "meta-video-links"
    }

    fn description(&self) -> &'static str {
        "Items in video_links in meta/main.yml should be dictionaries, and contain only keys url and title, and have a shared link from a supported provider"
    }

    fn profile(&self) -> Option<Profile> {
        Some(Profile::Shared)
    }

    fn tags(&self) -> &'static [&'static str] {
        &["metadata"]
    }

    fn check_document(&self, file: &LintFile, ctx: &mut Ctx) {
        let Some(links) = galaxy_info(file)
            .and_then(|info| info.get("video_links"))
            .and_then(Node::as_seq)
        else {
            return;
        };
        for video in links {
            let Some(entries) = video.as_map() else {
                ctx.report(
                    "meta-video-links",
                    video.span,
                    "Expected item in 'video_links' to be a dictionary",
                );
                continue;
            };
            if entries
                .iter()
                .any(|(k, _)| !matches!(k.as_str(), Some("url" | "title")))
            {
                ctx.report(
                    "meta-video-links",
                    video.span,
                    "Expected item in 'video_links' to contain only keys 'url' and 'title'",
                );
                continue;
            }
            let Some(url) = video.get("url") else {
                continue;
            };
            let Some(text) = url.as_str() else { continue };
            if !is_shared_video_link(text) {
                ctx.report(
                    "meta-video-links",
                    url.span,
                    format!(
                        "URL format '{text}' is not recognized. Expected it be a shared link from Vimeo, YouTube, or Google Drive."
                    ),
                );
            }
        }
    }
}

/// Upstream's three patterns, matched from the start of the URL:
/// `https://drive\.google\.com.*file/d/([0-9A-Za-z-_]+)/.*`,
/// `https://vimeo\.com/([0-9]+)` and `https://youtu\.be/([0-9A-Za-z-_]+)`.
fn is_shared_video_link(url: &str) -> bool {
    let id_char = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    let starts_with_id = |rest: &str| rest.chars().next().is_some_and(id_char);
    if let Some(rest) = url.strip_prefix("https://drive.google.com") {
        // `.*file/d/ID/`: some `file/d/` followed by an id and a slash.
        return rest.match_indices("file/d/").any(|(at, found)| {
            let after = &rest[at + found.len()..];
            let id_len = after.chars().take_while(|&c| id_char(c)).count();
            id_len > 0 && after[id_len..].starts_with('/')
        });
    }
    if let Some(rest) = url.strip_prefix("https://vimeo.com/") {
        return rest.chars().next().is_some_and(|c| c.is_ascii_digit());
    }
    url.strip_prefix("https://youtu.be/")
        .is_some_and(starts_with_id)
}

#[cfg(test)]
mod tests {
    use super::is_shared_video_link;
    use crate::rules::testutil::{has_rule, lint, lint_tasks};

    #[test]
    fn tabs_are_reported_outside_templates_and_lineinfile_patterns() {
        let found = |src: &str| has_rule(&lint_tasks(src), "no-tabs");
        assert!(found(
            "- name: T\n  ansible.builtin.debug:\n    msg: \"a\\tb\"\n"
        ));
        assert!(found(
            "- name: T\n  ansible.builtin.shell: \"echo\\tx\"\n  changed_when: false\n"
        ));
        assert!(!found(
            "- name: T\n  ansible.builtin.debug:\n    msg: \"{{ a }}\\tb\"\n"
        ));
        assert!(!found(
            "- name: T\n  ansible.builtin.lineinfile:\n    path: /x\n    line: \"a\\tb\"\n"
        ));
        assert!(!found(
            "- name: T\n  ansible.builtin.lineinfile: path=/x line=\"a\\tb\"\n"
        ));
    }

    #[test]
    fn copy_content_must_be_a_string() {
        let found = |src: &str| has_rule(&lint_tasks(src), "avoid-implicit");
        assert!(found(
            "- name: T\n  ansible.builtin.copy:\n    content: {a: 1}\n    dest: /x\n    mode: '0644'\n"
        ));
        assert!(!found(
            "- name: T\n  ansible.builtin.copy:\n    content: \"{{ a | to_json }}\"\n    dest: /x\n    mode: '0644'\n"
        ));
    }

    #[test]
    fn role_init_placeholders_and_video_links() {
        let meta = |info: &str| {
            lint(
                "roles/r/meta/main.yml",
                &format!("---\ngalaxy_info:\n{info}"),
            )
        };
        assert!(has_rule(&meta("  author: your name\n"), "meta-incorrect"));
        assert!(!has_rule(&meta("  author: Jane\n"), "meta-incorrect"));
        assert!(has_rule(
            &meta("  video_links:\n    - url: https://www.youtube.com/watch?v=x\n      title: T\n"),
            "meta-video-links"
        ));
        assert!(has_rule(
            &meta("  video_links:\n    - just a url\n"),
            "meta-video-links"
        ));
        assert!(!has_rule(
            &meta("  video_links:\n    - url: https://youtu.be/aWmRepTSFKs\n      title: T\n"),
            "meta-video-links"
        ));
        assert!(is_shared_video_link("https://vimeo.com/123"));
        assert!(is_shared_video_link(
            "https://drive.google.com/a/x/file/d/1bX_-z/view"
        ));
        assert!(!is_shared_video_link("https://drive.google.com/file/d/"));
        assert!(!is_shared_video_link("https://vimeo.com/abc"));
    }
}
