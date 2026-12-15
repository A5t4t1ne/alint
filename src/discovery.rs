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
//! The `Tracer` closes that gap by following an explicitly-passed file's
//! Ansible-level references — by default exactly as far as ansible-lint
//! follows them — and adding what they point to.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use ignore::gitignore::{Gitignore, GitignoreBuilder};
use ignore::WalkBuilder;

use crate::ansible::{classify, classify_like_ansible_lint, FileKind};
use crate::yaml::{parse_str, Node};

/// A file selected for linting.
pub struct Candidate {
    pub path: PathBuf,
    /// Normalized display path (relative, `/`-separated).
    pub rel_path: String,
    /// The kind the reference that led here implies, for a file reached
    /// by following one (`include_tasks: shared/x.yml` makes `x.yml` a
    /// tasks file, whatever its path says). `None` for everything else,
    /// whose kind comes from its own path and content as usual.
    pub kind_hint: Option<FileKind>,
    /// Whether the walk of a directory argument found it — rather than
    /// it being named on the command line or reached by a reference.
    /// Upstream checks the role directories of exactly these files
    /// (`role-name`).
    pub walked: bool,
    /// Whether Ansible loads it statically: the target of an
    /// `import_tasks` in a playbook, in a role's `tasks/main.yml` or
    /// `handlers/main.yml`, or in a file loaded that way in turn. Such a
    /// file is part of what upstream's syntax check loads.
    pub static_import: bool,
}

/// Expand CLI paths into the list of files to lint. `excludes` are
/// path prefixes from `exclude_paths` config; `extended` (`--extra`)
/// widens reference following beyond what ansible-lint follows (see
/// `Tracer`).
pub fn discover(paths: &[PathBuf], excludes: &[String], extended: bool) -> Vec<Candidate> {
    let root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    discover_in(&root, paths, excludes, extended)
}

/// [`discover`] with the directory `exclude_paths` patterns are resolved
/// against stated explicitly, which is what makes the matcher testable
/// without changing the process's working directory.
pub fn discover_in(
    root: &Path,
    paths: &[PathBuf],
    excludes: &[String],
    extended: bool,
) -> Vec<Candidate> {
    let mut collector = Collector::new(Excluder::new(root, excludes));
    let mut explicit_files: Vec<PathBuf> = Vec::new();
    let mut walked_files: Vec<PathBuf> = Vec::new();

    for path in paths {
        if path.is_file() {
            // Explicit files are linted even if excluded or non-.yml.
            collector.push(path.clone(), true, None);
            explicit_files.push(path.clone());
            continue;
        }
        walked_files.extend(collector.walk_dir(path));
    }
    for candidate in &mut collector.out {
        candidate.walked = !explicit_files.contains(&candidate.path);
    }

    let mut tracer = Tracer {
        collector: &mut collector,
        traced: HashSet::new(),
        role_dirs: HashMap::new(),
        roles_followed: HashSet::new(),
        imports: Vec::new(),
        extended,
    };
    for path in &explicit_files {
        tracer.trace(path, None);
    }
    // A directory argument already holds the files its playbooks
    // reference, but not the *kind* each reference gives them: a file
    // pulled in by `import_tasks: setup.yml` from beside the playbook is
    // a tasks file, though nothing in its path says so. ansible-lint
    // lints it as one — it keeps a file once per kind it was reached as —
    // so the references are traced here too, for the kinds they imply.
    // A file that cannot reference anything is not even parsed for it.
    // Reading them is the expensive part, and independent per file, so
    // it happens in parallel; following what was read is quick.
    use rayon::prelude::*;
    let read: Vec<(&PathBuf, Vec<Reference>)> = walked_files
        .par_iter()
        .filter(|path| {
            std::fs::read_to_string(path).is_ok_and(|content| {
                ["import", "include", "roles"]
                    .iter()
                    .any(|word| content.contains(word))
            })
        })
        .map(|path| (path, references(path, None, extended)))
        .collect();
    // Every walked file is traced here, so a role reference reaching one
    // need not read it again.
    for path in &walked_files {
        tracer.traced.insert((display_path(path), None));
    }
    for (path, found) in read {
        tracer.follow_all(path, found);
    }
    let imports = std::mem::take(&mut tracer.imports);
    mark_static_imports(&mut collector, &imports);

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
    /// The directory the patterns are relative to: the config file's,
    /// which need not be the one alint runs in.
    root: PathBuf,
    /// Where relative candidate paths are relative to.
    cwd: PathBuf,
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
            root: root.to_path_buf(),
            cwd: std::env::current_dir().unwrap_or_default(),
        }
    }

    /// Whether `path` is excluded, consulting parent directories too —
    /// a directory pattern excludes what is inside it, which is how git
    /// itself reads `Docs/`. A path outside the patterns' root is not
    /// excluded by them.
    fn matches(&self, path: &Path) -> bool {
        if self.matcher.is_empty() {
            return false;
        }
        // The usual case, a plain relative path under the directory the
        // patterns belong to, needs no path arithmetic.
        if self.root == self.cwd
            && path.is_relative()
            && !path
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            let relative = path.strip_prefix(".").unwrap_or(path);
            return self
                .matcher
                .matched_path_or_any_parents(relative, false)
                .is_ignore();
        }
        let absolute = if path.is_absolute() {
            normalize(path)
        } else {
            normalize(&self.cwd.join(path))
        };
        let Ok(relative) = absolute.strip_prefix(&self.root) else {
            return false;
        };
        self.matcher
            .matched_path_or_any_parents(relative, false)
            .is_ignore()
    }
}

