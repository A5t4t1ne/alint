//! Role names as `ansible-galaxy` reads them from a `requirements.yml`.

use std::path::Path;

use crate::yaml::{parse_str, Node, Value};

/// The roles and collections a `requirements.yml` names — the role names
/// they install under, and the collections' `namespace.name`. Nothing
/// for a file that is missing or not YAML.
pub fn required_names(path: &Path) -> Vec<String> {
    let Ok(content) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(parsed) = parse_str(&content) else {
        return Vec::new();
    };
    let Some(root) = parsed.docs.first() else {
        return Vec::new();
    };
    let seq = |node: Option<&Node>| node.and_then(Node::as_seq).unwrap_or(&[]).to_vec();
    // The old format is a bare list of roles; the new one a mapping.
    let (roles, collections) = match &root.value {
        Value::Seq(items) => (items.clone(), Vec::new()),
        Value::Map(_) => (seq(root.get("roles")), seq(root.get("collections"))),
        _ => return Vec::new(),
    };
    let roles = roles.iter().filter_map(role_name);
    let collections = collections.iter().filter_map(|entry| {
        let name = entry.as_str().or_else(|| entry.get("name")?.as_str())?;
        // `namespace.name:>=1.0` carries its version after a colon.
        Some(match name.split_once(':') {
            Some((name, _)) if !name.contains('/') => name.to_string(),
            _ => name.to_string(),
        })
    });
    roles.chain(collections).collect()
}

/// `RoleRequirement.role_yaml_parse`'s name for one entry: given, or
/// taken from its source.
fn role_name(entry: &Node) -> Option<String> {
    if let Some(spec) = entry.as_str() {
        // `src[,version[,name]]`
        let mut parts = spec.split(',').map(str::trim);
        let src = parts.next()?;
        return Some(match parts.nth(1) {
            Some(name) if !name.is_empty() => name.to_string(),
            _ => repo_url_to_role_name(src),
        });
    }
    if let Some(name) = ["name", "role"]
        .iter()
        .find_map(|key| entry.get(key).and_then(Node::as_str))
    {
        return Some(name.to_string());
    }
    let src = entry.get("src")?.as_str()?;
    Some(repo_url_to_role_name(src.split(',').next()?.trim()))
}

/// `RoleRequirement.repo_url_to_role_name`: a Galaxy name as it is, a
/// URL's last path segment without `.git` or `.tar.gz`.
fn repo_url_to_role_name(src: &str) -> String {
    if !src.contains("://") && !src.contains('@') {
        return src.to_string();
    }
    let last = src.rsplit('/').next().unwrap_or(src);
    let last = last.strip_suffix(".git").unwrap_or(last);
    let last = last.strip_suffix(".tar.gz").unwrap_or(last);
    last.split(',').next().unwrap_or(last).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_come_from_the_entry_or_its_source() {
        let dir = std::env::temp_dir().join(format!("alint-requirements-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("requirements.yml");
        std::fs::write(
            &file,
            "---\nroles:\n  - geerlingguy.java\n  - name: web\n    src: https://example.com/x/other.git\n  \
             - src: git+https://example.com/x/from_url.git\n  - https://example.com/y/plain.tar.gz,1.0,renamed\n\
             collections:\n  - community.docker\n  - name: acme.tools\n    version: '>=1'\n",
        )
        .unwrap();
        let mut names = required_names(&file);
        names.sort();
        assert_eq!(
            names,
            [
                "acme.tools",
                "community.docker",
                "from_url",
                "geerlingguy.java",
                "renamed",
                "web"
            ]
        );
        std::fs::write(&file, "---\n- src: https://example.com/z/legacy.git\n").unwrap();
        assert_eq!(required_names(&file), ["legacy"]);
        std::fs::remove_dir_all(&dir).ok();
    }
}
