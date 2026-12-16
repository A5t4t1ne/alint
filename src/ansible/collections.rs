//! Argument specs for modules from installed collections.
//!
//! [`crate::ansible::argspecs`] covers `ansible.builtin` from a table
//! generated ahead of time. Everything else — `community.general.ufw`,
//! `kubernetes.core.k8s` — is read here, at lint time, from the
//! collection installed on this machine, the same place ansible-lint's
//! own `args` rule gets it from.
//!
//! # How, without Python
//!
//! ansible-lint imports the module and runs its `main()` with
//! `AnsibleModule` swapped for a stub, which executes third-party code
//! (merely importing some modules writes log files into the working
//! directory). alint reads the module's `DOCUMENTATION` block instead —
//! a YAML string literal every module carries — and merges in the doc
//! fragments it extends, exactly as `ansible-doc` does.
//!
//! That this is as good as running the code was measured, not assumed:
//! across 344 modules sampled from 96 installed collections, the
//! documented options matched the argument spec `main()` really builds
//! for every one of them — names, aliases and required flags. Collections
//! shipped in the `ansible` package are held to that by Ansible's own
//! sanity tests, which compare the two.
//!
//! What documentation cannot say is the conditional part of a spec —
//! `required_if`, `required_one_of`, `required_together` — which only
//! exists as code. Those checks are simply not made; see [`ModuleSpec`]
//! for what is.
//!
//! # Failing silent
//!
//! Every step can come up empty: no such collection, no such module, a
//! module with no `main()` (an action plugin does the work, or it is a
//! PowerShell module's documentation stub — ansible-lint skips both),
//! a `DOCUMENTATION` that is not a plain literal or not YAML. Each of
//! those yields `None`, and the `args` rule says nothing about the task.
//! A doc fragment that cannot be found is subtler: the options it would
//! have contributed are unknown, so the module is marked as accepting
//! arbitrary parameters — its known required parameters are still
//! checked, but nothing is reported as unknown.
//!
//! # Cost, and why there is no cache file
//!
//! Nothing here runs unless a task names a third-party module by its
//! FQCN, and then only once per module per process: the result is kept
//! in memory for the rest of the run (see [`Collections::module_spec`]).
//! Finding the collection paths is a handful of `stat`s; loading one
//! module's spec is reading one file and parsing its YAML.

use std::collections::HashMap;
use std::fmt;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use crate::ansible::argspecs::{ArgType, ModuleSpec, Param};
use crate::yaml::{parse_str, Node, Value};

/// How many `plugin_routing` redirects to follow before giving up — a
/// guard against a redirect cycle in a broken `meta/runtime.yml`.
const MAX_REDIRECTS: usize = 5;

/// Documented "options" that are not real parameters. Ansible's docs use
/// these to describe the free-form string a module accepts instead of (or
/// alongside) a mapping, e.g. `command: echo hi`. alint models that as
/// `Action::free_form`, so carrying them as parameters would both invent
/// arguments nobody passes and hide genuinely unknown ones.
const PSEUDO_PARAMS: &[&str] = &["free_form", "free-form", "key_value"];

/// Where installed collections are, and the specs read from them so far.
///
/// Built cheaply: nothing touches the filesystem until the first
/// third-party module is looked up.
pub struct Collections {
    project_dir: PathBuf,
    locations: OnceLock<Locations>,
    modules: Memo<String, Option<&'static ModuleSpec>>,
    /// `ansible.builtin` specs by short name, read from ansible-core.
    builtins: Memo<String, Option<&'static ModuleSpec>>,
    /// Each collection's `plugin_routing` for modules and action
    /// plugins, by collection directory. Parsed once: a large
    /// collection's `meta/runtime.yml` is tens of kilobytes, and
    /// re-reading it for every module was most of the cost of loading
    /// specs.
    routing: Memo<PathBuf, Arc<Routing>>,
    /// ansible-core's own routing table (`config/ansible_builtin_runtime
    /// .yml`): where the modules that left ansible-core went.
    builtin_routing: OnceLock<RoutingText>,
    /// Action names resolved to the FQCN of what Ansible would run.
    resolved: Memo<String, Option<Arc<str>>>,
    /// Doc fragments by name; most modules of a collection share theirs.
    fragments: Memo<String, Option<Arc<Options>>>,
    /// Every installed become plugin's FQCN, sorted.
    become_plugins: OnceLock<Vec<String>>,
    /// See [`Collections::builtin_tasks`].
    builtin_tasks: OnceLock<Vec<String>>,
    /// See [`Collections::roles_paths`].
    roles_paths: OnceLock<Vec<PathBuf>>,
    /// What each `requirements.yml` read so far names, by path.
    required: Memo<PathBuf, Arc<Vec<String>>>,
}

/// A value computed at most once per key, safely across threads. Keys
/// are claimed under a short lock; the work itself happens outside it,
/// so different keys load in parallel and the same key is never loaded
/// twice.
struct Memo<K, V> {
    cells: Mutex<HashMap<K, Arc<OnceLock<V>>>>,
}

impl<K: std::hash::Hash + Eq + Clone, V: Clone> Memo<K, V> {
    fn new() -> Self {
        Memo {
            cells: Mutex::new(HashMap::new()),
        }
    }

    fn get_or_load(&self, key: &K, load: impl FnOnce() -> V) -> V {
        let cell = {
            let mut cells = self.cells.lock().unwrap_or_else(|e| e.into_inner());
            Arc::clone(cells.entry(key.clone()).or_default())
        };
        cell.get_or_init(load).clone()
    }
}

/// What a collection's `meta/runtime.yml` says about one plugin.
#[derive(Clone, Debug, PartialEq)]
enum Route {
    Redirect(String),
    /// Removed from the collection.
    Tombstone(Removal),
}

/// A `tombstone:` entry: what Ansible says about a removed plugin.
#[derive(Clone, Debug, Default, PartialEq)]
struct Removal {
    warning_text: String,
    removal_date: Option<String>,
    removal_version: Option<String>,
}

impl Removal {
    /// Ansible's message for loading the plugin (`AnsiblePluginRemovedError`).
    fn message(&self, fqcn: &str, plugin_type: &str, collection: &str) -> String {
        let mut first = format!("The '{fqcn}' {plugin_type} has been removed.");
        if !self.warning_text.is_empty() {
            first.push(' ');
            first.push_str(self.warning_text.trim());
        }
        if !first.ends_with(['.', '!', '?']) {
            first.push('.');
        }
        let from = if collection == "ansible.builtin" {
            "ansible-core".to_string()
        } else {
            format!("collection '{collection}'")
        };
        let when = match (&self.removal_date, &self.removal_version) {
            (Some(date), _) => format!(" in a release after {date}"),
            (None, Some(version)) => format!(" version {version}"),
            (None, None) => String::new(),
        };
        format!("{first} This feature was removed from {from}{when}.")
    }
}

/// The `plugin_routing` entries for the two plugin types a task's
/// action can name, and for become plugins (`become_method`).
#[derive(Debug, Default)]
struct Routing {
    modules: HashMap<String, Route>,
    action: HashMap<String, Route>,
    become_plugins: HashMap<String, Route>,
}

impl fmt::Debug for Collections {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Collections")
            .field("project_dir", &self.project_dir)
            .finish_non_exhaustive()
    }
}

/// The directories collections and ansible-core's doc fragments are
/// looked up in.
#[derive(Debug, Default)]
struct Locations {
    /// Directories containing `ansible_collections/`, in Ansible's
    /// search order. The first one holding a collection is the one used,
    /// as Ansible uses it.
    roots: Vec<PathBuf>,
    /// The collection being linted, when the project is a collection
    /// checkout: `("namespace.name", its directory)`.
    own: Option<(String, PathBuf)>,
    /// The installed ansible-core's `ansible` package directory: its
    /// `modules/` hold the `ansible.builtin` modules, its
    /// `plugins/doc_fragments/` the fragments their docs extend.
    core: Option<PathBuf>,
    /// The installed ansible-lint's JSON schemas (`ansiblelint/schemas`),
    /// which the `schema` rule validates files against.
    schemas: Option<PathBuf>,
}

impl Collections {
    /// Look collections up the way Ansible would for a project in
    /// `project_dir`.
    pub fn for_project(project_dir: PathBuf) -> Self {
        Self::with_locations(project_dir, None)
    }

    /// Look collections up only in the given directories (each one
    /// containing `ansible_collections/`), and ansible-core in `core` (an
    /// `ansible` package directory), ignoring the environment.
    pub fn in_roots(roots: Vec<PathBuf>, core: Option<PathBuf>) -> Self {
        let locations = Locations {
            roots,
            own: None,
            core,
            schemas: None,
        };
        let collections = Self::with_locations(PathBuf::new(), Some(locations));
        // The roles path is the environment's, which this ignores.
        let _ = collections.roles_paths.set(Vec::new());
        collections
    }

    /// The same, validating against the JSON schemas in `dir` instead of
    /// an installed ansible-lint's.
    pub fn with_schemas(mut self, dir: PathBuf) -> Self {
        if let Some(locations) = self.locations.get_mut() {
            locations.schemas = Some(dir);
        }
        self
    }

    fn with_locations(project_dir: PathBuf, locations: Option<Locations>) -> Self {
        let cell = OnceLock::new();
        if let Some(locations) = locations {
            let _ = cell.set(locations);
        }
        Collections {
            project_dir,
            locations: cell,
            modules: Memo::new(),
            builtins: Memo::new(),
            routing: Memo::new(),
            builtin_routing: OnceLock::new(),
            resolved: Memo::new(),
            fragments: Memo::new(),
            become_plugins: OnceLock::new(),
            builtin_tasks: OnceLock::new(),
            roles_paths: OnceLock::new(),
            required: Memo::new(),
        }
    }

    fn locations(&self) -> &Locations {
        self.locations
            .get_or_init(|| Locations::discover(&self.project_dir))
    }