/// Accumulates discovered files, deduplicating by display path and
/// applying `exclude_paths` to everything but explicit CLI arguments.
struct Collector {
    /// Each file's real location (symlinks resolved) -> index into
    /// `out`. A role reached through a symlinked `roles/` directory is
    /// the same files the walk already found under their real path, and
    /// upstream resolves symlinks before it compares, so they are linted
    /// once, under the name they were first found by.
    seen: HashMap<PathBuf, usize>,
    /// The working directory with symlinks resolved, which walked paths
    /// (relative to it, or absolute) are keyed under.
    real_root: PathBuf,
    /// Directories already walked in full, so a role referenced from
    /// several places is not re-walked once per reference.
    walked_dirs: HashSet<PathBuf>,
    out: Vec<Candidate>,
    excludes: Excluder,
}

impl Collector {
    fn new(excludes: Excluder) -> Self {
        let cwd = std::env::current_dir().unwrap_or_default();
        Collector {
            real_root: cwd.canonicalize().unwrap_or(cwd),
            seen: HashMap::new(),
            walked_dirs: HashSet::new(),
            out: Vec::new(),
            excludes,
        }
    }

    /// Add one file. Returns whether it was newly added — false for a
    /// duplicate or an excluded path (unless `force`, which is only ever
    /// set for paths given directly on the command line).
    ///
    /// A file already present that a reference now reaches gets the
    /// reference's kind, if its path alone says nothing about its kind —
    /// the same file seen first by the directory walk and then through
    /// an `import_tasks` is a tasks file, as upstream lints it.
    fn push(&mut self, path: PathBuf, force: bool, kind_hint: Option<FileKind>) -> bool {
        self.push_as(path, force, kind_hint, true)
    }

    /// [`Self::push`], with the symlink resolution optional: a file the
    /// directory walk found is where it says it is (the walk follows no
    /// links), so its location is known without asking the filesystem.
    fn push_as(
        &mut self,
        path: PathBuf,
        force: bool,
        kind_hint: Option<FileKind>,
        resolve_links: bool,
    ) -> bool {
        let rel = display_path(&path);
        if !force && self.excludes.matches(&path) {
            return false;
        }
        let real = if resolve_links {
            path.canonicalize().unwrap_or_else(|_| path.clone())
        } else {
            self.real_root.join(normalize(&path))
        };
        if let Some(&index) = self.seen.get(&real) {
            let existing = &mut self.out[index];
            let by_path = classify_like_ansible_lint(&existing.rel_path, None);
            if existing.kind_hint.is_none()
                && by_path == FileKind::Unknown
                && kind_hint.is_some_and(|kind| kind != FileKind::Unknown)
            {
                existing.kind_hint = kind_hint;
            }
            return false;
        }
        self.seen.insert(real, self.out.len());
        self.out.push(Candidate {
            path,
            rel_path: rel,
            kind_hint,
            walked: false,
            static_import: false,
        });
        true
    }

    /// Add every YAML file under `dir`, returning the ones not excluded
    /// (so a referenced role's files can be traced in turn). A directory
    /// walked before returns nothing: its files were handled then.
    fn walk_dir(&mut self, dir: &Path) -> Vec<PathBuf> {
        let mut found = Vec::new();
        // A directory inside one already walked has nothing new in it —
        // the common case of a playbook's roles under the directory
        // being linted.
        let absolute = normalize(&self.excludes.cwd.join(dir));
        if self
            .walked_dirs
            .iter()
            .any(|walked| absolute.starts_with(walked))
        {
            return found;
        }
        // Outside a git checkout the `ignore` crate reads no `.gitignore`
        // at all, where ansible-lint reads the one in every directory it
        // walks, git or not — which is what keeps it out of a virtualenv,
        // whose own `.gitignore` says `*`. So there they are read too, but
        // only below the walk, as upstream reads them: one in a directory
        // above it is no business of the project's.
        let in_git = absolute.ancestors().any(|dir| dir.join(".git").exists());
        self.walked_dirs.insert(absolute);
        let walker = WalkBuilder::new(dir)
            .require_git(in_git)
            .parents(in_git)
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
            .filter_entry(|entry| {
                !is_always_excluded(entry.file_name())
                    && !(entry.depth() > 0 && is_virtualenv(entry))
            })
            .build();
        for entry in walker.flatten() {
            if !entry.file_type().is_some_and(|t| t.is_file()) {
                continue;
            }
            if !has_yaml_extension(entry.path()) {
                continue;
            }
            let path = entry.into_path();
            if self.excludes.matches(&path) {
                continue;
            }
            found.push(path.clone());
            self.push_as(path, true, None, false);
        }
        found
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

/// A Python virtualenv, whatever it is called (`venv`, `.venv`, `env`,
/// …): every one has a `pyvenv.cfg` at its top. Its `site-packages` are
/// installed software — ansible, collections, pip's own vendored files —
/// not the project's to lint. ansible-lint lints one that is neither
/// gitignored nor carries its own `.gitignore` (older Pythons and
/// `virtualenv` write none), which only buries the project's findings.
/// A virtualenv named on the command line is still walked.
fn is_virtualenv(entry: &ignore::DirEntry) -> bool {
    entry.file_type().is_some_and(|t| t.is_dir()) && entry.path().join("pyvenv.cfg").is_file()
}

/// Whether a walked file is YAML to lint: a `.yml`/`.yaml` file, or one
/// of the two YAML config files ansible-lint lints too even though they
/// have no extension (`DEFAULT_KINDS`: `**/{.ansible-lint,.yamllint}`).
/// Only the text-level `yaml[*]` checks apply to those.
fn has_yaml_extension(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|e| e.to_str()),
        Some("yml") | Some("yaml")
    ) || path
        .file_name()
        .is_some_and(|name| name == ".yamllint" || name == ".ansible-lint")
        || is_plugin_source(path)
        || is_sanity_ignore(path)
}

/// A collection's `tests/sanity/ignore-*.txt`, which ansible-lint's
/// `sanity` rule reads (`**/tests/sanity/ignore-*.txt`).
pub(crate) fn is_sanity_ignore(path: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let mut dirs = path.parent().into_iter().flat_map(|d| d.iter().rev());
    name.starts_with("ignore-")
        && name.ends_with(".txt")
        && dirs.next().is_some_and(|d| d == "sanity")
        && dirs.next().is_some_and(|d| d == "tests")
}

