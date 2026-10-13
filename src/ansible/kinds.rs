//! What kind of file ansible-lint takes a path for: its `DEFAULT_KINDS`
//! table, matched the way it matches it (`wcmatch` globs with `**`,
//! brace alternatives and dotfiles), first match wins.
//!
//! The order is the table's meaning — `**/tasks/**` is tried before
//! `**/playbooks/*.yml`, so `playbooks/tasks/x.yml` is a tasks file — and
//! it is kept exactly as upstream has it.

/// The kind of file a path names, in upstream's vocabulary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Not YAML to lint at all: a Jinja2 template (`*.j2`, `*.j2.*`) or
    /// anything under `templates/`.
    Template,
    Playbook,
    Tasks,
    Handlers,
    Vars,
    Meta,
    MetaRuntime,
    Galaxy,
    Requirements,
    /// Plain YAML: upstream upgrades it to a playbook when its first
    /// entry has `hosts:` or `import_playbook:`.
    Yaml,
    /// Some other kind upstream knows, by upstream's name for it — an
    /// `inventory`, an `execution-environment`, a `changelog` — none of
    /// which any task or play rule looks at; only the YAML text checks
    /// and the `schema` rule apply.
    Other(&'static str),
}

/// Upstream's `DEFAULT_KINDS`, in order.
const DEFAULT_KINDS: &[(Kind, &str)] = &[
    (Kind::Template, "**/*.j2"),
    (Kind::Template, "**/*.j2.*"),
    (Kind::Yaml, ".github/**/*.{yaml,yml}"),
    (Kind::Template, "**/templates/**/*.*"),
    (
        Kind::Other("execution-environment"),
        "**/execution-environment.yml",
    ),
    (Kind::Other("ansible-lint-config"), "**/.ansible-lint"),
    (
        Kind::Other("ansible-lint-config"),
        "**/.ansible-lint.{yaml,yml}",
    ),
    (
        Kind::Other("ansible-lint-config"),
        "**/.config/ansible-lint.{yaml,yml}",
    ),
    (
        Kind::Other("ansible-navigator-config"),
        "**/ansible-navigator.{yaml,yml}",
    ),
    (Kind::Other("inventory"), "**/inventory/**.{yaml,yml}"),
    (Kind::Requirements, "**/meta/requirements.{yaml,yml}"),
    (Kind::Galaxy, "**/galaxy.yml"),
    (Kind::Other("reno"), "**/releasenotes/*/*.{yaml,yml}"),
    (
        Kind::Vars,
        "**/{host_vars,group_vars,vars,defaults}/**/*.{yaml,yml}",
    ),
    (Kind::Tasks, "**/tasks/**/*.{yaml,yml}"),
    (Kind::Other("play-argspec"), "**/*.meta.{yaml,yml}"),
    (Kind::Playbook, "**/playbooks/*.{yml,yaml}"),
    (Kind::Playbook, "**/*playbook*.{yml,yaml}"),
    (
        Kind::Playbook,
        "**/extensions/patterns/*/playbooks/*.{yml,yaml}",
    ),
    (Kind::Handlers, "**/handlers/*.{yaml,yml}"),
    (
        Kind::Other("test-meta"),
        "**/tests/integration/targets/*/meta/main.{yaml,yml}",
    ),
    (Kind::Meta, "**/meta/main.{yaml,yml}"),
    (Kind::MetaRuntime, "**/meta/runtime.{yaml,yml}"),
    (
        Kind::Other("role-arg-spec"),
        "**/meta/argument_specs.{yaml,yml}",
    ),
    (Kind::Yaml, ".config/molecule/config.{yaml,yml}"),
    (
        Kind::Requirements,
        "**/molecule/*/{collections,requirements}.{yaml,yml}",
    ),
    (Kind::Yaml, "**/molecule/*/{base,molecule}.{yaml,yml}"),
    (Kind::Requirements, "**/requirements.{yaml,yml}"),
    (Kind::Playbook, "**/molecule/*/*.{yaml,yml}"),
    (Kind::Yaml, "**/{.ansible-lint,.yamllint}"),
    (
        Kind::Other("changelog"),
        "**/changelogs/changelog.{yaml,yml}",
    ),
    (Kind::Yaml, "**/*.{yaml,yml}"),
    (Kind::Yaml, "**/.*.{yaml,yml}"),
];