    /// The spec of a module named by its FQCN, read from its installed
    /// collection — or `None` whenever there is nothing trustworthy to
    /// check against (see the module docs).
    ///
    /// Each module is read at most once per process, however many tasks
    /// use it and from however many threads.
    pub fn module_spec(&self, fqcn: &str) -> Option<&'static ModuleSpec> {
        self.modules.get_or_load(&fqcn.to_string(), || {
            self.load_module(fqcn, 0)
                .map(|spec| &*Box::leak(Box::new(spec)))
        })
    }

    /// The spec of an `ansible.builtin` module, by its short name, read
    /// from the installed ansible-core the same way a collection's module
    /// is read — or `None` when ansible-core is not found, so the checks
    /// that need it stay silent.
    ///
    /// Unlike [`Collections::module_spec`], a module without a `main()` is
    /// read too: the editor completes `debug:`'s arguments, and the `args`
    /// rule keeps its own list of the builtin action plugins it skips.
    pub fn builtin_spec(&self, short: &str) -> Option<&'static ModuleSpec> {
        self.builtins.get_or_load(&short.to_string(), || {
            let core = self.locations().core.as_ref()?;
            let source =
                std::fs::read_to_string(core.join("modules").join(format!("{short}.py"))).ok()?;
            let mut spec = self.spec_from_source(short, &source)?;
            // Open by design: any fact name, any host variable.
            spec.arbitrary_params |= matches!(short, "set_fact" | "add_host");
            Some(&*Box::leak(Box::new(spec)))
        })
    }

    /// `plugin_routing` of the collection in `collection`.
    fn routing(&self, collection: &Path) -> Arc<Routing> {
        self.routing.get_or_load(&collection.to_path_buf(), || {
            Arc::new(read_routing(collection))
        })
    }

    /// ansible-core's routing table, empty without ansible-core.
    fn builtin_routing(&self) -> &RoutingText {
        self.builtin_routing.get_or_init(|| {
            let content = self
                .locations()
                .core
                .as_ref()
                .and_then(|core| {
                    std::fs::read_to_string(core.join("config/ansible_builtin_runtime.yml")).ok()
                })
                .unwrap_or_default();
            RoutingText::new(content)
        })
    }

    /// Whether ansible-core was found — without it, nothing can be
    /// resolved, and the checks built on resolving stay silent.
    pub fn has_core(&self) -> bool {
        self.locations().core.is_some()
    }

    /// Where ansible-core's routing table sends the unqualified action
    /// `short`, without asking whether anything is installed there: a
    /// collection Ansible adds only for one playbook (the `collections/`
    /// beside it) can still provide it.
    pub fn builtin_redirect(&self, short: &str) -> Option<String> {
        let routing = self.builtin_routing();
        match routing
            .get("action", short)
            .or_else(|| routing.get("modules", short))?
        {
            Route::Redirect(target) => Some(target.to_string()),
            Route::Tombstone(_) => None,
        }
    }

    /// The installed ansible-core's `ansible` package directory.
    pub fn core_dir(&self) -> Option<&Path> {
        self.locations().core.as_deref()
    }

    /// Whether modules may also come from somewhere alint does not look:
    /// `ANSIBLE_LIBRARY`, or `library` in `ansible.cfg`.
    pub fn has_custom_library(&self) -> bool {
        crate::env::var_os("ANSIBLE_LIBRARY").is_some()
            || ansible_cfg_value(&self.project_dir, &["library"]).is_some()
    }

    /// Whether a module of that (short) name is on the module path
    /// ansible-lint runs Ansible with: the project's own `plugins/modules`
    /// when the project is not a collection (ansible-compat adds it), and
    /// Ansible's default `~/.ansible/plugins/modules` and
    /// `/usr/share/ansible/plugins/modules`.
    pub fn library_has(&self, name: &str) -> bool {
        let mut dirs = Vec::new();
        if !self.project_dir.join("galaxy.yml").is_file() {
            dirs.push(self.project_dir.join("plugins/modules"));
        }
        dirs.extend(machine_defaults(
            "~/.ansible/plugins/modules:/usr/share/ansible/plugins/modules",
        ));
        dirs.iter().any(|dir| {
            ["", ".py", ".ps1", ".sh"]
                .iter()
                .any(|ext| dir.join(format!("{name}{ext}")).is_file())
        })
    }

    /// Where Ansible looks for a role by name besides the directories
    /// around the playbook or role naming it: `ANSIBLE_ROLES_PATH`, else
    /// `roles_path` from `ansible.cfg`, else Ansible's default — plus the
    /// project's `roles/` and `.ansible/roles/`, which ansible-lint adds
    /// (the second is where it installs `requirements.yml`).
    pub fn roles_paths(&self) -> &[PathBuf] {
        self.roles_paths.get_or_init(|| {
            let mut paths = if let Some(value) = crate::env::var("ANSIBLE_ROLES_PATH") {
                split_path_list(&value, None)
            } else if let Some((cfg, value)) = ansible_cfg_value(&self.project_dir, &["roles_path"])
            {
                split_path_list(&value, cfg.parent())
            } else {
                machine_defaults("~/.ansible/roles:/usr/share/ansible/roles:/etc/ansible/roles")
            };
            paths.push(self.project_dir.join("roles"));
            paths.push(self.project_dir.join(".ansible/roles"));
            paths
        })
    }

    /// Whether the installed collection `namespace.name` has the role:
    /// `None` when the collection itself is not installed.
    pub fn collection_role(&self, namespace: &str, name: &str, role: &str) -> Option<bool> {
        let dir = self.locations().collection_dir(namespace, name)?;
        Some(dir.join("roles").join(role).is_dir())
    }

    /// Whether a `requirements.yml` names the role or collection `name`:
    /// one in `start` or a directory above it (up to `depth` of them), or
    /// the project's — each at the top, in `roles/`, in `collections/`
    /// or, for a role, in `meta/`. A dependency declared there is one
    /// `ansible-galaxy` installs (ansible-lint installs the project's
    /// itself), not a mistake in the file naming it.
    pub fn is_required(&self, start: &Path, depth: usize, name: &str) -> bool {
        let dirs = start
            .ancestors()
            .take(depth)
            .chain(std::iter::once(self.project_dir.as_path()));
        dirs.flat_map(|dir| {
            ["", "roles/", "collections/", "meta/"]
                .into_iter()
                .flat_map(move |sub| {
                    ["yml", "yaml"].map(|ext| dir.join(format!("{sub}requirements.{ext}")))
                })
        })
        .any(|path| {
            self.required
                .get_or_load(&path, || {
                    Arc::new(crate::ansible::roles::required_names(&path))
                })
                .iter()
                .any(|required| required == name)
        })
    }

    /// Whether one of the requirement files ansible-lint installs before
    /// it lints names the role or collection `name`: the project's own,
    /// at the locations ansible-compat's `REQUIREMENT_LOCATIONS` lists.
    /// Unlike [`Collections::is_required`], a `requirements.yml` further
    /// down the tree does not count, because nothing installs it.
    pub fn is_required_by_project(&self, name: &str) -> bool {
        const LOCATIONS: [&str; 6] = [
            "requirements.yml",
            "roles/requirements.yml",
            "collections/requirements.yml",
            "tests/requirements.yml",
            "tests/integration/requirements.yml",
            "tests/unit/requirements.yml",
        ];
        LOCATIONS.iter().any(|location| {
            let path = self.project_dir.join(location);
            self.required
                .get_or_load(&path, || {
                    Arc::new(crate::ansible::roles::required_names(&path))
                })
                .iter()
                .any(|required| required == name)
        })
    }

    /// Where the installed ansible-lint keeps its JSON schemas, if it is
    /// installed: alint reads them rather than shipping copies.
    pub fn schema_dir(&self) -> Option<&Path> {
        self.locations().schemas.as_deref()
    }

    /// The FQCN of every installed become plugin, sorted: ansible-core's
    /// own and every collection's `plugins/become/`, the way Ansible lists
    /// them (`ansible-doc -t become -l`). Empty without ansible-core.
    pub fn become_plugins(&self) -> &[String] {
        self.become_plugins.get_or_init(|| {
            let locations = self.locations();
            let Some(core) = &locations.core else {
                return Vec::new();
            };
            let mut names = std::collections::BTreeSet::new();
            let mut add = |prefix: &str, dir: &Path| {
                let Ok(entries) = std::fs::read_dir(dir) else {
                    return;
                };
                for entry in entries.flatten() {
                    let file_name = entry.file_name();
                    let Some(stem) = file_name.to_str().and_then(|n| n.strip_suffix(".py")) else {
                        continue;
                    };
                    if !stem.starts_with('_') {
                        names.insert(format!("{prefix}.{stem}"));
                    }
                }
            };
            add("ansible.builtin", &core.join("plugins/become"));
            let mut collections: Vec<(String, PathBuf)> = locations.own.iter().cloned().collect();
            for root in &locations.roots {
                let Ok(namespaces) = std::fs::read_dir(root.join("ansible_collections")) else {
                    continue;
                };
                for namespace in namespaces.flatten() {
                    let Ok(members) = std::fs::read_dir(namespace.path()) else {
                        continue;
                    };
                    for member in members.flatten() {
                        let name = format!(
                            "{}.{}",
                            namespace.file_name().to_string_lossy(),
                            member.file_name().to_string_lossy()
                        );
                        collections.push((name, member.path()));
                    }
                }
            }
            for (name, dir) in collections {
                add(&name, &dir.join("plugins/become"));
            }
            names.into_iter().collect()
        })
    }

    /// Whether `become_method: name` names an installed become plugin:
    /// one of [`Collections::become_plugins`], or a short name Ansible
    /// resolves to one — ansible-core's own (`sudo`), or one its routing
    /// table sends to an installed collection (`doas`). Always true
    /// without ansible-core, when there is nothing to check against.
    pub fn become_method_known(&self, name: &str) -> bool {
        let plugins = self.become_plugins();
        if plugins.is_empty() || plugins.binary_search_by(|p| p.as_str().cmp(name)).is_ok() {
            return true;
        }
        if name.contains('.') {
            return false;
        }
        let builtin = format!("ansible.builtin.{name}");
        if plugins.binary_search(&builtin).is_ok() {
            return true;
        }
        match self.builtin_routing().get("become", name) {
            Some(Route::Redirect(target)) => plugins.binary_search(&target).is_ok(),
            _ => false,
        }
    }

    /// The fully qualified name of what Ansible would run for the action
    /// `name` as a task writes it, the way ansible-lint asks Ansible's
    /// plugin loader (`load_plugin`): an action plugin first, then a
    /// module, following `plugin_routing` redirects — so `seboolean`
    /// resolves to `ansible.posix.seboolean`, `ansible.legacy.copy` to
    /// `ansible.builtin.copy`. `None` when nothing installed answers to
    /// the name, or the trail ends at a removed plugin.
    ///
    /// Like ansible-lint, this ignores a play's `collections:` keyword
    /// and modules in `library/` directories; an unqualified name either
    /// is ansible-core's or is routed from it.
    pub fn resolve_action(&self, name: &str) -> Option<Arc<str>> {
        self.resolved.get_or_load(&name.to_string(), || {
            self.resolve_inner(name, 0).map(Arc::from)
        })
    }

    /// Whether the installed ansible-core handles `short` itself, before
    /// looking for a plugin: its parser's `BUILTIN_TASKS` (`meta`, the
    /// includes and imports). ansible-core 2.16 still lists `include`
    /// there, so a task using it loads although the routing table
    /// already tombstones the plugin; 2.17 dropped it, and the tombstone
    /// is what Ansible then reports. Such a task is not a plugin, so it
    /// does not [resolve](Collections::resolve_action).
    pub fn is_builtin_task(&self, short: &str) -> bool {
        self.builtin_tasks
            .get_or_init(|| {
                self.locations()
                    .core
                    .as_ref()
                    .and_then(|core| std::fs::read_to_string(core.join("parsing/mod_args.py")).ok())
                    .map(|source| builtin_tasks(&source))
                    .unwrap_or_default()
            })
            .iter()
            .any(|name| name == short)
    }

    /// Ansible's message when the action `name` names a removed plugin
    /// (an action plugin or module whose routing ends in a tombstone),
    /// following redirects the way [`Collections::resolve_action`] does.
    pub fn removed_message(&self, name: &str) -> Option<String> {
        self.removal_inner(name, 0)
    }

    fn removal_inner(&self, name: &str, depth: usize) -> Option<String> {
        if depth > MAX_REDIRECTS || name.is_empty() || name.contains("{{") {
            return None;
        }
        let locations = self.locations();
        let short = name
            .strip_prefix("ansible.builtin.")
            .or_else(|| name.strip_prefix("ansible.legacy."))
            .unwrap_or(name);
        let (route, plugin_type, fqcn, collection) = if short.contains('.') {
            let mut segments = name.splitn(3, '.');
            let (namespace, collection_name, rest) =
                (segments.next()?, segments.next()?, segments.next()?);
            let dir = locations.collection_dir(namespace, collection_name)?;
            let routing = self.routing(&dir);
            let (route, plugin_type) = match routing.action.get(rest) {
                Some(route) => (route.clone(), "action plugin"),
                None => (routing.modules.get(rest)?.clone(), "module"),
            };
            (
                route,
                plugin_type,
                name.to_string(),
                format!("{namespace}.{collection_name}"),
            )
        } else {
            let core = locations.core.as_ref()?;
            let is_file = |dir: &str| core.join(dir).join(format!("{short}.py")).is_file();
            if is_file("plugins/action") || is_file("modules") || self.is_builtin_task(short) {
                return None;
            }
            let routing = self.builtin_routing();
            let (route, plugin_type) = match routing.get("action", short) {
                Some(route) => (route, "action plugin"),
                None => (routing.get("modules", short)?, "module"),
            };
            (
                route,
                plugin_type,
                format!("ansible.builtin.{short}"),
                "ansible.builtin".to_string(),
            )
        };
        match route {
            Route::Tombstone(removal) => Some(removal.message(&fqcn, plugin_type, &collection)),
            Route::Redirect(target) => self.removal_inner(&target, depth + 1),
        }
    }

    fn resolve_inner(&self, name: &str, depth: usize) -> Option<String> {
        if depth > MAX_REDIRECTS || name.is_empty() || name.contains("{{") {
            return None;
        }
        let locations = self.locations();
        let short = name
            .strip_prefix("ansible.builtin.")
            .or_else(|| name.strip_prefix("ansible.legacy."))
            .unwrap_or(name);
        if !short.contains('.') {
            let core = locations.core.as_ref()?;
            let is_file = |dir: &str| core.join(dir).join(format!("{short}.py")).is_file();
            if is_file("plugins/action") || is_file("modules") {
                return Some(format!("ansible.builtin.{short}"));
            }
            let routing = self.builtin_routing();
            return match routing
                .get("action", short)
                .or_else(|| routing.get("modules", short))?
            {
                Route::Tombstone(_) => None,
                Route::Redirect(target) => self.resolve_inner(&target, depth + 1),
            };
        }

        let mut segments = name.splitn(3, '.');
        let (namespace, collection_name, rest) =
            (segments.next()?, segments.next()?, segments.next()?);
        let collection = locations.collection_dir(namespace, collection_name)?;
        let routing = self.routing(&collection);
        if let Some(route) = routing
            .action
            .get(rest)
            .or_else(|| routing.modules.get(rest))
        {
            return match route {
                Route::Tombstone(_) => None,
                Route::Redirect(target) => self.resolve_inner(target, depth + 1),
            };
        }
        let relative = rest.replace('.', "/");
        let action_plugin = collection
            .join("plugins/action")
            .join(format!("{relative}.py"));
        let modules = collection.join("plugins/modules");
        let has_module = ["py", "ps1"]
            .iter()
            .any(|ext| modules.join(format!("{relative}.{ext}")).is_file());
        (action_plugin.is_file() || has_module).then(|| name.to_string())
    }

    fn fragment(&self, name: &str) -> Option<Arc<Options>> {
        self.fragments.get_or_load(&name.to_string(), || {
            load_fragment(self.locations(), name).map(Arc::new)
        })
    }
}

