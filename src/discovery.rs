//! File discovery: which YAML files get linted.
//!
//! Directories are walked with the `ignore` crate, so `.gitignore` rules
//! are respected the same way ripgrep's are. Unlike ripgrep, hidden
//! directories are *not* skipped wholesale — only the small, specific
//! list ansible-lint's own discovery excludes (`.git`, `.tox`, ... — see
//! [`ALWAYS_EXCLUDED`]), so `.github/workflows/*.yml` stays in scope,
//! matching upstream's own `DEFAULT_KINDS` entry for it. Files passed
//! explicitly on the command line are always linted, whatever their
//! name.
//!
//! A directory argument already contains everything under it, roles
//! included. A single file does not: `alint site.yml` gives the walker
//! nothing but that one buffer, so a role `site.yml` pulls in via
//! `roles:`, `include_role`, `import_playbook` and friends would go
//! unlinted even though it is very much part of what `site.yml` means.
//! [`expand_references`] closes that gap by tracing an explicitly-passed
//! file's Ansible-level references and adding what they point to.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use ignore::gitignore::{Gitignore, GitignoreBuilder};
use ignore::WalkBuilder;

use crate::ansible::{classify, plays, tasks, Action, FileKind, LintFile, Workspace};
use crate::config::YamllintConfig;
use crate::yaml::{parse_str, Node};

/// A file selected for linting.
pub struct Candidate {
    pub path: PathBuf,
    /// Normalized display path (relative, `/`-separated).
    pub rel_path: String,
}

/// Expand CLI paths into the list of files to lint. `excludes` are
/// path prefixes from `exclude_paths` config.
pub fn discover(paths: &[PathBuf], excludes: &[String]) -> Vec<Candidate> {
    let root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    discover_in(&root, paths, excludes)
}

/// [`discover`] with the directory `exclude_paths` patterns are resolved
/// against stated explicitly, which is what makes the matcher testable
/// without changing the process's working directory.
pub fn discover_in(root: &Path, paths: &[PathBuf], excludes: &[String]) -> Vec<Candidate> {
    let mut collector = Collector::new(Excluder::new(root, excludes));
    let mut explicit_files: Vec<PathBuf> = Vec::new();

    for path in paths {
        if path.is_file() {
            // Explicit files are linted even if excluded or non-.yml.
            collector.push(path.clone(), true);
            explicit_files.push(path.clone());
            continue;
        }
        collector.walk_dir(path);
    }

    // Only explicit file arguments need their references traced: a
    // directory argument already carries every role and included file
    // beneath it, so re-deriving that from content would just repeat the
    // walk that already happened above.
    let mut traced: HashSet<String> = HashSet::new();
    for path in &explicit_files {
        expand_references(path, &mut collector, &mut traced);
    }

    let mut out = collector.out;
    out.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    out
}

/// Matches `exclude_paths` patterns, with the same semantics
/// ansible-lint gives them: it feeds the list to a `GitIgnoreSpec`, so
/// each entry is a **gitignore pattern**, not a path prefix.
///
/// The difference is not academic — it is what a config saying `Docs/`
/// means. Under gitignore rules a pattern with no internal slash matches
/// at any depth, so `Docs/` excludes `roles/web/Docs/` too; a prefix
/// match would only ever catch one at the root and quietly lint the
/// rest. Globs (`roles/*/molecule`), anchoring (`/build`) and negation
/// (`!keep.yml`) all come along with it.
struct Excluder {
    matcher: Gitignore,
}

impl Excluder {
    fn new(root: &Path, patterns: &[String]) -> Self {
        let mut builder = GitignoreBuilder::new(root);
        for pattern in patterns {
            // An unparseable pattern excludes nothing rather than
            // failing the run: linting a file the config meant to skip
            // is recoverable, refusing to lint at all is not.
            let _ = builder.add_line(None, pattern);
        }
        Excluder {
            matcher: builder.build().unwrap_or_else(|_| Gitignore::empty()),
        }
    }