/// A plugin's Python source, whose `EXAMPLES` ansible-lint lints as YAML
/// (`DEFAULT_KINDS`: `**/plugins/{action,become,cache,callback,
/// connection,filter,inventory,lookup,modules,test}/**/*.py`).
pub(crate) fn is_plugin_source(path: &Path) -> bool {
    const TYPES: &[&str] = &[
        "action",
        "become",
        "cache",
        "callback",
        "connection",
        "filter",
        "inventory",
        "lookup",
        "modules",
        "test",
    ];
    if path.extension().and_then(|e| e.to_str()) != Some("py") {
        return false;
    }
    let parts: Vec<&str> = path
        .parent()
        .into_iter()
        .flat_map(|dir| dir.iter())
        .filter_map(|part| part.to_str())
        .collect();
    parts
        .windows(2)
        .any(|pair| pair[0] == "plugins" && TYPES.contains(&pair[1]))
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

/// Include actions whose target is followed, exactly upstream's
/// `INCLUSION_ACTION_NAMES` — note that it has no `ansible.legacy.`
/// spellings, so those are only followed under `--extra`.
const INCLUSION_ACTIONS: &[&str] = &[
    "include",
    "include_tasks",
    "import_playbook",
    "import_tasks",
    "ansible.builtin.include",
    "ansible.builtin.include_tasks",
    "ansible.builtin.import_playbook",
    "ansible.builtin.import_tasks",
];

/// The same actions' `ansible.legacy.` spellings, followed under
/// `--extra` only.
const LEGACY_INCLUSION_ACTIONS: &[&str] = &[
    "ansible.legacy.include",
    "ansible.legacy.include_tasks",
    "ansible.legacy.import_playbook",
    "ansible.legacy.import_tasks",
];

/// Upstream's `ROLE_IMPORT_ACTION_NAMES`.
const ROLE_ACTIONS: &[&str] = &[
    "include_role",
    "import_role",
    "ansible.builtin.include_role",
    "ansible.builtin.import_role",
    "ansible.legacy.include_role",
    "ansible.legacy.import_role",
];

const INCLUDE_VARS_ACTIONS: &[&str] = &[
    "include_vars",
    "ansible.builtin.include_vars",
    "ansible.legacy.include_vars",
];

/// The role subdirectories upstream pulls in for a referenced role
/// (`_look_for_role_files`). A role's `tests/`, `molecule/`, `files/`
/// and so on are only linted under `--extra`.
const ROLE_SUBDIRS: &[&str] = &["tasks", "meta", "handlers", "vars", "defaults"];

/// Follows the Ansible-level references of the files given explicitly on
/// the command line, and of everything those lead to.
///
/// By default this reproduces ansible-lint's own traversal
/// (`Runner.find_children`/`play_children`) rule for rule, because every
/// file it reaches that upstream does not is a file whose findings
/// upstream never reports. Its shape is not the obvious one, so the
/// details, each verified against ansible-lint itself:
///
/// - Only files upstream considers a playbook or a tasks file are traced
///   onward; handlers, vars and meta files are linted but not traced.
/// - In a playbook, the `tasks`/`pre_tasks`/`post_tasks`/`handlers`
///   lists are searched for includes, role imports and blocks; `roles:`
///   and `import_playbook` are followed. What an include in `handlers:`
///   reaches is a handlers file, and what one in `pre_tasks`/`post_tasks`
///   reaches is neither tasks nor handlers — both are linted, not traced.
/// - In a tasks file, only a task's *own* keys count: `include_tasks`,
///   `import_tasks`, `import_playbook` and `block` (whose tasks are then
///   searched like a playbook's, role imports included). A top-level
///   `include_role` in a tasks file is not followed.
/// - A role contributes its `tasks`, `meta`, `handlers`, `vars` and
///   `defaults` directories, and its tasks files are traced in turn —
///   which is how an `import_tasks: ../../../shared/x.yml` inside a
///   role reaches `shared/x.yml`.
/// - `vars_files` and `include_vars` are not followed.
///
/// A followed file is linted as the kind its reference implies (see
/// [`Candidate::kind_hint`]): a tasks file included from somewhere with
/// no telltale path is still a tasks file, which upstream knows because
/// it records the kind on the file it creates.
///
/// Under `--extra` (`extended`), all of the above is widened to what
/// Ansible can actually reach: every reference kind in every file,
/// `vars_files`/`include_vars`, the `ansible.legacy.` spellings, and the
/// whole role directory.
///
/// Best-effort throughout: a target that does not exist on disk, or
/// whose name is templated (`{{ ... }}`) and so cannot be resolved
/// without running Ansible, is silently skipped. Missing an extra file to
/// lint is recoverable; refusing to lint the file the user did pass
/// because some unrelated include could not be resolved would not be.
struct Tracer<'c> {
    collector: &'c mut Collector,
    /// Files already traced, with the kind they were reached as —
    /// prevents repeated work and cycles (two playbooks importing each
    /// other, a tasks file including itself), while still tracing a
    /// file again when a reference reaches it as something new.
    traced: HashSet<(String, Option<FileKind>)>,
    /// Role names already looked up from a directory, and where (or
    /// whether) they were found.
    role_dirs: HashMap<(PathBuf, String), Option<PathBuf>>,
    /// Role directories already followed.
    roles_followed: HashSet<PathBuf>,
    /// Every `import_tasks` followed, for [`mark_static_imports`].
    imports: Vec<Import>,
    extended: bool,
}

/// One `import_tasks` reference, between real (symlink-resolved) paths.
struct Import {
    from: PathBuf,
    to: PathBuf,
    from_root: bool,
}