/// The kind upstream gives `rel_path` (`/`-separated, relative to the
/// project), from its path alone.
pub fn kind_of_path(rel_path: &str) -> Kind {
    let path: Vec<&str> = rel_path
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .collect();
    compiled()
        .iter()
        .find(|(_, alternatives)| {
            alternatives
                .iter()
                .any(|segments| match_segments(segments, &path))
        })
        .map_or(Kind::Yaml, |(kind, _)| *kind)
}

/// The table with every brace alternative expanded and split into
/// segments, once per process.
fn compiled() -> &'static [(Kind, Vec<Vec<String>>)] {
    static COMPILED: std::sync::OnceLock<Vec<(Kind, Vec<Vec<String>>)>> =
        std::sync::OnceLock::new();
    COMPILED.get_or_init(|| {
        DEFAULT_KINDS
            .iter()
            .map(|(kind, pattern)| {
                let alternatives = expand_braces(pattern)
                    .iter()
                    .map(|p| p.split('/').map(str::to_string).collect())
                    .collect();
                (*kind, alternatives)
            })
            .collect()
    })
}

/// `wcmatch`-style glob match with `GLOBSTAR | BRACE | DOTGLOB`: `**` as
/// a whole segment matches any number of segments (none included),
/// `{a,b}` alternatives, `*`/`?` within a segment, dotfiles matched like
/// anything else.
#[cfg(test)]
fn glob_match(pattern: &str, path: &str) -> bool {
    expand_braces(pattern).iter().any(|pattern| {
        let pattern: Vec<&str> = pattern.split('/').collect();
        let path: Vec<&str> = path
            .split('/')
            .filter(|s| !s.is_empty() && *s != ".")
            .collect();
        match_segments(&pattern, &path)
    })
}

/// Every alternative of the first `{...}` group, recursively.
fn expand_braces(pattern: &str) -> Vec<String> {
    let Some(open) = pattern.find('{') else {
        return vec![pattern.to_string()];
    };
    let Some(close) = pattern[open..].find('}').map(|i| open + i) else {
        return vec![pattern.to_string()];
    };
    let (head, body, tail) = (
        &pattern[..open],
        &pattern[open + 1..close],
        &pattern[close + 1..],
    );
    body.split(',')
        .flat_map(|alternative| expand_braces(&format!("{head}{alternative}{tail}")))
        .collect()
}

fn match_segments<S: AsRef<str>>(pattern: &[S], path: &[&str]) -> bool {
    match pattern.split_first() {
        None => path.is_empty(),
        Some((first, rest)) if first.as_ref() == "**" => {
            (0..=path.len()).any(|skip| match_segments(rest, &path[skip..]))
        }
        Some((segment, rest)) => match path.split_first() {
            Some((name, path_rest)) => {
                match_segment(segment.as_ref().as_bytes(), name.as_bytes())
                    && match_segments(rest, path_rest)
            }
            None => false,
        },
    }
}