    /// Whether `path` is excluded, consulting parent directories too —
    /// a directory pattern excludes what is inside it, which is how git
    /// itself reads `Docs/`.
    fn matches(&self, path: &Path) -> bool {
        self.matcher
            .matched_path_or_any_parents(path, false)
            .is_ignore()
    }
}

/// Accumulates discovered files, deduplicating by display path and
/// applying `exclude_paths` to everything but explicit CLI arguments.
struct Collector {
    seen: HashSet<String>,
    /// Directories already walked in full, so a role referenced from
    /// several places is not re-walked once per reference.
    walked_dirs: HashSet<PathBuf>,
    out: Vec<Candidate>,
    excludes: Excluder,
}

impl Collector {
    fn new(excludes: Excluder) -> Self {
        Collector {
            seen: HashSet::new(),
            walked_dirs: HashSet::new(),
            out: Vec::new(),
            excludes,
        }
    }

    /// Add one file. Returns whether it was newly added — false for a
    /// duplicate or an excluded path (unless `force`, which is only ever
    /// set for paths given directly on the command line).
    fn push(&mut self, path: PathBuf, force: bool) -> bool {
        let rel = display_path(&path);
        if !force && self.excludes.matches(&path) {
            return false;
        }
        if self.seen.insert(rel.clone()) {
            self.out.push(Candidate {
                path,
                rel_path: rel,
            });
            true
        } else {
            false
        }
    }

    fn walk_dir(&mut self, dir: &Path) {
        if !self.walked_dirs.insert(dir.to_path_buf()) {
            return;
        }
        let walker = WalkBuilder::new(dir)
            .follow_links(false)
            // The `ignore` crate's own default treats every dotfile and
            // dotdir as hidden and skips it outright — which drops
            // `.github/workflows/*.yml`, files ansible-lint deliberately
            // does lint (`DEFAULT_KINDS` names `.github/**/*.yml`
            // explicitly, and its own file walk excludes only a specific
            // short list of directories, not "anything starting with a
            // dot"). So hidden files stay in scope here, and
            // `is_always_excluded` reproduces that same specific list
            // instead — including the one entry on it that matters most
            // to get right: `.git` itself, which must never be walked.
            .hidden(false)
            .filter_entry(|entry| !is_always_excluded(entry.file_name()))
            .build();
        for entry in walker.flatten() {
            if !entry.file_type().is_some_and(|t| t.is_file()) {
                continue;
            }
            if !has_yaml_extension(entry.path()) {
                continue;
            }
            self.push(entry.into_path(), false);
        }
    }
}

/// Directory (or file) names ansible-lint's own file discovery always
/// skips, verbatim from `get_all_files`'s hardcoded pathspec — a small,
/// specific list, not "anything hidden". Matched by name at any depth,
/// the same way a bare `.gitignore` entry with no slash in it works.
const ALWAYS_EXCLUDED: &[&str] = &[
    ".ansible",
    ".git",
    ".tox",
    ".mypy_cache",
    "__pycache__",
    ".DS_Store",
    ".coverage",
    ".pytest_cache",
    ".ruff_cache",
];

fn is_always_excluded(name: &std::ffi::OsStr) -> bool {
    ALWAYS_EXCLUDED.iter().any(|excluded| name == *excluded)
}

fn has_yaml_extension(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|e| e.to_str()),
        Some("yml") | Some("yaml")
    )
}

/// Normalize a path for display and exclude matching: strip a leading
/// `./` and use forward slashes.
pub fn display_path(path: &Path) -> String {
    let s = path.to_string_lossy();
    let s = s.strip_prefix("./").unwrap_or(&s);
    if std::path::MAIN_SEPARATOR == '/' {
        s.to_string()
    } else {
        s.replace(std::path::MAIN_SEPARATOR, "/")
    }
}

// ---- reference tracing ---------------------------------------------------

/// How many parent directories to climb looking for `roles/<name>` before
/// giving up. Bounds the search so a role name that resolves to nothing
/// (a Galaxy-installed or collection role, a typo) costs a handful of
/// stat calls rather than a walk to the filesystem root.
const ROLE_SEARCH_DEPTH: usize = 8;