// ---- finding the collections --------------------------------------------

impl Locations {
    /// Ansible's own search order, reproduced without running it:
    ///
    /// 1. the project's `collections/` directory (Ansible adds a
    ///    playbook's adjacent `collections/`, and ansible-lint adds the
    ///    project's);
    /// 2. `ANSIBLE_COLLECTIONS_PATH`, else `collections_path` from the
    ///    first `ansible.cfg` found, else Ansible's default
    ///    `~/.ansible/collections:/usr/share/ansible/collections`;
    /// 3. the `site-packages` of the Python that Ansible runs on, where
    ///    the `ansible` package installs its collections — found by
    ///    reading the interpreter from the `ansible-lint`/`ansible`
    ///    scripts' `#!` line, so nothing is executed.
    ///
    /// Plus the project itself, when it is a collection checkout: its own
    /// modules are referenced by FQCN from its own playbooks and roles.
    fn discover(project_dir: &Path) -> Self {
        let mut roots = vec![project_dir.join("collections")];
        roots.extend(configured_paths(project_dir));

        // ansible-core is looked for whether or not Python's path is
        // searched for collections: that switch is about collections.
        let sites = python_site_dirs();
        let core = sites
            .iter()
            .map(|site| site.join("ansible"))
            .find(|core| core.join("modules").is_dir());
        let schemas = sites
            .iter()
            .map(|site| site.join("ansiblelint/schemas"))
            .find(|dir| dir.join("playbook.json").is_file());
        if scan_sys_path() {
            roots.extend(sites.iter().cloned());
        }

        let mut seen = std::collections::HashSet::new();
        let roots = roots
            .into_iter()
            .map(|root| {
                // A configured path may name `ansible_collections/`
                // itself rather than the directory holding it.
                if root
                    .file_name()
                    .is_some_and(|name| name == "ansible_collections")
                {
                    root.parent().map(Path::to_path_buf).unwrap_or(root)
                } else {
                    root
                }
            })
            .filter(|root| root.join("ansible_collections").is_dir())
            .filter(|root| seen.insert(root.canonicalize().unwrap_or_else(|_| root.clone())))
            .collect();

        let own = collection_identity(project_dir)
            .map(|(namespace, name)| (format!("{namespace}.{name}"), project_dir.to_path_buf()));

        Locations {
            roots,
            own,
            core,
            schemas,
        }
    }

    /// The directory of an installed collection.
    fn collection_dir(&self, namespace: &str, name: &str) -> Option<PathBuf> {
        if let Some((own, dir)) = &self.own {
            if *own == format!("{namespace}.{name}") {
                return Some(dir.clone());
            }
        }
        self.roots
            .iter()
            .map(|root| root.join("ansible_collections").join(namespace).join(name))
            .find(|dir| dir.is_dir())
    }
}

/// `ANSIBLE_COLLECTIONS_PATH` (or its older plural spelling), else
/// `collections_path` from `ansible.cfg`, else Ansible's default.
fn configured_paths(project_dir: &Path) -> Vec<PathBuf> {
    let from_env = crate::env::var("ANSIBLE_COLLECTIONS_PATH")
        .or_else(|| crate::env::var("ANSIBLE_COLLECTIONS_PATHS"));
    if let Some(value) = from_env {
        return split_path_list(&value, None);
    }
    if let Some((cfg, value)) =
        ansible_cfg_value(project_dir, &["collections_path", "collections_paths"])
    {
        return split_path_list(&value, cfg.parent());
    }
    machine_defaults("~/.ansible/collections:/usr/share/ansible/collections")
}

/// One of Ansible's built-in default path lists. These name places on
/// this machine rather than in the project, so an isolated run (see
/// [`crate::env`]) has none.
fn machine_defaults(list: &str) -> Vec<PathBuf> {
    if crate::env::isolated() {
        return Vec::new();
    }
    split_path_list(list, None)
}

/// `ANSIBLE_COLLECTIONS_SCAN_SYS_PATH`: Ansible's switch for whether
/// Python's own path is searched for collections. On unless turned off.
fn scan_sys_path() -> bool {
    !crate::env::var("ANSIBLE_COLLECTIONS_SCAN_SYS_PATH").is_some_and(|value| {
        matches!(
            value.to_ascii_lowercase().as_str(),
            "false" | "no" | "0" | "off"
        )
    })
}

/// A `:`-separated path list with `~` and `$VAR` expanded, relative
/// entries resolved against `base` (the config file's directory, as
/// Ansible resolves them).
fn split_path_list(value: &str, base: Option<&Path>) -> Vec<PathBuf> {
    value
        .split(':')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(|part| {
            let path = PathBuf::from(expand(part));
            match base {
                Some(base) if path.is_relative() => base.join(path),
                _ => path,
            }
        })
        .collect()
}

/// `~` and `$VAR`/`${VAR}` expansion, as Ansible applies to path
/// settings.
fn expand(text: &str) -> String {
    let home = crate::env::var("HOME").unwrap_or_default();
    let text = match text.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("{home}{rest}"),
        _ => text.to_string(),
    };
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '$' {
            out.push(c);
            continue;
        }
        let braced = chars.peek() == Some(&'{');
        if braced {
            chars.next();
        }
        let mut name = String::new();
        while let Some(&next) = chars.peek() {
            if next.is_ascii_alphanumeric() || next == '_' {
                name.push(next);
                chars.next();
            } else {
                break;
            }
        }
        if braced && chars.peek() == Some(&'}') {
            chars.next();
        }
        match crate::env::var(&name) {
            Some(value) if !name.is_empty() => out.push_str(&value),
            // Unset variables are left as written, like Python's
            // `os.path.expandvars`.
            _ => {
                out.push('$');
                if braced {
                    out.push('{');
                }
                out.push_str(&name);
                if braced {
                    out.push('}');
                }
            }
        }
    }
    out
}