/// `*` and `?` within one path segment (a `**` inside a segment, as in
/// `**.yml`, is just a `*`).
fn match_segment(pattern: &[u8], name: &[u8]) -> bool {
    match pattern.split_first() {
        None => name.is_empty(),
        Some((b'*', rest)) => {
            let rest = rest.strip_prefix(b"*").unwrap_or(rest);
            (0..=name.len()).any(|skip| match_segment(rest, &name[skip..]))
        }
        Some((b'?', rest)) => !name.is_empty() && match_segment(rest, &name[1..]),
        Some((c, rest)) => name.first() == Some(c) && match_segment(rest, &name[1..]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs_match_the_way_wcmatch_does() {
        assert!(glob_match("**/*.j2", "a/b/c.j2"));
        assert!(glob_match("**/*.j2", "c.j2"));
        assert!(glob_match(
            "**/tasks/**/*.{yaml,yml}",
            "roles/x/tasks/main.yml"
        ));
        assert!(glob_match(
            "**/tasks/**/*.{yaml,yml}",
            "tasks/sub/deep/x.yaml"
        ));
        assert!(!glob_match("**/tasks/**/*.{yaml,yml}", "roles/x/tasks.yml"));
        assert!(glob_match(
            "**/handlers/*.{yaml,yml}",
            "roles/x/handlers/main.yml"
        ));
        assert!(!glob_match(
            "**/handlers/*.{yaml,yml}",
            "roles/x/handlers/sub/main.yml"
        ));
        assert!(glob_match(
            "**/inventory/**.{yaml,yml}",
            "inventory/hosts.yml"
        ));
        assert!(!glob_match(
            "**/inventory/**.{yaml,yml}",
            "inventory/group_vars/all.yml"
        ));
        assert!(glob_match(
            ".github/**/*.{yaml,yml}",
            ".github/workflows/ci.yml"
        ));
        assert!(!glob_match(
            ".github/**/*.{yaml,yml}",
            "sub/.github/workflows/ci.yml"
        ));
        assert!(glob_match("**/.*.{yaml,yml}", "dir/.hidden.yml"));
        assert!(glob_match(
            "**/*playbook*.{yml,yaml}",
            "deploy-playbook.yml"
        ));
        assert!(glob_match("**/*.{yaml,yml}", "./x.yml"));
    }

    #[test]
    fn kinds_follow_the_table_order() {
        assert_eq!(kind_of_path("roles/x/tasks/main.yml"), Kind::Tasks);
        assert_eq!(kind_of_path("playbooks/tasks/setup.yml"), Kind::Tasks);
        assert_eq!(kind_of_path("playbooks/site.yml"), Kind::Playbook);
        assert_eq!(kind_of_path("roles/x/handlers/main.yml"), Kind::Handlers);
        assert_eq!(kind_of_path("roles/x/handlers/more/main.yml"), Kind::Yaml);
        assert_eq!(kind_of_path("roles/x/meta/main.yml"), Kind::Meta);
        assert_eq!(
            kind_of_path("roles/x/meta/argument_specs.yml"),
            Kind::Other("role-arg-spec")
        );
        assert_eq!(kind_of_path("roles/x/meta/other.yml"), Kind::Yaml);
        assert_eq!(kind_of_path("meta/runtime.yml"), Kind::MetaRuntime);
        assert_eq!(kind_of_path("galaxy.yml"), Kind::Galaxy);
        assert_eq!(
            kind_of_path("inventory/hosts.yml"),
            Kind::Other("inventory")
        );
        assert_eq!(kind_of_path("inventory/group_vars/all.yml"), Kind::Vars);
        assert_eq!(kind_of_path("roles/x/templates/a.yml"), Kind::Template);
        assert_eq!(kind_of_path("other/some.j2.yaml"), Kind::Template);
        assert_eq!(
            kind_of_path("molecule/default/converge.yml"),
            Kind::Playbook
        );
        assert_eq!(kind_of_path("molecule/default/molecule.yml"), Kind::Yaml);
        assert_eq!(kind_of_path("requirements.yml"), Kind::Requirements);
        assert_eq!(
            kind_of_path("tests/integration/targets/t/meta/main.yml"),
            Kind::Other("test-meta")
        );
        assert_eq!(kind_of_path("site.yml"), Kind::Yaml);
        assert_eq!(kind_of_path(".yamllint"), Kind::Yaml);
    }
}