/// Parse `path` and follow every Ansible reference it makes — role usage,
/// `import_playbook`, `include_tasks`/`import_tasks`, `include_vars`,
/// `vars_files` — adding what they resolve to and tracing onward from
/// there. `traced` prevents both repeated work and cycles (two playbooks
/// importing each other, a tasks file that includes itself).
///
/// Best-effort throughout: a target that does not exist on disk, or whose
/// name is templated (`{{ ... }}`) and so cannot be resolved without
/// running Ansible, is silently skipped rather than reported as an error.
/// Missing an extra file to lint is recoverable; refusing to lint the one
/// file the user did pass because some unrelated include could not be
/// resolved would not be.
fn expand_references(path: &Path, collector: &mut Collector, traced: &mut HashSet<String>) {
    let rel = display_path(path);
    if !traced.insert(rel.clone()) {
        return;
    }
    let Ok(content) = std::fs::read_to_string(path) else {
        return;
    };
    let Ok(parsed) = parse_str(&content) else {
        return;
    };
    let dir = path.parent().unwrap_or_else(|| Path::new(""));
    let yamllint = YamllintConfig::default();

    for root in &parsed.docs {
        let kind = classify(&rel, Some(root));
        if !matches!(
            kind,
            FileKind::Playbook | FileKind::Tasks | FileKind::Handlers
        ) {
            continue;
        }
        let file = LintFile {
            rel_path: &rel,
            kind,
            content: &content,
            root: Some(root),
            load_warnings: &parsed.warnings,
            yamllint: &yamllint,
            supported_ansible_also: &[],
            role: None,
            workspace: Workspace::default(),
            extra_checks: false,
            parse_failed: false,
        };

        for play in plays(&file) {
            for entry in play.get("roles").and_then(Node::as_seq).unwrap_or(&[]) {
                if let Some(name) = role_name(entry) {
                    expand_role(name, dir, collector);
                }
            }
            if let Some(target) = play.get("import_playbook").and_then(Node::as_str) {
                follow_file(dir, target, collector, traced);
            }
            for entry in play.get("vars_files").and_then(Node::as_seq).unwrap_or(&[]) {
                if let Some(target) = entry.as_str() {
                    follow_file(dir, target, collector, traced);
                }
            }
        }

        for task in tasks(&file) {
            let Some(action) = &task.action else {
                continue;
            };
            match action.short_module() {
                "include_role" | "import_role" => {
                    if let Some(name) = action.arg("name").and_then(Node::as_str) {
                        expand_role(name, dir, collector);
                    }
                }
                "include_tasks" | "import_tasks" | "include_vars" => {
                    if let Some(target) = include_target(action) {
                        follow_file(dir, target, collector, traced);
                    }
                }
                _ => {}
            }
        }
    }
}

/// A role name from a `roles:` entry, whether the bare-string form
/// (`roles: [common]`) or the map form (`roles: [{role: common, ...}]` /
/// `{name: common, ...}`).
fn role_name(entry: &Node) -> Option<&str> {
    entry.as_str().or_else(|| {
        entry
            .get("role")
            .or_else(|| entry.get("name"))
            .and_then(Node::as_str)
    })
}

/// The file an `include_tasks`/`import_tasks`/`include_vars` task points
/// at: the `file:` argument in map form, or the bare string in shorthand
/// form (`include_tasks: foo.yml`).
fn include_target<'a>(action: &Action<'a>) -> Option<&'a str> {
    action
        .arg("file")
        .and_then(Node::as_str)
        .or(action.free_form)
}

fn is_templated(target: &str) -> bool {
    target.contains("{{")
}