/// The value of the first of `keys` under `[defaults]` in the
/// `ansible.cfg` Ansible would read — `ANSIBLE_CONFIG`, else the
/// project's, else `~/.ansible.cfg`, else `/etc/ansible/ansible.cfg`.
fn ansible_cfg_value(project_dir: &Path, keys: &[&str]) -> Option<(PathBuf, String)> {
    let home = crate::env::var("HOME").map(PathBuf::from);
    let from_env = crate::env::var("ANSIBLE_CONFIG").map(|value| {
        let path = PathBuf::from(expand(&value));
        if path.is_dir() {
            path.join("ansible.cfg")
        } else {
            path
        }
    });
    let candidates = from_env
        .into_iter()
        .chain([project_dir.join("ansible.cfg")])
        .chain(home.map(|home| home.join(".ansible.cfg")))
        .chain((!crate::env::isolated()).then(|| PathBuf::from("/etc/ansible/ansible.cfg")));
    // Only the first config file that exists is read — Ansible does not
    // layer them.
    let cfg = candidates.into_iter().find(|path| path.is_file())?;
    let content = std::fs::read_to_string(&cfg).ok()?;
    let value = ini_value(&content, "defaults", keys)?;
    Some((cfg, value))
}

/// A minimal INI reader: the value of the first of `keys` in `section`.
fn ini_value(content: &str, section: &str, keys: &[&str]) -> Option<String> {
    let mut in_section = false;
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(name) = line
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
        {
            in_section = name.trim() == section;
            continue;
        }
        if !in_section {
            continue;
        }
        let Some(split) = line.find(['=', ':']) else {
            continue;
        };
        let key = line[..split].trim();
        if keys.contains(&key) {
            return Some(line[split + 1..].trim().to_string());
        }
    }
    None
}

/// The version of the ansible-lint installed where ansible-core is
/// looked for (see [`python_site_dirs`]): the first `site-packages` that
/// holds the `ansiblelint` package, read from its metadata. Nothing is
/// executed, and the answer is the copy the `ansible-lint` on `PATH`
/// runs from whenever there is one.
pub fn installed_ansible_lint_version() -> Option<String> {
    python_site_dirs()
        .iter()
        .find_map(|site| crate::upstream::installed_in(site))
}

/// The `site-packages` (or Debian `dist-packages`) directories of the
/// Python interpreters `ansible-lint` and `ansible` are installed for,
/// plus the user site directory, in that order — found once per process,
/// since both the ansible-lint version and ansible-core are looked up
/// there.
fn python_site_dirs() -> &'static [PathBuf] {
    static SITES: OnceLock<Vec<PathBuf>> = OnceLock::new();
    SITES.get_or_init(find_python_site_dirs)
}

fn find_python_site_dirs() -> Vec<PathBuf> {
    let mut prefixes: Vec<PathBuf> = Vec::new();
    let mut versions: Vec<(PathBuf, String)> = Vec::new();
    for tool in ["ansible-lint", "ansible", "ansible-playbook"] {
        let Some(interpreter) = which(tool).and_then(|script| shebang_interpreter(&script)) else {
            continue;
        };
        // `<prefix>/bin/python3` — a virtualenv's python is a symlink to
        // the system one, so the prefix is deliberately not canonicalized.
        if let Some(prefix) = interpreter.parent().and_then(Path::parent) {
            prefixes.push(prefix.to_path_buf());
            // The symlink's target does name the version, which spares
            // listing a `/usr/lib` of thousands of entries to find it.
            if let Some(version) = python_version_of(&interpreter) {
                versions.push((prefix.to_path_buf(), version));
            }
        }
    }
    // An activated environment whose `bin/` is not on `PATH` (some editors
    // and IDEs set the variable only) — after the scripts' own
    // interpreters, which are what ansible-lint itself runs on.
    for variable in ["VIRTUAL_ENV", "CONDA_PREFIX"] {
        if let Some(prefix) = crate::env::var_os(variable).filter(|v| !v.is_empty()) {
            prefixes.push(PathBuf::from(prefix));
        }
    }
    let home = crate::env::var_os("HOME").map(PathBuf::from);
    site_dirs(&prefixes, &versions, home.as_deref())
}

/// The names in `BUILTIN_TASKS = frozenset(add_internal_fqcns((...)))`
/// of ansible-core's `parsing/mod_args.py`.
fn builtin_tasks(source: &str) -> Vec<String> {
    let Some(start) = source.find("BUILTIN_TASKS") else {
        return Vec::new();
    };
    let body = &source[start..];
    let body = &body[..body.find(")))").unwrap_or(body.len())];
    body.split(['\'', '"'])
        .skip(1)
        .step_by(2)
        .map(str::to_string)
        .collect()
}

/// `python3.12` for an interpreter that is, or links to, `python3.12`.
fn python_version_of(interpreter: &Path) -> Option<String> {
    let real = interpreter.canonicalize().ok()?;
    let name = real.file_name()?.to_str()?;
    let digits = name.strip_prefix("python3.")?;
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())).then(|| name.to_string())
}

/// The `site-packages`/`dist-packages` directories that exist for the
/// given Python installation prefixes, then the user site directories
/// under `home`: Linux's `~/.local/lib/python3.X/site-packages` and
/// macOS's `~/Library/Python/3.X/lib/python/site-packages` (where
/// `pip install --user` puts packages for python.org's Python).
///
/// `known_versions` names the Python version of a prefix when its
/// interpreter said so; other prefixes have their `lib` listed instead.
fn site_dirs(
    prefixes: &[PathBuf],
    known_versions: &[(PathBuf, String)],
    home: Option<&Path>,
) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut seen_prefixes: Vec<&PathBuf> = Vec::new();
    for prefix in prefixes {
        if seen_prefixes.contains(&prefix) {
            continue;
        }
        seen_prefixes.push(prefix);
        let known = known_versions
            .iter()
            .find(|(known, _)| known == prefix)
            .map(|(_, version)| version.as_str());
        let versions_under = |lib: &Path| match known {
            Some(version) => vec![lib.join(version)],
            None => python_version_dirs(lib),
        };
        for lib in ["lib", "lib64"] {
            for version in versions_under(&prefix.join(lib)) {
                dirs.push(version.join("site-packages"));
                dirs.push(version.join("dist-packages"));
            }
        }
        dirs.push(prefix.join("lib/python3/dist-packages"));
        for version in versions_under(&prefix.join("local/lib")) {
            dirs.push(version.join("dist-packages"));
        }
    }
    if let Some(home) = home {
        for version in python_version_dirs(&home.join(".local/lib")) {
            dirs.push(version.join("site-packages"));
        }
        if let Ok(entries) = std::fs::read_dir(home.join("Library/Python")) {
            let mut versions: Vec<PathBuf> = entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with("3."))
                })
                .collect();
            versions.sort();
            versions.reverse();
            dirs.extend(
                versions
                    .into_iter()
                    .map(|version| version.join("lib/python/site-packages")),
            );
        }
    }
    dirs.retain(|dir| dir.is_dir());
    dirs
}

/// `python3.*` directories under `lib`, newest first.
fn python_version_dirs(lib: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(lib) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with("python3"))
        })
        .map(|entry| entry.path())
        .collect();
    dirs.sort();
    dirs.reverse();
    dirs
}

fn which(program: &str) -> Option<PathBuf> {
    let path = crate::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(program))
        .find(|candidate| candidate.is_file())
}

/// The interpreter a script's `#!` line names, resolving `env python3`
/// through `PATH`.
fn shebang_interpreter(script: &Path) -> Option<PathBuf> {
    use std::io::{BufRead, BufReader};
    let file = std::fs::File::open(script).ok()?;
    let mut reader = BufReader::new(file).take(2048);
    let mut first = String::new();
    reader.read_line(&mut first).ok()?;
    let mut words = first.strip_prefix("#!")?.split_whitespace();
    let program = PathBuf::from(words.next()?);
    if program.file_name().is_some_and(|name| name == "env") {
        let target = words.find(|word| !word.starts_with('-'))?;
        return which(target);
    }
    // pip (distlib) and uv fall back to a `/bin/sh` wrapper when the
    // interpreter's path holds a space or is too long for a `#!` line
    // (127 bytes on Linux, 512 on macOS) — a virtualenv under
    // `~/My Projects/`, say. The real interpreter is on the next line:
    //
    //     #!/bin/sh
    //     '''exec' "/path with spaces/bin/python" "$0" "$@"
    //     ' '''
    if program.file_name().is_some_and(|name| name == "sh") {
        let mut second = String::new();
        reader.read_line(&mut second).ok()?;
        return sh_wrapper_interpreter(&second);
    }
    Some(program)
}

/// The interpreter from the `'''exec' <python> "$0" "$@"` line of a
/// `/bin/sh` script wrapper: double-quoted (distlib, when the path has a
/// space), single-quoted, or bare (distlib, when it is merely long).
/// distlib also writes `/usr/bin/env "<python>"` for an env-based
/// interpreter, which is resolved through `PATH` like a plain `env`.
fn sh_wrapper_interpreter(line: &str) -> Option<PathBuf> {
    let rest = line.trim_start().strip_prefix("'''exec' ")?.trim_start();
    let (word, rest) = take_shell_word(rest)?;
    if Path::new(&word)
        .file_name()
        .is_some_and(|name| name == "env")
    {
        let (target, _) = take_shell_word(rest.trim_start())?;
        return which(&target).or_else(|| Some(PathBuf::from(target)));
    }
    Some(PathBuf::from(word))
}

/// One shell word: a `"…"` or `'…'` quoted string, or a bare run of
/// non-space characters. Returns it and the text after it.
fn take_shell_word(text: &str) -> Option<(String, &str)> {
    let quote = text.chars().next()?;
    if quote == '"' || quote == '\'' {
        let end = text[1..].find(quote)? + 1;
        return Some((text[1..end].to_string(), &text[end + 1..]));
    }
    let end = text.find(char::is_whitespace).unwrap_or(text.len());
    (end > 0).then(|| (text[..end].to_string(), &text[end..]))
}

