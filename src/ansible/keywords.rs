//! Static vocabulary tables: task keywords and `ansible.builtin` modules.
//!
//! Both tables are sorted `&'static` slices searched with `binary_search` —
//! no allocation, no lazy initialization, and a unit test guarantees the
//! sort order so a careless edit cannot silently break lookups.

/// Keywords valid on a task (play/block keywords that also apply to tasks
/// included). Any other key on a task mapping is the module being invoked.
pub static TASK_KEYWORDS: &[&str] = &[
    "action",
    "always",
    "any_errors_fatal",
    "args",
    "async",
    "become",
    "become_exe",
    "become_flags",
    "become_method",
    "become_user",
    "block",
    "changed_when",
    "check_mode",
    "collections",
    "connection",
    "debugger",
    "delay",
    "delegate_facts",
    "delegate_to",
    "diff",
    "environment",
    "failed_when",
    "ignore_errors",
    "ignore_unreachable",
    "listen",
    "local_action",
    "loop",
    "loop_control",
    "module_defaults",
    "name",
    "no_log",
    "notify",
    "poll",
    // Connection port. A real task keyword, and one worth not forgetting:
    // an unknown key here is taken to be the module being invoked, so a
    // task carrying `port:` would otherwise be read as a call to a module
    // named `port`.
    "port",
    "register",
    "remote_user",
    "rescue",
    "retries",
    "run_once",
    "tags",
    "throttle",
    "timeout",
    "until",
    "vars",
    "when",
];

/// Modules shipped in `ansible.builtin` (ansible-core 2.16+).
pub static BUILTIN_MODULES: &[&str] = &[
    "add_host",
    "apt",
    "apt_key",
    "apt_repository",
    "assemble",
    "assert",
    "async_status",
    "blockinfile",
    "command",
    "copy",
    "cron",
    "deb822_repository",
    "debconf",
    "debug",
    "dnf",
    "dnf5",
    "dpkg_selections",
    "expect",
    "fail",
    "fetch",
    "file",
    "find",
    "gather_facts",
    "get_url",
    "getent",
    "git",
    "group",
    "group_by",
    "hostname",
    "import_playbook",
    "import_role",
    "import_tasks",
    "include_role",
    "include_tasks",
    "include_vars",
    "iptables",
    "known_hosts",
    "lineinfile",
    "meta",
    "package",
    "package_facts",
    "pause",
    "ping",
    "pip",
    "raw",
    "reboot",
    "replace",
    "rpm_key",
    "script",
    "service",
    "service_facts",
    "set_fact",
    "set_stats",
    "setup",
    "shell",
    "slurp",
    "stat",
    "subversion",
    "systemd",
    "systemd_service",
    "sysvinit",
    "tempfile",
    "template",
    "unarchive",
    "uri",
    "user",
    "validate_argument_spec",
    "wait_for",
    "wait_for_connection",
    "yum",
    "yum_repository",
];

/// True if `key` is a task keyword rather than a module name. `with_*`
/// lookup-loop keys (`with_items`, `with_dict`, ...) are open-ended, so
/// they are matched by prefix.
pub fn is_task_keyword(key: &str) -> bool {
    TASK_KEYWORDS.binary_search(&key).is_ok() || key.starts_with("with_")
}

pub fn is_builtin_module(name: &str) -> bool {
    BUILTIN_MODULES.binary_search(&name).is_ok()
}

/// Python 3 reserved words. Ansible variables end up as Python
/// identifiers (Jinja context, `vars()`, template globals), so a
/// variable named e.g. `class` or `import` breaks in ways that are
/// surprising and hard to diagnose. Used by `var-naming[no-keyword]`.
pub static PYTHON_KEYWORDS: &[&str] = &[
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue",
    "def", "del", "elif", "else", "except", "finally", "for", "from", "global", "if", "import",
    "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while",
    "with", "yield",
];

/// Names Ansible has already taken: every play/role/block/task keyword
/// plus the Jinja globals a template can reach (`lookup`, `range`,
/// `omit`, ...). A variable by one of these names is not a shadowing
/// risk but an outright collision — Ansible resolves the keyword, and
/// the variable is simply never seen. Used by `var-naming[no-reserved]`.
///
/// This mirrors ansible-core's `get_reserved_names()` exactly. Note what
/// it does *not* contain: `ansible_*` connection variables. Those are
/// tuning knobs Ansible expects people to set (see
/// [`ALLOWED_SPECIAL_VAR_NAMES`] and [`READ_ONLY_VAR_NAMES`] for the two
/// narrower `ansible_*` sets that do mean something).
pub static RESERVED_VAR_NAMES: &[&str] = &[
    "action",
    "always",
    "any_errors_fatal",
    "args",
    "async",
    "async_val",
    "become",
    "become_exe",
    "become_flags",
    "become_method",
    "become_user",
    "block",
    "changed_when",
    "check_mode",
    "collections",
    "connection",
    "cycler",
    "debugger",
    "delay",
    "delegate_facts",
    "delegate_to",
    "dict",
    "diff",
    "environment",
    "fact_path",
    "failed_when",
    "force_handlers",
    "gather_facts",
    "gather_timeout",
    "handlers",
    "hosts",
    "ignore_errors",
    "ignore_unreachable",
    "joiner",
    "lipsum",
    "local_action",
    "lookup",
    "loop",
    "loop_control",
    "loop_with",
    "max_fail_percentage",
    "module_defaults",
    "name",
    "namespace",
    "no_log",
    "notify",
    "now",
    "omit",
    "order",
    "poll",
    "port",
    "post_tasks",
    "pre_tasks",
    "q",
    "query",
    "range",
    "register",
    "remote_user",
    "rescue",
    "retries",
    "roles",
    "run_once",
    "serial",
    "strategy",
    "tags",
    "tasks",
    "throttle",
    "timeout",
    "undef",
    "until",
    "validate_argspec",
    "vars",
    "vars_files",
    "vars_prompt",
    "when",
    "with_",
];