/// Resolve a role name to its directory the way Ansible does when no
/// explicit `roles_path` is configured — `roles/<name>` in the
/// referencing file's own directory, then successive parents — and, if
/// found, add every YAML file under it.
fn expand_role(name: &str, dir: &Path, collector: &mut Collector) {
    if name.is_empty() || is_templated(name) {
        return;
    }
    let local_name = match local_collection_role(name, dir) {
        Some(short) => short,
        // Some other collection's role: it lives in an installed
        // collection rather than in this checkout, so there is nothing
        // here to walk.
        None if name.contains('.') => return,
        None => name,
    };
    if let Some(role_dir) = find_role_dir(dir, local_name) {
        collector.walk_dir(&role_dir);
    }
}

/// The bare role name behind a fully qualified one, when the FQCN names
/// *this* collection.
///
/// Inside a collection, a playbook refers to its own roles the long way
/// round — `mycorp.infra.web`, not `web` — so treating every dotted name
/// as foreign would skip exactly the roles a collection's own playbook
/// drives. The namespace and name are checked against the `galaxy.yml`
/// beside them, so this only claims a role the manifest agrees is ours.
fn local_collection_role<'a>(name: &'a str, dir: &Path) -> Option<&'a str> {
    let mut segments = name.split('.');
    let (namespace, collection, role) = (segments.next()?, segments.next()?, segments.next()?);
    if segments.next().is_some() {
        return None;
    }
    let manifest = find_up(dir, "galaxy.yml").or_else(|| find_up(dir, "galaxy.yaml"))?;
    let content = std::fs::read_to_string(&manifest).ok()?;
    let parsed = parse_str(&content).ok()?;
    let root = parsed.docs.first()?;
    let declared = |key: &str| root.get(key).and_then(Node::as_str);
    (declared("namespace") == Some(namespace) && declared("name") == Some(collection))
        .then_some(role)
}

/// The nearest `file_name` at or above `start`, within the same bounded
/// climb [`find_role_dir`] uses.
fn find_up(start: &Path, file_name: &str) -> Option<PathBuf> {
    let mut dir = Some(start);
    for _ in 0..ROLE_SEARCH_DEPTH {
        let d = dir?;
        let candidate = d.join(file_name);
        if candidate.is_file() {
            return Some(candidate);
        }
        dir = Some(d.parent().unwrap_or(Path::new("")));
        if dir == Some(d) {
            break;
        }
    }
    None
}

fn find_role_dir(start: &Path, name: &str) -> Option<PathBuf> {
    let mut dir = Some(start);
    for _ in 0..ROLE_SEARCH_DEPTH {
        let d = dir?;
        let candidate = d.join("roles").join(name);
        if candidate.is_dir() {
            return Some(candidate);
        }
        dir = Some(d.parent().unwrap_or(Path::new("")));
        if dir == Some(d) {
            break;
        }
    }
    None
}