/// `(namespace, name)` of the collection whose root is `dir`, from its
/// `galaxy.yml` or, for an installed one, its `MANIFEST.json`.
fn collection_identity(dir: &Path) -> Option<(String, String)> {
    for name in ["galaxy.yml", "galaxy.yaml"] {
        if let Ok(content) = std::fs::read_to_string(dir.join(name)) {
            let parsed = parse_str(&content).ok()?;
            let root = parsed.docs.first()?;
            let field = |key: &str| root.get(key).and_then(Node::as_str).map(str::to_string);
            return Some((field("namespace")?, field("name")?));
        }
    }
    let content = std::fs::read_to_string(dir.join("MANIFEST.json")).ok()?;
    let json: serde_json::Value = serde_json::from_str(&content).ok()?;
    let info = json.get("collection_info")?;
    let field = |key: &str| info.get(key)?.as_str().map(str::to_string);
    Some((field("namespace")?, field("name")?))
}

// ---- reading a module ----------------------------------------------------

/// Documented options by name, in document order.
type Options = Vec<(String, DocOption)>;

/// One documented option while fragments are being merged in. Every
/// field is optional because a module may override only some of a
/// fragment's fields, and Ansible merges field by field.
#[derive(Clone, Default)]
struct DocOption {
    ty: Option<String>,
    required: Option<bool>,
    aliases: Option<Vec<String>>,
    /// `None` also when the choices are not all strings — see
    /// [`string_choices`].
    choices: Option<Vec<String>>,
}

impl Collections {
    fn load_module(&self, fqcn: &str, depth: usize) -> Option<ModuleSpec> {
        let locations = self.locations();
        let mut segments = fqcn.split('.');
        let (namespace, name) = (segments.next()?, segments.next()?);
        let module_path: Vec<&str> = segments.collect();
        if module_path.is_empty() || namespace == "ansible" && matches!(name, "builtin" | "legacy")
        {
            return None;
        }
        let collection = locations.collection_dir(namespace, name)?;

        match self
            .routing(&collection)
            .modules
            .get(&module_path.join("."))
        {
            Some(Route::Tombstone(_)) => return None,
            Some(Route::Redirect(target)) => {
                if depth >= MAX_REDIRECTS {
                    return None;
                }
                return self.load_module(target, depth + 1);
            }
            None => {}
        }

        let file = collection
            .join("plugins/modules")
            .join(module_path.join("/"))
            .with_extension("py");
        let source = std::fs::read_to_string(file).ok()?;
        // ansible-lint skips a module with no `main()`: its options are
        // implemented by an action plugin, which may rename or fill them in
        // before anything is validated, or it is the documentation stub of a
        // PowerShell module.
        if !has_main(&source) {
            return None;
        }
        self.spec_from_source(fqcn, &source)
    }

    /// A module's spec from its source: the `DOCUMENTATION` block with the
    /// doc fragments it extends merged in.
    fn spec_from_source(&self, name: &str, source: &str) -> Option<ModuleSpec> {
        let doc_text = python_string(source, "DOCUMENTATION", false)?;
        let parsed = parse_str(&doc_text).ok()?;
        let doc = parsed.docs.into_iter().next()?;

        let mut options = doc_options(&doc);
        let mut complete = true;
        for fragment in fragment_names(&doc) {
            match self.fragment(&fragment) {
                Some(fragment_options) => merge_fragment(&mut options, &fragment_options),
                None => complete = false,
            }
        }

        let mut params: Vec<Param> = options
            .into_iter()
            .filter(|(name, _)| !PSEUDO_PARAMS.contains(&name.as_str()))
            .map(|(name, option)| Param {
                name: leak_str(name),
                ty: arg_type(option.ty.as_deref()),
                required: option.required.unwrap_or(false),
                aliases: leak_strs(option.aliases.unwrap_or_default()),
                choices: leak_strs(option.choices.unwrap_or_default()),
            })
            .collect();
        params.sort_by_key(|param| param.name);
        Some(ModuleSpec {
            name: leak_str(name.to_string()),
            // A module with no documented parameters tells us nothing, and
            // one missing a fragment's share is not fully known; in both
            // cases no argument can be called unknown.
            arbitrary_params: params.is_empty() || !complete,
            params: Box::leak(params.into_boxed_slice()),
            has_main: has_main(source),
        })
    }
}

/// A collection's `plugin_routing` from its `meta/runtime.yml`: the
/// redirected and the removed modules and action plugins. Empty when
/// there is none.
fn read_routing(collection: &Path) -> Routing {
    std::fs::read_to_string(collection.join("meta/runtime.yml"))
        .map(|content| parse_routing(&content))
        .unwrap_or_default()
}

fn parse_routing(content: &str) -> Routing {
    let Ok(parsed) = parse_str(content) else {
        return Routing::default();
    };
    let routing = parsed
        .docs
        .first()
        .and_then(|root| root.get("plugin_routing"));
    let section = |name: &str| {
        let mut routes = HashMap::new();
        let entries = routing
            .and_then(|routing| routing.get(name))
            .and_then(Node::as_map)
            .unwrap_or(&[]);
        for (plugin, entry) in entries {
            let Some(plugin) = plugin.as_str() else {
                continue;
            };
            let route = if let Some(tombstone) = entry.get("tombstone") {
                let field = |key: &str| {
                    tombstone.get(key).and_then(|v| match &v.value {
                        Value::Str(s) => Some(s.clone()),
                        Value::Int(i) => Some(i.to_string()),
                        Value::Float(f) => Some(f.to_string()),
                        _ => None,
                    })
                };
                Route::Tombstone(Removal {
                    warning_text: field("warning_text").unwrap_or_default(),
                    removal_date: field("removal_date"),
                    removal_version: field("removal_version"),
                })
            } else if let Some(target) = entry.get("redirect").and_then(Node::as_str) {
                Route::Redirect(target.to_string())
            } else {
                continue;
            };
            routes.insert(plugin.to_string(), route);
        }
        routes
    };
    Routing {
        modules: section("modules"),
        action: section("action"),
        become_plugins: section("become"),
    }
}

/// ansible-core's own routing table, looked up a name at a time in its
/// text rather than parsed: the file is 370 KB of one fixed, tidy shape
/// (two-space indents, one entry per key), and a run that wants a few
/// names out of it should not pay for all 3,800. Text in any other shape
/// is parsed after all.
/// An entry's name, and where its fields start, as byte offsets.
type RoutingEntry = (std::ops::Range<usize>, usize);