/// Set [`Candidate::static_import`] on what the `import_tasks` chains
/// starting in playbooks and role main files reach.
fn mark_static_imports(collector: &mut Collector, imports: &[Import]) {
    let mut reached: HashSet<&Path> = imports
        .iter()
        .filter(|import| import.from_root)
        .map(|import| import.to.as_path())
        .collect();
    loop {
        let before = reached.len();
        for import in imports {
            if reached.contains(import.from.as_path()) {
                reached.insert(&import.to);
            }
        }
        if reached.len() == before {
            break;
        }
    }
    for path in reached {
        if let Some(&index) = collector.seen.get(path) {
            collector.out[index].static_import = true;
        }
    }
}

fn real_path(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// `roles/<name>/tasks/main.yml` or `.../handlers/main.yml`.
fn is_role_main(rel_path: &str) -> bool {
    let parts: Vec<&str> = rel_path.split('/').collect();
    let n = parts.len();
    n >= 4
        && parts[n - 4] == "roles"
        && matches!(parts[n - 2], "tasks" | "handlers")
        && matches!(parts[n - 1], "main.yml" | "main.yaml")
}

/// One reference found in a file: what to follow, from where, and as
/// what kind of file.
enum Reference {
    File {
        dir: PathBuf,
        target: String,
        hint: Option<FileKind>,
        /// An `import_tasks`, which Ansible follows while loading.
        import: bool,
        /// Whether the referencing file is one Ansible always loads
        /// whole: a playbook, or a role's main tasks or handlers.
        from_root: bool,
    },
    Role {
        dir: PathBuf,
        name: String,
    },
}

/// The references in one file, read the way upstream reads them (see
/// [`Tracer`]). A pure function of the file, so that many files can be
/// read in parallel before anything is followed.
fn references(path: &Path, hint: Option<FileKind>, extended: bool) -> Vec<Reference> {
    let mut found = Vec::new();
    let Ok(content) = std::fs::read_to_string(path) else {
        return found;
    };
    let Ok(parsed) = parse_str(&content) else {
        return found;
    };
    let rel = display_path(path);
    let dir = path.parent().unwrap_or_else(|| Path::new(""));
    let mut reader = ReferenceReader {
        dir,
        extended,
        from_root: false,
        found: &mut found,
    };

    for root in &parsed.docs {
        let kind = hint.unwrap_or_else(|| {
            if extended {
                classify(&rel, Some(root))
            } else {
                classify_like_ansible_lint(&rel, Some(root))
            }
        });
        let traced_kinds: &[FileKind] = if extended {
            &[FileKind::Playbook, FileKind::Tasks, FileKind::Handlers]
        } else {
            &[FileKind::Playbook, FileKind::Tasks]
        };
        if !traced_kinds.contains(&kind) {
            continue;
        }
        reader.from_root = kind == FileKind::Playbook || is_role_main(&rel);
        // A playbook's entries are plays and a tasks file's are tasks,
        // but upstream reads both the same way: each entry's keys,
        // looked up in one table.
        for entry in root.as_seq().unwrap_or(&[]) {
            for (key, value) in entry.as_map().unwrap_or(&[]) {
                if let Some(key) = key.as_str() {
                    reader.entry_key(key, value, kind);
                }
            }
            if extended && kind != FileKind::Playbook {
                // A tasks file's own tasks, searched the way a playbook's
                // task lists are.
                reader.task(entry, kind);
            }
        }
    }
    found
}

struct ReferenceReader<'a> {
    dir: &'a Path,
    extended: bool,
    /// See [`Reference::File::from_root`].
    from_root: bool,
    found: &'a mut Vec<Reference>,
}

impl ReferenceReader<'_> {
    fn file(&mut self, target: &str, hint: Option<FileKind>) {
        self.reference(target, hint, false);
    }

    /// A reference by an include action, `action` being its name.
    fn include(&mut self, action: &str, target: &str, hint: Option<FileKind>) {
        self.reference(target, hint, action.ends_with("import_tasks"));
    }

    fn reference(&mut self, target: &str, hint: Option<FileKind>, import: bool) {
        self.found.push(Reference::File {
            dir: self.dir.to_path_buf(),
            target: target.to_string(),
            hint,
            import,
            from_root: self.from_root,
        });
    }

    fn role(&mut self, name: &str) {
        self.found.push(Reference::Role {
            dir: self.dir.to_path_buf(),
            name: name.to_string(),
        });
    }

    /// One key of a play (or of a tasks file's task): upstream's
    /// `play_children` dispatch table.
    fn entry_key(&mut self, key: &str, value: &Node, parent: FileKind) {
        match key {
            "tasks" | "pre_tasks" | "post_tasks" | "handlers" | "block" => {
                // What an include in this list reaches, which decides
                // whether it is traced further in turn.
                let reached = match key {
                    _ if parent != FileKind::Playbook => parent,
                    "handlers" => FileKind::Handlers,
                    "tasks" => FileKind::Tasks,
                    _ if self.extended => FileKind::Tasks,
                    // Upstream types what `pre_tasks`/`post_tasks` reach
                    // after the section itself, a kind no task rule
                    // accepts and nothing traces: to alint, generic YAML.
                    _ => FileKind::Unknown,
                };
                for task in value.as_seq().unwrap_or(&[]) {
                    self.task(task, reached);
                }
            }
            "roles" | "dependencies" => {
                for entry in value.as_seq().unwrap_or(&[]) {
                    if let Some(name) = role_name(entry) {
                        self.role(name);
                    }
                }
            }
            "vars_files" if self.extended => {
                for entry in value.as_seq().unwrap_or(&[]) {
                    if let Some(target) = entry.as_str() {
                        self.file(target, None);
                    }
                }
            }
            _ if INCLUSION_ACTIONS.contains(&key)
                || (self.extended && LEGACY_INCLUSION_ACTIONS.contains(&key)) =>
            {
                let reached = if key.ends_with("import_playbook") {
                    FileKind::Playbook
                } else {
                    parent
                };
                if let Some(target) = include_target(value) {
                    self.include(key, target, Some(reached));
                }
            }
            _ => {}
        }
    }

    /// One task of a task list (`taskshandlers_children`): an include,
    /// else a role import, else a block to search in turn. `reached` is
    /// the kind an include here leads to.
    fn task(&mut self, task: &Node, reached: FileKind) {
        let hint = Some(reached);
        let extended = self.extended;
        let includes = INCLUSION_ACTIONS
            .iter()
            .chain(LEGACY_INCLUSION_ACTIONS.iter().filter(|_| extended));
        for action in includes {
            if let Some(args) = task.get(action) {
                if let Some(target) = include_target(args) {
                    let hint = if action.ends_with("import_playbook") {
                        Some(FileKind::Playbook)
                    } else {
                        hint
                    };
                    self.include(action, target, hint);
                }
                return;
            }
        }
        for action in ROLE_ACTIONS {
            if let Some(args) = task.get(action) {
                if let Some(name) = args.get("name").and_then(Node::as_str) {
                    self.role(name);
                }
                return;
            }
        }
        if self.extended {
            for action in INCLUDE_VARS_ACTIONS {
                if let Some(target) = task.get(action).and_then(include_target) {
                    self.file(target, None);
                }
            }
        }
        if task.has("block") {
            for section in ["block", "rescue", "always"] {
                for inner in task.get(section).and_then(Node::as_seq).unwrap_or(&[]) {
                    self.task(inner, reached);
                }
            }
        }
    }
}