/// Resolve `target` relative to `dir` (the referencing file's own
/// directory, matching Ansible's own resolution) and, if it exists, add
/// it and trace its references in turn.
fn follow_file(dir: &Path, target: &str, collector: &mut Collector, traced: &mut HashSet<String>) {
    if is_templated(target) {
        return;
    }
    let path = dir.join(target);
    if !path.is_file() {
        return;
    }
    // An excluded file is not traced either: whatever it references is
    // reached through a file the config asked to stay out of.
    if collector.excludes.matches(&path) {
        return;
    }
    collector.push(path.clone(), false);
    expand_references(&path, collector, traced);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `exclude_paths` entries are gitignore patterns, the way
    /// ansible-lint reads them — verified against the real thing, which
    /// drops `sub/Docs/b.yml` for a config saying just `Docs/`.
    #[test]
    fn exclusion_follows_gitignore_semantics() {
        let root = Path::new("/project");
        let excluder = Excluder::new(
            root,
            &[
                "Docs/".to_string(),
                "roles/legacy/".to_string(),
                "/build".to_string(),
                "*.bak.yml".to_string(),
            ],
        );
        let excluded = |rel: &str| excluder.matches(&root.join(rel));

        // No internal slash: matches at any depth, not just the root.
        assert!(excluded("Docs/a.yml"));
        assert!(excluded("roles/web/Docs/deep/a.yml"));

        // An internal slash anchors to the root, as git has it.
        assert!(excluded("roles/legacy/tasks/main.yml"));
        assert!(!excluded("vendor/roles/legacy/tasks/main.yml"));

        // A leading slash anchors too, and globs work.
        assert!(excluded("build/x.yml"));
        assert!(!excluded("sub/build/x.yml"));
        assert!(excluded("roles/web/vars/old.bak.yml"));

        assert!(!excluded("roles/new/tasks/main.yml"));
        assert!(!excluded("Documentation/a.yml"));
    }

    // ---- reference expansion, over a real temp directory -----------------

    struct Project {
        dir: PathBuf,
    }

    impl Project {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "alint-discover-{name}-{}-{}",
                std::process::id(),
                name.len() // cheap extra entropy so parallel tests never collide
            ));
            std::fs::remove_dir_all(&dir).ok();
            std::fs::create_dir_all(&dir).unwrap();
            Project { dir }
        }

        fn write(&self, rel: &str, content: &str) -> &Self {
            let path = self.dir.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
            self
        }

        fn discover_rel_paths(&self, entry: &str) -> Vec<String> {
            let candidates = discover(std::slice::from_ref(&self.dir.join(entry)), &[]);
            let mut rels: Vec<String> = candidates
                .into_iter()
                .map(|c| {
                    c.rel_path
                        .strip_prefix(&format!("{}/", display_path(&self.dir)))
                        .unwrap_or(&c.rel_path)
                        .to_string()
                })
                .collect();
            rels.sort();
            rels
        }
    }

    impl Drop for Project {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.dir).ok();
        }
    }

    #[test]
    fn a_playbooks_role_list_is_pulled_in() {
        let project = Project::new("role-list");
        project
            .write("site.yml", "---\n- hosts: all\n  roles:\n    - common\n")
            .write("roles/common/tasks/main.yml", "---\n- debug: msg=hi\n")
            .write("roles/common/defaults/main.yml", "---\nx: 1\n");

        assert_eq!(
            project.discover_rel_paths("site.yml"),
            vec![
                "roles/common/defaults/main.yml",
                "roles/common/tasks/main.yml",
                "site.yml",
            ]
        );
    }

    #[test]
    fn a_mapping_form_role_entry_is_pulled_in() {
        let project = Project::new("role-map");
        project
            .write(
                "site.yml",
                "---\n- hosts: all\n  roles:\n    - role: common\n      vars:\n        x: 1\n",
            )
            .write("roles/common/tasks/main.yml", "---\n- debug: msg=hi\n");

        assert_eq!(
            project.discover_rel_paths("site.yml"),
            vec!["roles/common/tasks/main.yml", "site.yml"]
        );
    }

    #[test]
    fn include_role_task_pulls_in_its_role() {
        let project = Project::new("include-role");
        project
            .write(
                "site.yml",
                "---\n- hosts: all\n  tasks:\n    - name: T\n      ansible.builtin.include_role:\n        name: common\n",
            )
            .write("roles/common/tasks/main.yml", "---\n- debug: msg=hi\n");

        assert_eq!(
            project.discover_rel_paths("site.yml"),
            vec!["roles/common/tasks/main.yml", "site.yml"]
        );
    }

    #[test]
    fn a_role_one_level_up_is_still_found() {
        // roles/ sits next to a playbooks/ directory, not next to the
        // playbook itself — the common top-level layout.
        let project = Project::new("role-climb");
        project
            .write(
                "playbooks/site.yml",
                "---\n- hosts: all\n  roles:\n    - common\n",
            )
            .write("roles/common/tasks/main.yml", "---\n- debug: msg=hi\n");

        assert_eq!(
            project.discover_rel_paths("playbooks/site.yml"),
            vec!["playbooks/site.yml", "roles/common/tasks/main.yml"]
        );
    }

    #[test]
    fn import_playbook_is_followed_and_traced_further() {
        let project = Project::new("import-playbook");
        project
            .write("site.yml", "---\n- import_playbook: web.yml\n")
            .write("web.yml", "---\n- hosts: web\n  roles:\n    - common\n")
            .write("roles/common/tasks/main.yml", "---\n- debug: msg=hi\n");

        assert_eq!(
            project.discover_rel_paths("site.yml"),
            vec!["roles/common/tasks/main.yml", "site.yml", "web.yml"]
        );
    }

    #[test]
    fn include_tasks_target_is_added_and_traced() {
        let project = Project::new("include-tasks");
        project
            .write(
                "site.yml",
                "---\n- hosts: all\n  tasks:\n    - import_tasks: extra.yml\n",
            )
            .write(
                "extra.yml",
                "---\n- name: T\n  include_role:\n    name: common\n",
            )
            .write("roles/common/tasks/main.yml", "---\n- debug: msg=hi\n");

        assert_eq!(
            project.discover_rel_paths("site.yml"),
            vec!["extra.yml", "roles/common/tasks/main.yml", "site.yml"]
        );
    }

    #[test]
    fn a_collection_qualified_role_is_left_alone() {
        // Nothing local to walk for a Galaxy-installed role, and no panic
        // either from treating the dotted name as a path component.
        let project = Project::new("fqcn-role");
        project.write(
            "site.yml",
            "---\n- hosts: all\n  roles:\n    - acme.infra.web\n",
        );

        assert_eq!(project.discover_rel_paths("site.yml"), vec!["site.yml"]);
    }

    #[test]
    fn import_cycles_do_not_hang_or_duplicate() {
        let project = Project::new("cycle");
        project
            .write("a.yml", "---\n- import_playbook: b.yml\n")
            .write("b.yml", "---\n- import_playbook: a.yml\n");

        assert_eq!(project.discover_rel_paths("a.yml"), vec!["a.yml", "b.yml"]);
    }

    #[test]
    fn excluded_roles_stay_out_even_when_referenced() {
        let project = Project::new("excluded-role");
        project
            .write("site.yml", "---\n- hosts: all\n  roles:\n    - legacy\n")
            .write("roles/legacy/tasks/main.yml", "---\n- debug: msg=hi\n");

        // Patterns resolve against the project root, so the temp
        // directory stands in for the working directory here.
        let candidates = discover_in(
            &project.dir,
            std::slice::from_ref(&project.dir.join("site.yml")),
            &["roles/legacy/".to_string()],
        );
        assert!(candidates
            .iter()
            .all(|c| !c.rel_path.contains("roles/legacy")));
    }

    /// A collection's own playbook refers to its roles by FQCN, so
    /// treating every dotted name as foreign would skip precisely the
    /// roles that playbook drives.
    #[test]
    fn an_fqcn_role_in_this_collection_is_followed() {
        let project = Project::new("fqcn-local");
        project
            .write(
                "galaxy.yml",
                "---\nnamespace: mycorp\nname: infra\nversion: 1.0.0\n",
            )
            .write(
                "pb_main.yml",
                "---\n- hosts: all\n  roles:\n    - mycorp.infra.web\n",
            )
            .write("roles/web/tasks/main.yml", "---\n- debug: msg=hi\n");

        assert_eq!(
            project.discover_rel_paths("pb_main.yml"),
            vec!["pb_main.yml", "roles/web/tasks/main.yml"]
        );
    }

    /// ...but another collection's role still lives elsewhere, and a
    /// same-named local directory must not be mistaken for it.
    #[test]
    fn an_fqcn_role_from_another_collection_is_left_alone() {
        let project = Project::new("fqcn-foreign");
        project
            .write(
                "galaxy.yml",
                "---\nnamespace: mycorp\nname: infra\nversion: 1.0.0\n",
            )
            .write(
                "pb_main.yml",
                "---\n- hosts: all\n  roles:\n    - other.vendor.web\n",
            )
            .write("roles/web/tasks/main.yml", "---\n- debug: msg=hi\n");

        assert_eq!(
            project.discover_rel_paths("pb_main.yml"),
            vec!["pb_main.yml"]
        );
    }

    #[test]
    fn a_templated_target_is_skipped_without_error() {
        let project = Project::new("templated");
        project.write(
            "site.yml",
            "---\n- hosts: all\n  tasks:\n    - include_tasks: \"{{ which_file }}.yml\"\n",
        );

        // Must not panic, and must not invent a file.
        assert_eq!(project.discover_rel_paths("site.yml"), vec!["site.yml"]);
    }

    #[test]
    fn a_directory_argument_is_unaffected() {
        // Directory args already contain everything under them; expansion
        // only runs for explicit file arguments.
        let project = Project::new("dir-arg");
        project
            .write("site.yml", "---\n- hosts: all\n  roles:\n    - common\n")
            .write("roles/common/tasks/main.yml", "---\n- debug: msg=hi\n");

        let candidates = discover(std::slice::from_ref(&project.dir), &[]);
        let rels: Vec<String> = candidates.into_iter().map(|c| c.rel_path).collect();
        assert_eq!(rels.len(), 2, "{rels:?}");
    }

    /// `.github/workflows/*.yml` stays in scope — ansible-lint's own
    /// `DEFAULT_KINDS` names it explicitly, and its file discovery
    /// excludes only a short, specific list of directories, not every
    /// dotfile. Missing this file was the reported gap.
    #[test]
    fn hidden_directories_are_walked_except_the_excluded_ones() {
        let project = Project::new("hidden-dirs");
        project
            .write(".github/workflows/release.yml", "---\nname: r\n")
            .write("roles/r/tasks/main.yml", "---\n- debug: msg=hi\n");

        let candidates = discover(std::slice::from_ref(&project.dir), &[]);
        let rels: Vec<String> = candidates.into_iter().map(|c| c.rel_path).collect();
        assert!(
            rels.iter()
                .any(|r| r.ends_with(".github/workflows/release.yml")),
            "{rels:?}"
        );
    }

    /// `.git` must never be walked — it is on ansible-lint's own exclude
    /// list, and unlike the general "skip everything hidden" default this
    /// now deliberately departs from, there is no version of this where
    /// walking a repository's own object store is desirable: it is large,
    /// its contents are not YAML in any meaningful sense, and a `.yml`
    /// blob living inside a loose git object would be pure noise.
    #[test]
    fn dot_git_is_never_walked() {
        let project = Project::new("dot-git");
        project
            .write("roles/r/tasks/main.yml", "---\n- debug: msg=hi\n")
            // A real git repo's objects aren't named `*.yml`, but a
            // maximally hostile one could contain a file that looks
            // like one; the guarantee has to hold regardless of name.
            .write(".git/objects/aa/bad.yml", "---\nnot: real\n")
            .write(".git/config", "[core]\n");

        let candidates = discover(std::slice::from_ref(&project.dir), &[]);
        let rels: Vec<String> = candidates.into_iter().map(|c| c.rel_path).collect();
        assert!(!rels.iter().any(|r| r.contains(".git/")), "{rels:?}");
        assert_eq!(rels.len(), 1, "{rels:?}");
    }

    /// The rest of ansible-lint's own exclude list, all at once: none of
    /// these ever surface a file, however deeply one is buried inside.
    #[test]
    fn ansible_lints_other_excluded_directories_are_skipped_too() {
        let project = Project::new("other-excludes");
        project
            .write("roles/r/tasks/main.yml", "---\n- debug: msg=hi\n")
            .write(".tox/py311/site-packages/x.yml", "---\nx: 1\n")
            .write(".mypy_cache/3.11/x.yml", "---\nx: 1\n")
            .write("__pycache__/x.yml", "---\nx: 1\n")
            .write(".pytest_cache/x.yml", "---\nx: 1\n")
            .write(".ruff_cache/x.yml", "---\nx: 1\n")
            .write(".ansible/collections/x.yml", "---\nx: 1\n");

        let candidates = discover(std::slice::from_ref(&project.dir), &[]);
        let rels: Vec<String> = candidates.into_iter().map(|c| c.rel_path).collect();
        assert_eq!(rels.len(), 1, "{rels:?}");
    }
}