/// Special variables Ansible populates and a playbook only reads —
/// inventory context, loop state, the running play's own identity.
/// Assigning one is not a syntax problem, it is a value that will be
/// overwritten or ignored. Used by `var-naming[read-only]`.
///
/// Deliberately *not* every `ansible_*` name: connection variables
/// (`ansible_ssh_common_args`, `ansible_pipelining`, `ansible_port`, ...)
/// are meant to be set per host or per play, and flagging them would
/// condemn ordinary inventory.
pub static READ_ONLY_VAR_NAMES: &[&str] = &[
    "ansible_check_mode",
    "ansible_collection_name",
    "ansible_config_file",
    "ansible_dependent_role_names",
    "ansible_diff_mode",
    "ansible_forks",
    "ansible_index_var",
    "ansible_inventory_sources",
    "ansible_limit",
    "ansible_local",
    "ansible_loop",
    "ansible_loop_var",
    "ansible_parent_role_names",
    "ansible_parent_role_paths",
    "ansible_play_batch",
    "ansible_play_hosts",
    "ansible_play_hosts_all",
    "ansible_play_name",
    "ansible_play_role_names",
    "ansible_playbook_python",
    "ansible_role_name",
    "ansible_role_names",
    "ansible_run_tags",
    "ansible_search_path",
    "ansible_skip_tags",
    "ansible_verbosity",
    "ansible_version",
    "group_names",
    "groups",
    "hostvars",
    "inventory_dir",
    "inventory_file",
    "inventory_hostname",
    "inventory_hostname_short",
    "omit",
    "play_hosts",
    "playbook_dir",
    "role_name",
    "role_names",
    "role_path",
];

/// `ansible_*` names Ansible uses but expects people to set anyway, so
/// no variant of `var-naming` fires on them.
pub static ALLOWED_SPECIAL_VAR_NAMES: &[&str] = &[
    "ansible_become_user",
    "ansible_connection",
    "ansible_facts",
    "ansible_host",
    "ansible_python_interpreter",
    "ansible_remote_tmp",
    "ansible_user",
];

pub fn is_python_keyword(name: &str) -> bool {
    PYTHON_KEYWORDS.binary_search(&name).is_ok()
}

pub fn is_reserved_var_name(name: &str) -> bool {
    RESERVED_VAR_NAMES.binary_search(&name).is_ok()
}

pub fn is_read_only_var_name(name: &str) -> bool {
    READ_ONLY_VAR_NAMES.binary_search(&name).is_ok()
}

pub fn is_allowed_special_var_name(name: &str) -> bool {
    ALLOWED_SPECIAL_VAR_NAMES.binary_search(&name).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_are_sorted_for_binary_search() {
        assert!(TASK_KEYWORDS.windows(2).all(|w| w[0] < w[1]));
        assert!(BUILTIN_MODULES.windows(2).all(|w| w[0] < w[1]));
        assert!(PYTHON_KEYWORDS.windows(2).all(|w| w[0] < w[1]));
        assert!(RESERVED_VAR_NAMES.windows(2).all(|w| w[0] < w[1]));
        assert!(READ_ONLY_VAR_NAMES.windows(2).all(|w| w[0] < w[1]));
        assert!(ALLOWED_SPECIAL_VAR_NAMES.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn keyword_lookup() {
        assert!(is_task_keyword("become"));
        assert!(is_task_keyword("with_items"));
        assert!(!is_task_keyword("command"));
        assert!(is_builtin_module("command"));
        assert!(!is_builtin_module("posix_mount"));
    }

    #[test]
    fn python_keyword_and_reserved_name_lookup() {
        assert!(is_python_keyword("class"));
        assert!(is_python_keyword("import"));
        assert!(!is_python_keyword("classroom"));
        assert!(is_reserved_var_name("hosts"));
        assert!(is_reserved_var_name("lookup"));
        assert!(!is_reserved_var_name("my_groups"));

        // Read-only context is its own category, and `groups` is one of
        // those rather than a keyword collision.
        assert!(is_read_only_var_name("groups"));
        assert!(!is_reserved_var_name("groups"));

        // Connection variables belong to no list at all: setting them is
        // how you configure a host.
        for tunable in [
            "ansible_ssh_common_args",
            "ansible_pipelining",
            "ansible_port",
        ] {
            assert!(!is_reserved_var_name(tunable));
            assert!(!is_read_only_var_name(tunable));
            assert!(!is_allowed_special_var_name(tunable));
        }
        assert!(is_allowed_special_var_name("ansible_facts"));
    }
}