impl Tracer<'_> {
    /// Trace one file. `hint` is the kind its reference implied, if any;
    /// otherwise its kind is worked out from its path and content.
    fn trace(&mut self, path: &Path, hint: Option<FileKind>) {
        let rel = display_path(path);
        // Reached as the kind its path already says it is: the same
        // reading as without the hint, and done once.
        let hint = hint.filter(|kind| *kind != classify_like_ansible_lint(&rel, None));
        if !self.traced.insert((rel, hint)) {
            return;
        }
        let found = references(path, hint, self.extended);
        self.follow_all(path, found);
    }

    /// Follow the references found in the file at `from`.
    fn follow_all(&mut self, from: &Path, found: Vec<Reference>) {
        for reference in found {
            match reference {
                Reference::File {
                    dir,
                    target,
                    hint,
                    import,
                    from_root,
                } => {
                    let reached = self.follow(&dir, &target, hint);
                    if let (true, Some(to)) = (import, reached) {
                        self.imports.push(Import {
                            from: real_path(from),
                            to: real_path(&to),
                            from_root,
                        });
                    }
                }
                Reference::Role { dir, name } => self.role(&name, &dir),
            }
        }
    }

    /// Resolve a role name to its directory the way Ansible does when no
    /// explicit `roles_path` is configured — `roles/<name>` in the
    /// referencing file's own directory, then successive parents — and,
    /// if found, add its files and trace them.
    fn role(&mut self, name: &str, dir: &Path) {
        if name.is_empty() || is_templated(name) {
            return;
        }
        let local_name = match local_collection_role(name, dir) {
            Some(short) => short,
            // Some other collection's role: it lives in an installed
            // collection rather than in this checkout, so there is
            // nothing here to walk.
            None if name.contains('.') => return,
            None => name,
        };
        let key = (dir.to_path_buf(), local_name.to_string());
        let found = match self.role_dirs.get(&key) {
            Some(found) => found.clone(),
            None => {
                let found = find_role_dir(dir, local_name);
                self.role_dirs.insert(key, found.clone());
                found
            }
        };
        let Some(role_dir) = found else {
            return;
        };
        // A role already followed has nothing new to give.
        if !self.roles_followed.insert(role_dir.clone()) {
            return;
        }
        let files = if self.extended {
            self.collector.walk_dir(&role_dir)
        } else {
            ROLE_SUBDIRS
                .iter()
                .flat_map(|sub| self.collector.walk_dir(&role_dir.join(sub)))
                .collect()
        };
        for file in files {
            self.trace(&file, None);
        }
    }

    /// Resolve `target` the way upstream does — relative to `dir`, then
    /// `dir/tasks`, then each parent directory in turn — and, if found,
    /// add it and trace it. Returns where it was found.
    fn follow(&mut self, dir: &Path, target: &str, hint: Option<FileKind>) -> Option<PathBuf> {
        if is_templated(target) || target.contains('$') {
            return None;
        }
        let path = resolve_include(dir, target)?;
        // An excluded file is not traced either: whatever it references
        // is reached through a file the config asked to stay out of.
        if self.collector.excludes.matches(&path) {
            return None;
        }
        self.collector.push(path.clone(), false, hint);
        self.trace(&path, hint);
        Some(path)
    }
}

/// Upstream's include resolution (`include_children`): the target
/// relative to the referencing file's directory, or to its `tasks/`
/// subdirectory, retried from each parent directory in turn.
fn resolve_include(dir: &Path, target: &str) -> Option<PathBuf> {
    let mut base = Some(dir);
    while let Some(dir) = base {
        for candidate in [dir.join(target), dir.join("tasks").join(target)] {
            if candidate.is_file() {
                return Some(normalize(&candidate));
            }
        }
        base = dir.parent();
    }
    None
}

/// Collapse `.` and `..` lexically, like Python's `os.path.normpath`
/// (which upstream's `path_dwim` applies): `roles/web/tasks/../../../
/// shared/x.yml` is `shared/x.yml`. Without this the same file reached
/// two ways would be linted twice, under two names. Lexical on purpose —
/// resolving symlinks would change which path findings are reported at.
pub(crate) fn normalize(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                let last = out.components().next_back();
                if matches!(last, Some(Component::Normal(_))) {
                    out.pop();
                } else if !matches!(last, Some(Component::RootDir | Component::Prefix(_))) {
                    out.push("..");
                }
            }
            other => out.push(other),
        }
    }
    out
}