struct RoutingText {
    content: String,
    /// Each wanted section's entries: `(name, where its fields start)`,
    /// sorted by name, as byte ranges into `content`.
    sections: Vec<(&'static str, Vec<RoutingEntry>)>,
    parsed: Option<Routing>,
}

impl RoutingText {
    fn new(content: String) -> Self {
        let mut sections: Vec<(&'static str, Vec<RoutingEntry>)> = Vec::new();
        let mut shaped = !content.contains('\t');
        let mut in_routing = false;
        let mut current: Option<usize> = None;
        let mut offset = 0;
        for line in content.split_inclusive('\n') {
            let start = offset;
            offset += line.len();
            let text = line.trim();
            if text.is_empty() || text.starts_with('#') {
                continue;
            }
            let indent = line.len() - line.trim_start().len();
            match indent {
                0 => {
                    in_routing = text == "plugin_routing:";
                    current = None;
                }
                2 if in_routing => {
                    current = match text {
                        "modules:" => Some("modules"),
                        "action:" => Some("action"),
                        "become:" => Some("become"),
                        _ => None,
                    }
                    .map(|name| {
                        sections.push((name, Vec::new()));
                        sections.len() - 1
                    });
                }
                4 => {
                    let Some(index) = current else { continue };
                    let Some(name) = text.strip_suffix(':') else {
                        shaped = false;
                        continue;
                    };
                    let name = super::splitter::unquote(name);
                    let name_start = start + line.find(name).unwrap_or(indent);
                    sections[index]
                        .1
                        .push((name_start..name_start + name.len(), offset));
                }
                _ => {}
            }
        }
        for (_, entries) in &mut sections {
            entries.sort_by(|a, b| content[a.0.clone()].cmp(&content[b.0.clone()]));
        }
        shaped &= !sections.is_empty() || content.is_empty();
        let parsed = (!shaped).then(|| parse_routing(&content));
        RoutingText {
            content,
            sections,
            parsed,
        }
    }

    fn get(&self, section: &str, name: &str) -> Option<Route> {
        if let Some(parsed) = &self.parsed {
            let routes = match section {
                "action" => &parsed.action,
                "become" => &parsed.become_plugins,
                _ => &parsed.modules,
            };
            return routes.get(name).cloned();
        }
        let (_, entries) = self.sections.iter().find(|(s, _)| *s == section)?;
        let index = entries
            .binary_search_by(|(range, _)| self.content[range.clone()].cmp(name))
            .ok()?;
        let mut route = None;
        let mut in_tombstone = false;
        for line in self.content[entries[index].1..].split('\n') {
            let indent = line.len() - line.trim_start().len();
            let field = line.trim();
            if field.is_empty() || field.starts_with('#') {
                continue;
            }
            if indent <= 4 {
                break;
            }
            if indent != 6 {
                // A tombstone's own fields.
                if let (true, Some(Route::Tombstone(removal))) = (in_tombstone, &mut route) {
                    if let Some((key, value)) = field.split_once(':') {
                        let value = super::splitter::unquote(value.trim()).to_string();
                        match key.trim() {
                            "warning_text" => removal.warning_text = value,
                            "removal_date" => removal.removal_date = Some(value),
                            "removal_version" => removal.removal_version = Some(value),
                            _ => {}
                        }
                    }
                }
                continue;
            }
            in_tombstone = field.starts_with("tombstone:");
            if in_tombstone {
                route = Some(Route::Tombstone(Removal::default()));
            } else if let Some(target) = field.strip_prefix("redirect:") {
                if route.is_none() {
                    let target = super::splitter::unquote(target.trim());
                    route = Some(Route::Redirect(target.to_string()));
                }
            }
        }
        route
    }
}

/// Whether the module defines or imports a top-level `main` — the
/// static equivalent of upstream's `hasattr(module, "main")`, which
/// agreed with actually importing the module on all 400 modules it was
/// compared against.
fn has_main(source: &str) -> bool {
    source.lines().any(|line| {
        line.starts_with("def main(")
            || line.starts_with("def main (")
            || line.starts_with("async def main(")
            || (line.starts_with("main") && line[4..].trim_start().starts_with('='))
            || (line.starts_with("from ")
                && line.split_once(" import ").is_some_and(|(_, names)| {
                    names
                        .split(|c: char| c == ',' || c.is_whitespace() || c == '(' || c == ')')
                        .any(|word| word == "main")
                }))
    })
}

/// The documented options, in document order.
fn doc_options(doc: &Node) -> Vec<(String, DocOption)> {
    let Some(entries) = doc.get("options").and_then(Node::as_map) else {
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(|(key, value)| Some((key.as_str()?.to_string(), doc_option(value))))
        .collect()
}

fn doc_option(value: &Node) -> DocOption {
    DocOption {
        ty: value.get("type").and_then(Node::as_str).map(str::to_string),
        required: value.get("required").and_then(Node::as_bool),
        aliases: value.get("aliases").map(|aliases| {
            aliases
                .as_seq()
                .unwrap_or(&[])
                .iter()
                .filter_map(|alias| alias.as_str().map(str::to_string))
                .collect()
        }),
        choices: value.get("choices").map(string_choices),
    }
}

/// A `choices` list (or, in newer docs, mapping of value to
/// description) as strings — or empty when any choice is not a string.
///
/// The `args` rule only compares string values against choices, and a
/// non-string choice (`choices: [0, 1]`, `[true, false]`) has a written
/// form that differs from what Ansible compares after type conversion.
/// Keeping those would flag valid input, so they are not checked at all.
fn string_choices(choices: &Node) -> Vec<String> {
    let values: Vec<&Node> = match &choices.value {
        Value::Seq(items) => items.iter().collect(),
        Value::Map(entries) => entries.iter().map(|(key, _)| key).collect(),
        _ => return Vec::new(),
    };
    let strings: Option<Vec<String>> = values
        .iter()
        .map(|value| match &value.value {
            Value::Str(text) => Some(text.clone()),
            _ => None,
        })
        .collect();
    strings.unwrap_or_default()
}

/// `extends_documentation_fragment`, as a list or a comma-separated
/// string.
fn fragment_names(doc: &Node) -> Vec<String> {
    match doc
        .get("extends_documentation_fragment")
        .map(|node| &node.value)
    {
        Some(Value::Seq(items)) => items
            .iter()
            .filter_map(|item| item.as_str().map(|name| name.trim().to_string()))
            .collect(),
        Some(Value::Str(text)) => text
            .split(',')
            .map(|name| name.trim().to_string())
            .collect(),
        _ => Vec::new(),
    }
}

/// Ansible's `merge_fragment` for `options`: a fragment's option is
/// added, and where the module documents the same option too, the
/// module's fields win field by field.
fn merge_fragment(options: &mut Vec<(String, DocOption)>, fragment: &[(String, DocOption)]) {
    for (name, from_fragment) in fragment.iter().cloned() {
        match options.iter_mut().find(|(existing, _)| *existing == name) {
            Some((_, from_module)) => {
                let merged = DocOption {
                    ty: from_module.ty.take().or(from_fragment.ty),
                    required: from_module.required.or(from_fragment.required),
                    aliases: from_module.aliases.take().or(from_fragment.aliases),
                    choices: from_module.choices.take().or(from_fragment.choices),
                };
                *from_module = merged;
            }
            None => options.push((name, from_fragment)),
        }
    }
}

/// The options a doc fragment contributes, resolved the way Ansible's
/// `add_fragments` does: the name as a fragment plugin first, and if
/// there is none, its last segment as the variable to read
/// (`community.general.proxmox.actiongroup_proxmox` is the
/// `ACTIONGROUP_PROXMOX` variable of the `community.general.proxmox`
/// fragment). `None` when the fragment cannot be found or read.
fn load_fragment(locations: &Locations, name: &str) -> Option<Vec<(String, DocOption)>> {
    let (file, variable) = match fragment_file(locations, name) {
        Some(file) => (file, "DOCUMENTATION".to_string()),
        None => {
            let (plugin, variable) = name.rsplit_once('.')?;
            (
                fragment_file(locations, plugin)?,
                variable.to_ascii_uppercase(),
            )
        }
    };
    let source = std::fs::read_to_string(file).ok()?;
    let text = fragment_text(&source, &variable)?;
    let parsed = parse_str(&text).ok()?;
    let doc = parsed.docs.into_iter().next()?;
    Some(doc_options(&doc))
}

/// The file of a doc fragment plugin: ansible-core's for a bare or
/// `ansible.builtin.` name, the collection's for an FQCN.
fn fragment_file(locations: &Locations, name: &str) -> Option<PathBuf> {
    let segments: Vec<&str> = name.split('.').collect();
    let path = match segments.as_slice() {
        [single] | ["ansible", "builtin", single] => locations
            .core
            .as_ref()?
            .join("plugins/doc_fragments")
            .join(format!("{single}.py")),
        [namespace, collection, rest @ ..] if !rest.is_empty() => locations
            .collection_dir(namespace, collection)?
            .join("plugins/doc_fragments")
            .join(rest.join("/"))
            .with_extension("py"),
        _ => return None,
    };
    path.is_file().then_some(path)
}

fn arg_type(ty: Option<&str>) -> ArgType {
    match ty {
        Some("bool") => ArgType::Bool,
        Some("int") => ArgType::Int,
        Some("float") => ArgType::Float,
        Some("list") => ArgType::List,
        Some("dict") => ArgType::Dict,
        Some("path") => ArgType::Path,
        Some("str" | "jsonarg" | "json" | "bytes" | "bits" | "sid") => ArgType::Str,
        _ => ArgType::Raw,
    }
}

fn leak_str(text: String) -> &'static str {
    Box::leak(text.into_boxed_str())
}

fn leak_strs(items: Vec<String>) -> &'static [&'static str] {
    let leaked: Vec<&'static str> = items.into_iter().map(leak_str).collect();
    Box::leak(leaked.into_boxed_slice())
}

// ---- reading Python source -----------------------------------------------

/// The value of a string-literal assignment `name = '''...'''` in Python
/// source, without running it.
///
/// Every `DOCUMENTATION` in every installed collection (8,539 of them)
/// and every doc fragment variable (499) is a single plain literal, so
/// that is all this reads: a `'`/`"`/`'''`/`"""` string with an optional
/// `r`/`u` prefix. Anything else — concatenation, a computed value —
/// returns `None`. `indented` allows the assignment to sit inside a
/// class body, as doc fragments' do; a module's must be at top level.
pub(crate) fn python_string(source: &str, name: &str, indented: bool) -> Option<String> {
    let mut offset = 0;
    for line in source.split_inclusive('\n') {
        let line_start = offset;
        offset += line.len();
        let trimmed = line.trim_start();
        if !indented && trimmed.len() != line.len() {
            continue;
        }
        let Some(rest) = trimmed.strip_prefix(name) else {
            continue;
        };
        let rest = rest.trim_start_matches([' ', '\t']);
        let Some(value) = rest.strip_prefix('=') else {
            continue;
        };
        if value.starts_with('=') {
            continue;
        }
        let value_start = line_start + (line.len() - value.len());
        let literal = source[value_start..].trim_start_matches([' ', '\t']);
        return parse_python_literal(literal);
    }
    None
}

/// Parse the string literal at the start of `text`.
fn parse_python_literal(text: &str) -> Option<String> {
    let prefix_len = text
        .chars()
        .take_while(|c| matches!(c, 'r' | 'R' | 'u' | 'U' | 'f' | 'F'))
        .count();
    if prefix_len > 2 {
        return None;
    }
    let raw = text[..prefix_len].contains(['r', 'R']);
    let formatted = text[..prefix_len].contains(['f', 'F']);
    let body = &text[prefix_len..];
    let quote = body.chars().next().filter(|c| *c == '\'' || *c == '"')?;
    let triple: String = std::iter::repeat(quote).take(3).collect();
    let (delimiter, inner) = if body.starts_with(&triple) {
        (triple.as_str(), &body[3..])
    } else {
        (&body[..1], &body[1..])
    };

    // Find the closing delimiter. A backslash always protects the next
    // character from ending the string, even in a raw string.
    let bytes = inner.as_bytes();
    let mut i = 0;
    let end = loop {
        if i >= bytes.len() {
            return None;
        }
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if delimiter.len() == 1 && bytes[i] == b'\n' {
            return None;
        }
        // Byte comparison: the delimiter is ASCII, and an escape can
        // leave `i` just past a multi-byte character's first byte.
        if bytes[i..].starts_with(delimiter.as_bytes()) {
            break i;
        }
        i += 1;
    };
    let content = &inner[..end];
    let text = if raw {
        content.to_string()
    } else {
        unescape(content)
    };
    Some(if formatted { unformat(&text) } else { text })
}

/// An f-string's text without running it: `{{` and `}}` are braces, and
/// each `{expression}` becomes a placeholder. A doc fragment built this
/// way (amazon.aws's `boto3`) puts version numbers there, which say
/// nothing about the options.
fn unformat(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
                out.push('{');
            }
            '}' if chars.peek() == Some(&'}') => {
                chars.next();
                out.push('}');
            }
            '{' => {
                for inner in chars.by_ref() {
                    if inner == '}' {
                        break;
                    }
                }
                out.push_str("FORMATTED");
            }
            other => out.push(other),
        }
    }
    out
}