/// A role name from a `roles:` entry, whether the bare-string form
/// (`roles: [common]`) or the map form (`roles: [{role: common, ...}]` /
/// `{name: common, ...}`). An entry tagged `skip_ansible_lint` is left
/// out, as upstream leaves it out.
fn role_name(entry: &Node) -> Option<&str> {
    if let Some(name) = entry.as_str() {
        return Some(name);
    }
    let skipped = entry
        .get("tags")
        .and_then(Node::as_seq)
        .is_some_and(|tags| tags.iter().any(|t| t.as_str() == Some("skip_ansible_lint")));
    if skipped {
        return None;
    }
    entry
        .get("role")
        .or_else(|| entry.get("name"))
        .and_then(Node::as_str)
}

/// The file an include points at: the `file:` argument in map form, or
/// the first word of the string form — `include_tasks: foo.yml` and the
/// old `include: foo.yml tags=x` alike — falling back to a `file=`
/// argument, the way upstream tokenizes it.
fn include_target(args: &Node) -> Option<&str> {
    if let Some(file) = args.get("file") {
        return file.as_str();
    }
    let text = args.as_str()?;
    let mut words = text.split_whitespace();
    let first = words.next()?;
    if !first.contains('=') {
        return Some(first);
    }
    std::iter::once(first)
        .chain(words)
        .find_map(|word| word.strip_prefix("file="))
}

fn is_templated(target: &str) -> bool {
    target.contains("{{")
}

/// The bare role name behind a fully qualified one, when the FQCN names
/// *this* collection.
///
/// Inside a collection, a playbook refers to its own roles the long way
/// round — `mycorp.infra.web`, not `web` — so treating every dotted name
/// as foreign would skip exactly the roles a collection's own playbook
/// drives. The namespace and name are checked against the manifest
/// beside them, so this only claims a role the manifest agrees is ours:
/// `galaxy.yml` in a source checkout, or `MANIFEST.json` in an installed
/// collection (which ships no `galaxy.yml`, and is where ansible-lint's
/// own collection lookup finds such a role).
fn local_collection_role<'a>(name: &'a str, dir: &Path) -> Option<&'a str> {
    let mut segments = name.split('.');
    let (namespace, collection, role) = (segments.next()?, segments.next()?, segments.next()?);
    if segments.next().is_some() {
        return None;
    }
    let (declared_namespace, declared_name) =
        galaxy_identity(dir).or_else(|| manifest_identity(dir))?;
    (declared_namespace == namespace && declared_name == collection).then_some(role)
}

/// `namespace` and `name` from the nearest `galaxy.yml`.
fn galaxy_identity(dir: &Path) -> Option<(String, String)> {
    let manifest = find_up(dir, "galaxy.yml").or_else(|| find_up(dir, "galaxy.yaml"))?;
    let content = std::fs::read_to_string(&manifest).ok()?;
    let parsed = parse_str(&content).ok()?;
    let root = parsed.docs.first()?;
    let declared = |key: &str| root.get(key).and_then(Node::as_str).map(str::to_string);
    Some((declared("namespace")?, declared("name")?))
}