/// The string a doc fragment's `variable` holds: a class attribute
/// (`DOCUMENTATION = r"""..."""`), or one `__init__` sets from a local
/// (`self.DOCUMENTATION = requirements`, `requirements = f"""..."""`).
fn fragment_text(source: &str, variable: &str) -> Option<String> {
    python_string(source, variable, true).or_else(|| {
        let assigned = format!("self.{variable}");
        let local = source.lines().find_map(|line| {
            let rest = line.trim_start().strip_prefix(&assigned)?;
            let value = rest.trim_start().strip_prefix('=')?.trim();
            (!value.is_empty() && value.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
                .then_some(value)
        })?;
        python_string(source, local, true)
    })
}

/// Python's escape sequences, for a non-raw literal.
fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('\n') => {}
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('\\') => out.push('\\'),
            Some('\'') => out.push('\''),
            Some('"') => out.push('"'),
            Some('x') => {
                let hex: String = chars.by_ref().take(2).collect();
                match u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                    Some(decoded) => out.push(decoded),
                    None => {
                        out.push_str("\\x");
                        out.push_str(&hex);
                    }
                }
            }
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// amazon.aws's `boto3` fragment builds its documentation in
    /// `__init__`, from an f-string.
    #[test]
    fn a_fragment_built_in_init_from_an_f_string_is_read() {
        let source = "class ModuleDocFragment:\n    def __init__(self):\n        requirements = f\"\"\"\noptions: {{}}\nrequirements:\n  - boto3 >= {botocore_utils.MINIMUM_BOTO3_VERSION}\n\"\"\"\n\n        self.DOCUMENTATION = requirements\n        self.MODULES = requirements\n";
        for variable in ["DOCUMENTATION", "MODULES"] {
            let text = fragment_text(source, variable).unwrap();
            assert!(text.contains("options: {}"), "{text}");
            assert!(text.contains("boto3 >= FORMATTED"), "{text}");
        }
        assert!(fragment_text(source, "PLUGINS").is_none());
    }

    #[test]
    fn builtin_tasks_are_read_from_the_parser_source() {
        let core_2_16 = "BUILTIN_TASKS = frozenset(add_internal_fqcns((\n    'meta',\n    'include',\n    'include_tasks',\n)))\n\nclass X:\n    'other'\n";
        assert_eq!(
            builtin_tasks(core_2_16),
            ["meta", "include", "include_tasks"]
        );
        assert!(builtin_tasks("nothing = 1\n").is_empty());
    }

    #[test]
    fn python_literals_of_every_shape_are_read() {
        let src = "#!/usr/bin/python\nDOCUMENTATION = r'''\nmodule: x\n'''\n";
        assert_eq!(
            python_string(src, "DOCUMENTATION", false).unwrap(),
            "\nmodule: x\n"
        );
        let src = "DOCUMENTATION = \"\"\"a\\nb\"\"\"\n";
        assert_eq!(python_string(src, "DOCUMENTATION", false).unwrap(), "a\nb");
        let src = "DOCUMENTATION='one line'\n";
        assert_eq!(
            python_string(src, "DOCUMENTATION", false).unwrap(),
            "one line"
        );
        // A `'''` inside a `"""` string does not end it; nor does an
        // escaped quote.
        let src = "DOCUMENTATION = \"\"\"it's '''fine''' \\\"\"\" here\"\"\"\n";
        assert_eq!(
            python_string(src, "DOCUMENTATION", false).unwrap(),
            "it's '''fine''' \"\"\" here"
        );
        // Indented assignments only count where asked for.
        let src = "class ModuleDocFragment:\n    DOCUMENTATION = r'''x'''\n";
        assert!(python_string(src, "DOCUMENTATION", false).is_none());
        assert_eq!(python_string(src, "DOCUMENTATION", true).unwrap(), "x");
        // Not a literal: silently nothing.
        let src = "DOCUMENTATION = BASE + EXTRA\n";
        assert!(python_string(src, "DOCUMENTATION", false).is_none());
        // An escape before a multi-byte character is skipped whole.
        let src = "DOCUMENTATION = '''caf\\é ok'''\n";
        assert_eq!(
            python_string(src, "DOCUMENTATION", false).unwrap(),
            "caf\\é ok"
        );
        // `==` is a comparison, not an assignment.
        let src = "DOCUMENTATION == 'x'\nDOCUMENTATION = 'y'\n";
        assert_eq!(python_string(src, "DOCUMENTATION", false).unwrap(), "y");
    }

    #[test]
    fn main_is_found_however_it_is_provided() {
        assert!(has_main("def main():\n    pass\n"));
        assert!(has_main("from ..module_utils.cli import main\n"));
        assert!(has_main("from x import (a, main)\n"));
        assert!(has_main("main = build_main()\n"));
        assert!(!has_main("DOCUMENTATION = ''\n    def main(self):\n"));
        assert!(!has_main("def mainly():\n"));
        assert!(!has_main("maintainer = 'x'\n"));
    }

    /// The scripts pip and uv write, in each of their shapes.
    #[test]
    fn the_interpreter_is_read_from_every_script_shape() {
        let tree = Tree::new("shebangs");
        let read = |name: &str, script: &str| {
            tree.write(name, script);
            shebang_interpreter(&tree.0.join(name))
        };
        assert_eq!(
            read("plain", "#!/opt/venv/bin/python3\nimport sys\n"),
            Some(PathBuf::from("/opt/venv/bin/python3"))
        );
        // distlib's wrapper for a path with a space: double-quoted.
        assert_eq!(
            read(
                "spaced",
                "#!/bin/sh\n'''exec' \"/home/me/My Projects/venv/bin/python\" \"$0\" \"$@\"\n' '''\n"
            ),
            Some(PathBuf::from("/home/me/My Projects/venv/bin/python"))
        );
        // Single-quoted, as uv writes it.
        assert_eq!(
            read(
                "single",
                "#!/bin/sh\n'''exec' '/home/me/My Projects/venv/bin/python' \"$0\" \"$@\"\n' '''\n"
            ),
            Some(PathBuf::from("/home/me/My Projects/venv/bin/python"))
        );
        // distlib's wrapper for a path that is merely too long: bare.
        let long = format!("/very/{}/bin/python", "deep/".repeat(30));
        assert_eq!(
            read(
                "long",
                &format!("#!/bin/sh\n'''exec' {long} \"$0\" \"$@\"\n' '''\n")
            ),
            Some(PathBuf::from(&long))
        );
        // An ordinary shell script is not a Python wrapper.
        assert_eq!(read("shell", "#!/bin/sh\necho hello\n"), None);
    }

    /// From a script in a virtualenv under a directory with a space all
    /// the way to that virtualenv's `site-packages`, plus both user site
    /// layouts — Linux's and macOS's — under a home directory.
    #[test]
    fn site_packages_are_found_for_spaced_venvs_and_user_sites() {
        let tree = Tree::new("site dirs");
        let venv = tree.0.join("My Projects/venv");
        tree.write(
            "My Projects/venv/bin/ansible-lint",
            &format!(
                "#!/bin/sh\n'''exec' \"{}\" \"$0\" \"$@\"\n' '''\n",
                venv.join("bin/python").display()
            ),
        )
        .write(
            "My Projects/venv/lib/python3.12/site-packages/ansible/modules/ping.py",
            "",
        )
        .write("home/.local/lib/python3.11/site-packages/x.py", "")
        .write("home/Library/Python/3.12/lib/python/site-packages/x.py", "");

        let interpreter = shebang_interpreter(&venv.join("bin/ansible-lint")).unwrap();
        let prefix = interpreter
            .parent()
            .and_then(Path::parent)
            .unwrap()
            .to_path_buf();
        assert_eq!(prefix, venv);

        let home = tree.0.join("home");
        // The same prefix twice (say, from both a script and VIRTUAL_ENV)
        // is listed once; a prefix that does not exist adds nothing.
        let dirs = site_dirs(
            &[prefix.clone(), prefix, tree.0.join("nowhere")],
            &[],
            Some(&home),
        );
        assert_eq!(
            dirs,
            vec![
                venv.join("lib/python3.12/site-packages"),
                home.join(".local/lib/python3.11/site-packages"),
                home.join("Library/Python/3.12/lib/python/site-packages"),
            ]
        );
    }

    #[test]
    fn ini_values_are_read_from_the_right_section() {
        let cfg = "[galaxy]\ncollections_path = /nope\n[defaults]\n# collections_path = /comment\ncollections_path: /a:/b\n";
        assert_eq!(
            ini_value(cfg, "defaults", &["collections_path"]).unwrap(),
            "/a:/b"
        );
    }

    /// A throwaway collection tree under the system temp directory.
    struct Tree(PathBuf);

    impl Tree {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("alint-collections-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Tree(dir)
        }

        fn write(&self, rel: &str, content: &str) -> &Self {
            let path = self.0.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
            self
        }

        fn collections(&self) -> Collections {
            Collections::in_roots(vec![self.0.clone()], Some(self.0.join("ansible")))
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const ROOT: &str = "ansible_collections/acme/tools";

    fn module(doc: &str) -> String {
        format!("DOCUMENTATION = r'''\n{doc}'''\n\ndef main():\n    pass\n")
    }

    #[test]
    fn a_module_spec_is_read_with_its_fragments_merged() {
        let tree = Tree::new("fragments");
        tree.write(
            &format!("{ROOT}/plugins/modules/widget.py"),
            &module(
                "module: widget\nextends_documentation_fragment:\n  - acme.tools.auth\n  - files\n\
                 options:\n  name:\n    type: str\n    required: true\n    aliases: [id]\n\
                 \x20 state:\n    choices: [present, absent]\n  token:\n    required: true\n",
            ),
        )
        .write(
            &format!("{ROOT}/plugins/doc_fragments/auth.py"),
            "class ModuleDocFragment(object):\n    DOCUMENTATION = r'''\noptions:\n  token:\n    type: str\n  host:\n    type: str\n    required: true\n'''\n",
        )
        .write(
            "ansible/plugins/doc_fragments/files.py",
            "class ModuleDocFragment(object):\n    DOCUMENTATION = r'''\noptions:\n  mode:\n    type: raw\n'''\n",
        );
        let collections = tree.collections();
        let spec = collections.module_spec("acme.tools.widget").unwrap();
        let names: Vec<&str> = spec.params.iter().map(|p| p.name).collect();
        assert_eq!(names, vec!["host", "mode", "name", "state", "token"]);
        assert!(!spec.arbitrary_params);
        assert!(spec.param("id").is_some_and(|p| p.name == "name"));
        assert_eq!(spec.param("state").unwrap().choices, &["present", "absent"]);
        // The module's own `required: true` wins over the fragment, which
        // did not say; the fragment's own required option stays required.
        assert!(spec.param("token").unwrap().required);
        assert!(spec.param("host").unwrap().required);
        // Read once, served from memory after.
        assert!(std::ptr::eq(
            spec,
            collections.module_spec("acme.tools.widget").unwrap()
        ));
    }

    #[test]
    fn a_missing_fragment_makes_the_spec_open_rather_than_wrong() {
        let tree = Tree::new("missing-fragment");
        tree.write(
            &format!("{ROOT}/plugins/modules/widget.py"),
            &module("extends_documentation_fragment: other.coll.gone\noptions:\n  name:\n    required: true\n"),
        );
        let spec = tree.collections().module_spec("acme.tools.widget").unwrap();
        assert!(spec.arbitrary_params);
        assert!(spec.param("name").unwrap().required);
    }

    #[test]
    fn modules_that_cannot_be_trusted_have_no_spec() {
        let tree = Tree::new("untrusted");
        tree.write(
            &format!("{ROOT}/plugins/modules/stub.py"),
            "DOCUMENTATION = r'''\noptions:\n  a:\n    required: true\n'''\n",
        )
        .write(
            &format!("{ROOT}/plugins/modules/computed.py"),
            "DOCUMENTATION = BASE + '''x'''\ndef main():\n    pass\n",
        );
        let collections = tree.collections();
        // No `main()`: an action plugin or PowerShell stub.
        assert!(collections.module_spec("acme.tools.stub").is_none());
        assert!(collections.module_spec("acme.tools.computed").is_none());
        assert!(collections.module_spec("acme.tools.absent").is_none());
        assert!(collections.module_spec("acme.other.widget").is_none());
        assert!(collections.module_spec("ansible.builtin.copy").is_none());
    }

    #[test]
    fn redirects_are_followed_and_tombstones_end_the_search() {
        let tree = Tree::new("redirects");
        tree.write(
            &format!("{ROOT}/meta/runtime.yml"),
            "plugin_routing:\n  modules:\n    old:\n      redirect: acme.tools.new\n    gone:\n      tombstone:\n        removal_version: 2.0.0\n",
        )
        .write(
            &format!("{ROOT}/plugins/modules/new.py"),
            &module("options:\n  x:\n    required: true\n"),
        )
        .write(
            &format!("{ROOT}/plugins/modules/gone.py"),
            &module("options:\n  x:\n    required: true\n"),
        );
        let collections = tree.collections();
        assert!(collections
            .module_spec("acme.tools.old")
            .unwrap()
            .param("x")
            .is_some());
        assert!(collections.module_spec("acme.tools.gone").is_none());
    }

    /// Builtin specs come from the `ansible` package directory: its
    /// `modules/`, with fragments from its `plugins/doc_fragments/`.
    /// Exercised against the hand-written fixture standing in for it.
    #[test]
    fn builtin_specs_are_read_from_ansible_core() {
        let collections = crate::rules::testutil::fixture_collections();
        let apt = collections.builtin_spec("apt").expect("apt");
        assert!(apt.param("name").is_some());
        assert!(apt.param("pkg").is_some(), "found by alias");
        assert!(apt.param("no_such_parameter").is_none());
        assert!(apt.param("state").unwrap().choices.contains(&"present"));
        assert!(!apt.arbitrary_params);
        assert!(collections.builtin_spec("not_a_module").is_none());
        // A pseudo-option describing the free-form string is not a
        // parameter.
        let command = collections.builtin_spec("command").expect("command");
        assert!(command.param("free_form").is_none());
        assert!(command.param("chdir").is_some());
        // Open by design.
        for open in ["set_fact", "add_host"] {
            assert!(
                collections.builtin_spec(open).unwrap().arbitrary_params,
                "{open}"
            );
        }
        // Required flags survive, and ansible-core's own fragments merge in.
        let file = collections.builtin_spec("file").expect("file");
        assert!(file.param("path").unwrap().required);
        assert!(file.param("mode").is_some(), "from the `files` fragment");
    }

    /// Names resolve the way Ansible's plugin loader resolves them for
    /// ansible-lint: builtins by file, everything else through
    /// ansible-core's routing table and then the collection's own.
    #[test]
    fn action_names_resolve_through_both_routing_tables() {
        let tree = Tree::new("resolve");
        tree.write("ansible/modules/copy.py", "")
            .write("ansible/plugins/action/debug.py", "")
            .write(
                "ansible/config/ansible_builtin_runtime.yml",
                "plugin_routing:\n  modules:\n    widget:\n      redirect: acme.tools.widget\n    old_name:\n      redirect: acme.tools.old_name\n    lost:\n      redirect: acme.tools.lost\n  action:\n    include:\n      tombstone:\n        removal_date: \"2023-05-16\"\n",
            )
            .write(
                &format!("{ROOT}/meta/runtime.yml"),
                "plugin_routing:\n  modules:\n    old_name:\n      redirect: acme.tools.new_name\n    gone:\n      tombstone:\n        removal_version: 2.0.0\n",
            )
            .write(&format!("{ROOT}/plugins/modules/widget.py"), "")
            .write(&format!("{ROOT}/plugins/modules/new_name.py"), "")
            .write(&format!("{ROOT}/plugins/modules/win_thing.ps1"), "");
        let collections = tree.collections();
        let resolve = |name: &str| collections.resolve_action(name).map(|s| s.to_string());
        assert_eq!(resolve("copy").as_deref(), Some("ansible.builtin.copy"));
        assert_eq!(
            resolve("ansible.legacy.copy").as_deref(),
            Some("ansible.builtin.copy")
        );
        assert_eq!(
            resolve("debug").as_deref(),
            Some("ansible.builtin.debug"),
            "an action plugin"
        );
        assert_eq!(resolve("widget").as_deref(), Some("acme.tools.widget"));
        assert_eq!(
            resolve("ansible.builtin.widget").as_deref(),
            Some("acme.tools.widget")
        );
        // Two hops: ansible-core's table, then the collection's.
        assert_eq!(resolve("old_name").as_deref(), Some("acme.tools.new_name"));
        assert_eq!(
            resolve("acme.tools.old_name").as_deref(),
            Some("acme.tools.new_name")
        );
        assert_eq!(
            resolve("acme.tools.win_thing").as_deref(),
            Some("acme.tools.win_thing")
        );
        // Removed, routed nowhere, or simply not there.
        assert_eq!(resolve("include"), None);
        assert_eq!(resolve("acme.tools.gone"), None);
        assert_eq!(resolve("lost"), None);
        assert_eq!(resolve("no_such_module"), None);
        assert_eq!(resolve("other.collection.x"), None);
        assert_eq!(resolve("{{ module }}"), None);
    }

    #[test]
    fn the_routing_text_lookup_agrees_with_the_parser() {
        let content = "# comment\nplugin_routing:\n  connection:\n    x:\n      redirect: a.b.x\n  modules:\n    a:\n      redirect: ns.c.a\n    b:\n      tombstone:\n        removal_date: \"2020-01-01\"\n      redirect: ns.c.b\n    ab:\n      deprecation:\n        removal_version: \"2.0\"\n      redirect: \"ns.c.ab\"\n    plain:\n      deprecation:\n        removal_version: \"2.0\"\n  action:\n    d:\n      redirect: ns.c.d\nimport_redirection:\n  modules:\n    e:\n      redirect: nowhere\n";
        let text = RoutingText::new(content.to_string());
        assert!(
            text.parsed.is_none(),
            "the tidy shape is looked up, not parsed"
        );
        let parsed = parse_routing(content);
        for (section, routes) in [("modules", &parsed.modules), ("action", &parsed.action)] {
            for name in ["a", "b", "ab", "plain", "d", "e", "x", "missing"] {
                assert_eq!(
                    text.get(section, name),
                    routes.get(name).cloned(),
                    "{section} {name}"
                );
            }
        }
        // Anything else is parsed.
        let flow =
            RoutingText::new("plugin_routing: {modules: {a: {redirect: n.c.a}}}\n".to_string());
        assert_eq!(
            flow.get("modules", "a"),
            Some(Route::Redirect("n.c.a".into()))
        );
    }

    #[test]
    fn without_ansible_core_builtins_have_no_spec() {
        let collections = Collections::in_roots(Vec::new(), None);
        assert!(collections.builtin_spec("apt").is_none());
    }

    #[test]
    fn non_string_choices_are_not_checked() {
        let tree = Tree::new("choices");
        tree.write(
            &format!("{ROOT}/plugins/modules/widget.py"),
            &module("options:\n  level:\n    choices: [0, 1]\n  mode:\n    choices:\n      fast: Quick.\n      slow: Careful.\n"),
        );
        let collections = tree.collections();
        let spec = collections.module_spec("acme.tools.widget").unwrap();
        assert!(spec.param("level").unwrap().choices.is_empty());
        assert_eq!(spec.param("mode").unwrap().choices, &["fast", "slow"]);
    }

    /// Not a unit test: loads every module installed on this machine and
    /// reports how long that took. `cargo test --release -- --ignored
    /// every_installed_module --nocapture`.
    #[test]
    #[ignore]
    fn every_installed_module() {
        // About this machine, so it reads the real environment; run it on
        // its own, as above, or the other tests would see it too.
        crate::env::set_isolated(false);
        let collections = Collections::for_project(std::env::current_dir().unwrap());
        let locations = collections.locations();
        eprintln!(
            "roots: {:?}\nansible-core: {:?}",
            locations.roots, locations.core
        );
        let mut names = Vec::new();
        for root in &locations.roots {
            let Ok(namespaces) = std::fs::read_dir(root.join("ansible_collections")) else {
                continue;
            };
            for namespace in namespaces.flatten() {
                let Ok(colls) = std::fs::read_dir(namespace.path()) else {
                    continue;
                };
                for coll in colls.flatten() {
                    let Ok(modules) = std::fs::read_dir(coll.path().join("plugins/modules")) else {
                        continue;
                    };
                    for module in modules.flatten() {
                        let path = module.path();
                        if path.extension().is_some_and(|ext| ext == "py") {
                            names.push(format!(
                                "{}.{}.{}",
                                namespace.file_name().to_string_lossy(),
                                coll.file_name().to_string_lossy(),
                                path.file_stem().unwrap().to_string_lossy()
                            ));
                        }
                    }
                }
            }
        }
        let started = std::time::Instant::now();
        let mut timings: Vec<(std::time::Duration, &String)> = names
            .iter()
            .map(|name| {
                let one = std::time::Instant::now();
                collections.module_spec(name);
                (one.elapsed(), name)
            })
            .collect();
        let total = started.elapsed();
        let loaded = names
            .iter()
            .filter(|name| collections.module_spec(name).is_some())
            .count();
        let open = names
            .iter()
            .filter_map(|name| collections.module_spec(name))
            .filter(|spec| spec.arbitrary_params)
            .count();
        timings.sort();
        let at = |q: f64| timings[((timings.len() - 1) as f64 * q) as usize].0;
        eprintln!(
            "{} modules, {loaded} with a spec ({open} open), in {total:?}; median {:?}, p90 {:?}, p99 {:?}",
            names.len(),
            at(0.5),
            at(0.9),
            at(0.99)
        );
        for (took, name) in timings.iter().rev().take(5) {
            eprintln!("  slowest: {took:?} {name}");
        }
        // `ALINT_DUMP_SPECS=<file>` writes what was read, for comparing
        // against the specs the modules' own code builds.
        if let Ok(out) = std::env::var("ALINT_DUMP_SPECS") {
            let dump: serde_json::Map<String, serde_json::Value> = names
                .iter()
                .filter_map(|name| Some((name, collections.module_spec(name)?)))
                .map(|(name, spec)| {
                    let params: serde_json::Map<String, serde_json::Value> = spec
                        .params
                        .iter()
                        .map(|p| (p.name.to_string(), serde_json::Value::Bool(p.required)))
                        .collect();
                    let entry =
                        serde_json::json!({"open": spec.arbitrary_params, "params": params});
                    (name.clone(), entry)
                })
                .collect();
            std::fs::write(out, serde_json::Value::Object(dump).to_string()).unwrap();
        }
    }
}