/// `collection_info.namespace` and `.name` from the nearest
/// `MANIFEST.json`, the form an installed collection carries them in.
fn manifest_identity(dir: &Path) -> Option<(String, String)> {
    let manifest = find_up(dir, "MANIFEST.json")?;
    let content = std::fs::read_to_string(&manifest).ok()?;
    let json: serde_json::Value = serde_json::from_str(&content).ok()?;
    let info = json.get("collection_info")?;
    let declared = |key: &str| info.get(key)?.as_str().map(str::to_string);
    Some((declared("namespace")?, declared("name")?))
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
            self.discover_rel_paths_as(entry, false)
        }

        /// The same under `--extra`.
        fn discover_rel_paths_extended(&self, entry: &str) -> Vec<String> {
            self.discover_rel_paths_as(entry, true)
        }

        fn discover_rel_paths_as(&self, entry: &str, extended: bool) -> Vec<String> {
            let candidates = discover(std::slice::from_ref(&self.dir.join(entry)), &[], extended);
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

        // A top-level `include_role` in a tasks file is not followed by
        // ansible-lint, so by default it is not followed here either...
        assert_eq!(
            project.discover_rel_paths("site.yml"),
            vec!["extra.yml", "site.yml"]
        );
        // ...but `--extra` follows everything Ansible itself would.
        assert_eq!(
            project.discover_rel_paths_extended("site.yml"),
            vec!["extra.yml", "roles/common/tasks/main.yml", "site.yml"]
        );
    }

    /// Only `import_tasks` chains starting in a playbook or a role's main
    /// file are loaded with it; an `include_tasks` breaks the chain.
    #[test]
    fn static_imports_are_marked() {
        let project = Project::new("static-imports");
        project
            .write(
                "site.yml",
                "---\n- hosts: all\n  tasks:\n    - import_tasks: tasks/a.yml\n",
            )
            .write(
                "tasks/a.yml",
                "---\n- import_tasks: b.yml\n- include_tasks: c.yml\n",
            )
            .write("tasks/b.yml", "---\n- debug: msg=b\n")
            .write("tasks/c.yml", "---\n- import_tasks: d.yml\n")
            .write("tasks/d.yml", "---\n- debug: msg=d\n")
            .write(
                "roles/r/tasks/main.yml",
                "---\n- import_tasks: setup.yml\n- include_tasks: dyn.yml\n",
            )
            .write("roles/r/tasks/setup.yml", "---\n- debug: msg=s\n")
            .write("roles/r/tasks/dyn.yml", "---\n- debug: msg=y\n");
        let prefix = format!("{}/", display_path(&project.dir));
        let mut marked: Vec<String> = discover(std::slice::from_ref(&project.dir), &[], false)
            .into_iter()
            .filter(|c| c.static_import)
            .map(|c| {
                c.rel_path
                    .strip_prefix(&prefix)
                    .unwrap_or(&c.rel_path)
                    .to_string()
            })
            .collect();
        marked.sort();
        assert_eq!(
            marked,
            vec!["roles/r/tasks/setup.yml", "tasks/a.yml", "tasks/b.yml"]
        );
    }

    /// The fixture ansible-lint was run against to pin its traversal
    /// down; the expected list is exactly the files it examined.
    #[test]
    fn default_tracing_reaches_exactly_what_ansible_lint_does() {
        const TASK: &str = "---\n- name: T\n  ansible.builtin.debug:\n    msg: x\n";
        let project = Project::new("upstream-traversal");
        project
            .write(
                "site.yml",
                "---\n- hosts: all\n  vars_files:\n    - vars/vf.yml\n  roles:\n    - web\n  \
                 tasks:\n    - name: A\n      ansible.builtin.include_role:\n        name: pbrole\n    \
                 - name: V\n      ansible.builtin.include_vars: vars/iv.yml\n  \
                 handlers:\n    - name: H\n      ansible.builtin.include_tasks: htasks.yml\n",
            )
            .write("vars/vf.yml", "---\nx: 1\n")
            .write("vars/iv.yml", "---\ny: 1\n")
            .write("htasks.yml", TASK)
            .write("roles/pbrole/tasks/main.yml", TASK)
            .write(
                "roles/web/tasks/main.yml",
                "---\n- name: B\n  ansible.builtin.include_role:\n    name: toprole\n\
                 - name: C\n  block:\n    - name: C1\n      ansible.builtin.include_role:\n        \
                 name: blockrole\n  rescue:\n    - name: R\n      ansible.builtin.include_role:\n        \
                 name: rescuerole\n\
                 - name: S\n  ansible.builtin.import_tasks: ../../../shared/extra.yml\n",
            )
            .write("roles/web/meta/main.yml", "---\ndependencies:\n  - metarole\n")
            .write("roles/web/handlers/main.yml", TASK)
            .write("roles/web/defaults/main.yml", "---\nz: 1\n")
            .write("roles/web/tests/test.yml", TASK)
            .write("roles/web/molecule/default/converge.yml", TASK)
            .write("roles/toprole/tasks/main.yml", TASK)
            .write("roles/blockrole/tasks/main.yml", TASK)
            .write("roles/rescuerole/tasks/main.yml", TASK)
            .write("roles/metarole/tasks/main.yml", TASK)
            .write("shared/extra.yml", TASK);

        assert_eq!(
            project.discover_rel_paths("site.yml"),
            vec![
                "htasks.yml",
                "roles/blockrole/tasks/main.yml",
                "roles/pbrole/tasks/main.yml",
                "roles/web/defaults/main.yml",
                "roles/web/handlers/main.yml",
                "roles/web/meta/main.yml",
                "roles/web/tasks/main.yml",
                "shared/extra.yml",
                "site.yml",
            ]
        );

        // `--extra` reaches everything Ansible can: the top-level and
        // rescue role imports, vars files, and the whole role directory.
        let extended = project.discover_rel_paths_extended("site.yml");
        for path in [
            "roles/toprole/tasks/main.yml",
            "roles/rescuerole/tasks/main.yml",
            "vars/vf.yml",
            "vars/iv.yml",
            "roles/web/tests/test.yml",
            "roles/web/molecule/default/converge.yml",
        ] {
            assert!(
                extended.iter().any(|p| p == path),
                "{path} missing: {extended:?}"
            );
        }
    }

    /// A file reached through a reference is linted as the kind the
    /// reference implies, not as whatever its path suggests.
    #[test]
    fn a_followed_file_carries_the_kind_its_reference_implies() {
        let project = Project::new("kind-hint");
        project
            .write(
                "site.yml",
                "---\n- hosts: all\n  tasks:\n    - import_tasks: shared/t.yml\n  \
                 handlers:\n    - include_tasks: shared/h.yml\n  \
                 pre_tasks:\n    - include_tasks: shared/p.yml\n",
            )
            .write("shared/t.yml", "---\n- debug: msg=t\n")
            .write("shared/h.yml", "---\n- debug: msg=h\n")
            .write("shared/p.yml", "---\n- debug: msg=p\n");
        let candidates = discover(
            std::slice::from_ref(&project.dir.join("site.yml")),
            &[],
            false,
        );
        let hint = |name: &str| {
            candidates
                .iter()
                .find(|c| c.rel_path.ends_with(name))
                .map(|c| c.kind_hint)
        };
        assert_eq!(hint("site.yml"), Some(None));
        assert_eq!(hint("shared/t.yml"), Some(Some(FileKind::Tasks)));
        assert_eq!(hint("shared/h.yml"), Some(Some(FileKind::Handlers)));
        // Upstream types this `pre_tasks`, which no task rule accepts.
        assert_eq!(hint("shared/p.yml"), Some(Some(FileKind::Unknown)));
    }

    /// With a directory argument the walk finds every file, but a file
    /// beside a playbook only becomes a tasks file by being imported as
    /// one — and is linted as one, as upstream lints it.
    #[test]
    fn a_walked_file_takes_the_kind_a_reference_gives_it() {
        let project = Project::new("dir-kind-hint");
        project
            .write(
                "provisioning/main.yml",
                "---\n- hosts: all\n  tasks:\n    - import_tasks: setup.yml\n  \
                 pre_tasks:\n    - include_tasks: pre.yml\n",
            )
            .write(
                "provisioning/setup.yml",
                "---\n- name: T\n  include_tasks: nested.yml\n",
            )
            .write("provisioning/nested.yml", "---\n- debug: msg=n\n")
            .write("provisioning/pre.yml", "---\n- debug: msg=p\n")
            .write("provisioning/tasks/own.yml", "---\n- debug: msg=o\n");
        let candidates = discover(std::slice::from_ref(&project.dir), &[], false);
        let hint = |name: &str| {
            candidates
                .iter()
                .find(|c| c.rel_path.ends_with(name))
                .map(|c| c.kind_hint)
        };
        assert_eq!(hint("provisioning/setup.yml"), Some(Some(FileKind::Tasks)));
        // Traced onward as the tasks file it now is.
        assert_eq!(hint("provisioning/nested.yml"), Some(Some(FileKind::Tasks)));
        // Nothing a task rule accepts: left to its own path.
        assert_eq!(hint("provisioning/pre.yml"), Some(None));
        assert_eq!(hint("provisioning/tasks/own.yml"), Some(None));
        assert_eq!(hint("provisioning/main.yml"), Some(None));
    }

    /// Upstream retries an include target under `tasks/` and then from
    /// each parent directory.
    #[test]
    fn an_include_is_resolved_the_way_upstream_resolves_it() {
        let project = Project::new("include-resolution");
        project
            .write(
                "roles/web/tasks/main.yml",
                "---\n- name: I\n  ansible.builtin.include_tasks: shared.yml\n",
            )
            .write("roles/web/shared.yml", "---\n- debug: msg=hi\n");
        assert_eq!(
            project.discover_rel_paths("roles/web/tasks/main.yml"),
            vec!["roles/web/shared.yml", "roles/web/tasks/main.yml"]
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
            false,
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
    /// An installed collection has no `galaxy.yml`, only `MANIFEST.json`;
    /// its playbooks' own FQCN roles are still its own.
    #[test]
    fn an_fqcn_role_in_an_installed_collection_is_followed() {
        let project = Project::new("fqcn-installed");
        project
            .write(
                "MANIFEST.json",
                r#"{"collection_info": {"namespace": "mycorp", "name": "infra"}}"#,
            )
            .write(
                "playbooks/site.yml",
                "---\n- hosts: all\n  tasks:\n    - name: T\n      ansible.builtin.include_role:\n        name: mycorp.infra.web\n",
            )
            .write("roles/web/tasks/main.yml", "---\n- debug: msg=hi\n");
        assert_eq!(
            project.discover_rel_paths("playbooks/site.yml"),
            vec!["playbooks/site.yml", "roles/web/tasks/main.yml"]
        );
    }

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

        let candidates = discover(std::slice::from_ref(&project.dir), &[], false);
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

        let candidates = discover(std::slice::from_ref(&project.dir), &[], false);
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
    /// ansible-lint lints its own and yamllint's config files as YAML.
    #[test]
    fn yaml_config_files_without_an_extension_are_linted() {
        let project = Project::new("config-files");
        project
            .write(".yamllint", "extends: default\n")
            .write("sub/.ansible-lint", "skip_list: []\n")
            .write("sub/.yamllint.bak", "x\n")
            .write("site.yml", "---\n");
        let candidates = discover(std::slice::from_ref(&project.dir), &[], false);
        let mut names: Vec<String> = candidates
            .iter()
            .map(|c| {
                let rel = c.path.strip_prefix(&project.dir).unwrap();
                rel.to_string_lossy().into_owned()
            })
            .collect();
        names.sort();
        assert_eq!(names, vec![".yamllint", "site.yml", "sub/.ansible-lint"]);
    }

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

        let candidates = discover(std::slice::from_ref(&project.dir), &[], false);
        let rels: Vec<String> = candidates.into_iter().map(|c| c.rel_path).collect();
        assert!(!rels.iter().any(|r| r.contains(".git/")), "{rels:?}");
        assert_eq!(rels.len(), 1, "{rels:?}");
    }

    /// A virtualenv is skipped whatever it is called, by its `pyvenv.cfg`.
    #[test]
    fn virtualenvs_are_skipped() {
        let project = Project::new("virtualenvs");
        project
            .write("site.yml", "---\n")
            .write("venv/pyvenv.cfg", "home = /usr/bin\n")
            .write(
                "venv/lib/python3.12/site-packages/x/plugin.yml",
                "---\nx: 1\n",
            )
            .write("tools/env/pyvenv.cfg", "home = /usr/bin\n")
            .write("tools/env/lib/x.yml", "---\nx: 1\n")
            // Not a virtualenv: merely called one.
            .write("venv_notes/x.yml", "---\nx: 1\n");
        let candidates = discover(std::slice::from_ref(&project.dir), &[], false);
        let mut rels: Vec<String> = candidates
            .iter()
            .map(|c| {
                c.path
                    .strip_prefix(&project.dir)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        rels.sort();
        assert_eq!(rels, ["site.yml", "venv_notes/x.yml"]);
        // Named on the command line, it is linted.
        let named = discover(&[project.dir.join("venv")], &[], false);
        assert_eq!(named.len(), 1);
    }

    /// Outside a git checkout `.gitignore` files are read all the same,
    /// as ansible-lint reads them; the temporary directory is none.
    #[test]
    fn gitignore_applies_outside_a_git_checkout() {
        let project = Project::new("gitignore-no-git");
        project
            .write("site.yml", "---\n")
            .write(".gitignore", "build/\n")
            .write("build/x.yml", "---\nx: 1\n")
            .write("cache/.gitignore", "*\n")
            .write("cache/x.yml", "---\nx: 1\n");
        let candidates = discover(std::slice::from_ref(&project.dir), &[], false);
        let rels: Vec<String> = candidates
            .iter()
            .map(|c| {
                c.path
                    .strip_prefix(&project.dir)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(rels, ["site.yml"], "{rels:?}");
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

        let candidates = discover(std::slice::from_ref(&project.dir), &[], false);
        let rels: Vec<String> = candidates.into_iter().map(|c| c.rel_path).collect();
        assert_eq!(rels.len(), 1, "{rels:?}");
    }
}
